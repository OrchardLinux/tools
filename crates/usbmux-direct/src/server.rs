//! A usbmuxd of orchard's own on a private socket, served by one process
//! of its own (`orchard usbmuxd`, [`crate::run`]) that opened the devices:
//! every orchard process (and the `usbmux-proxy` that ssh starts) talks to
//! it with the same client code it uses for the system's usbmuxd, and only
//! it holds the USB interface. It serves only its own user (the peer's
//! uid), and ends after a while with no client and no device, or as soon
//! as the system's usbmuxd answers (releasing the devices to it).
//!
//! The client protocol, as usbmuxd's client.c speaks it: a 16-byte
//! little-endian header (length including the header, version 1, message
//! type 8 for a property list, tag), then an XML property list; the answer
//! carries the request's tag. After a `Connect` answered with Number 0 the
//! socket carries the device port's bytes. Implemented: ListDevices,
//! Connect, ReadPairRecord, SavePairRecord, DeletePairRecord, ReadBUID.
//! Listen (device events) is not.
use crate::mux::{Mux, Stream, Transport};
use crate::store::Store;
use plist::{Dictionary, Value};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PLIST: u32 = 8;
const MAX_MESSAGE: u32 = 1 << 20;
/// usbmuxd's result numbers.
const OK: u64 = 0;
const BAD_COMMAND: u64 = 1;
const BAD_DEVICE: u64 = 2;
const REFUSED: u64 = 3;
/// How long a Connect waits for the device; the client waits 10 s for the
/// answer, and a device that doesn't answer gets the socket closed.
const CONNECT_WAIT: Duration = Duration::from_secs(8);
/// A device that couldn't be opened is tried again after this long.
const RETRY: Duration = Duration::from_secs(5);

/// A device on the bus, before it is opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// What tells this device apart on the bus while it stays plugged in.
    pub key: String,
    pub udid: String,
    pub product: u16,
}

/// Where the devices come from: USB, or fakes in tests.
pub trait Bus: Send + Sync + 'static {
    fn scan(&self) -> io::Result<Vec<Seen>>;
    fn open(&self, key: &str) -> io::Result<Box<dyn Transport>>;
    /// Resets a device whose session doesn't start, where that helps: it
    /// comes back on the bus as new. False where nothing was done.
    fn reset(&self, _key: &str) -> bool {
        false
    }
}

impl Transport for Box<dyn Transport> {
    fn send(&self, packet: &[u8]) -> io::Result<()> {
        (**self).send(packet)
    }
    fn receive(&self) -> io::Result<Vec<u8>> {
        (**self).receive()
    }
}

struct Attached {
    seen: Seen,
    id: u64,
    mux: Arc<Mux>,
}

#[derive(Default)]
struct Devices {
    attached: Vec<Attached>,
    next_id: u64,
    /// Devices that couldn't be opened: when, and whether that was said.
    failed: HashMap<String, Instant>,
}

pub struct Server {
    bus: Box<dyn Bus>,
    store: Store,
    devices: Mutex<Devices>,
    /// Clients connected now.
    clients: AtomicUsize,
}

/// How a server runs.
pub struct Options {
    /// The only user it serves.
    pub uid: u32,
    /// It ends after this long with no client and no device.
    pub idle: Duration,
    /// It ends when this says so: the system's usbmuxd answers.
    pub stop: Box<dyn Fn() -> bool + Send>,
}

/// Why a server ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    Idle,
    Stopped,
}

/// Counts a client while it is connected.
struct Client<'a>(&'a AtomicUsize);

impl Drop for Client<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Server {
    pub fn new(bus: Box<dyn Bus>, store: Store) -> Arc<Server> {
        Arc::new(Server { bus, store, devices: Mutex::new(Devices { next_id: 1, ..Default::default() }), clients: AtomicUsize::new(0) })
    }

    /// Whether a device is open, its session alive.
    fn live(&self) -> bool {
        self.devices.lock().unwrap_or_else(|e| e.into_inner()).attached.iter().any(|a| a.mux.gone().is_none())
    }

    /// Serves clients on `listener` until it is idle or told to stop; then
    /// the devices are closed (their interfaces released).
    pub fn serve(self: &Arc<Self>, listener: UnixListener, options: Options) -> io::Result<Ended> {
        listener.set_nonblocking(true)?;
        let mut idle_since = Instant::now();
        let mut checked = Instant::now();
        let ended = loop {
            match listener.accept() {
                Ok((client, _)) => {
                    // Only this user's processes; anyone else is hung up on.
                    if crate::peer_uid(&client).ok() != Some(options.uid) || client.set_nonblocking(false).is_err() {
                        continue;
                    }
                    self.clients.fetch_add(1, Ordering::SeqCst);
                    let server = self.clone();
                    let spawned = std::thread::Builder::new().name("usbmux-client".into()).spawn(move || {
                        let _counted = Client(&server.clients);
                        server.client(client);
                    });
                    if spawned.is_err() {
                        self.clients.fetch_sub(1, Ordering::SeqCst);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => return Err(e),
            }
            if checked.elapsed() >= Duration::from_millis(250) {
                checked = Instant::now();
                if (options.stop)() {
                    break Ended::Stopped;
                }
                if self.clients.load(Ordering::SeqCst) > 0 || self.live() {
                    idle_since = Instant::now();
                } else if idle_since.elapsed() >= options.idle {
                    break Ended::Idle;
                }
            }
        };
        self.devices.lock().unwrap_or_else(|e| e.into_inner()).attached.clear();
        Ok(ended)
    }

    /// The device's session, started; where it doesn't start, once more
    /// after a reset.
    fn start(&self, key: &str) -> io::Result<Mux> {
        let start = || self.bus.open(key).and_then(|t| Mux::start(t, Duration::from_secs(5)));
        start().or_else(|e| {
            if !self.bus.reset(key) {
                return Err(e);
            }
            eprintln!("usbmux: the session didn't start ({e}); reset the device");
            start()
        })
    }

    /// The devices running iOS now, opened: new ones get their session
    /// started, gone ones are dropped.
    fn refresh(&self) -> Vec<(u64, Seen, Arc<Mux>)> {
        let mut d = self.devices.lock().unwrap_or_else(|e| e.into_inner());
        let seen = match self.bus.scan() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("usbmux: listing USB devices failed: {e}");
                Vec::new()
            }
        };
        for a in &d.attached {
            if let Some(why) = a.mux.gone() {
                eprintln!("usbmux: {}'s session ended: {why}", a.seen.udid);
            } else if !seen.iter().any(|s| s.key == a.seen.key) {
                eprintln!("usbmux: {} left USB", a.seen.udid);
            }
        }
        d.attached.retain(|a| a.mux.gone().is_none() && seen.iter().any(|s| s.key == a.seen.key));
        d.failed.retain(|k, _| seen.iter().any(|s| &s.key == k));
        for s in seen {
            if d.attached.iter().any(|a| a.seen.key == s.key) || d.failed.get(&s.key).is_some_and(|t| t.elapsed() < RETRY) {
                continue;
            }
            match self.start(&s.key) {
                Ok(mux) => {
                    let id = d.next_id;
                    d.next_id += 1;
                    eprintln!("usbmux: {} (product {:04x}) attached over USB, usbmux version {}", s.udid, s.product, mux.version());
                    d.failed.remove(&s.key);
                    d.attached.push(Attached { seen: s, id, mux: Arc::new(mux) });
                }
                Err(e) => {
                    if !d.failed.contains_key(&s.key) {
                        let hint = if e.kind() == io::ErrorKind::PermissionDenied { " (this account may not open it: Orchard's USB rule covers it)" } else { "" };
                        eprintln!("usbmux: can't open {} over USB: {e}{hint}", s.udid);
                    }
                    d.failed.insert(s.key, Instant::now());
                }
            }
        }
        d.attached.iter().map(|a| (a.id, a.seen.clone(), a.mux.clone())).collect()
    }

    fn client(&self, mut client: UnixStream) {
        let _ = client.set_read_timeout(Some(Duration::from_secs(30)));
        while let Ok((tag, message)) = receive(&mut client) {
            let kind = message.get("MessageType").and_then(Value::as_string).unwrap_or_default().to_owned();
            let reply = match kind.as_str() {
                "ListDevices" => {
                    let list = self.refresh().into_iter().map(|(id, s, _)| Value::Dictionary(attached(id, &s))).collect();
                    let mut d = Dictionary::new();
                    d.insert("DeviceList".into(), Value::Array(list));
                    d
                }
                "Connect" => {
                    let id = message.get("DeviceID").and_then(Value::as_unsigned_integer);
                    // In network byte order on the wire.
                    let port = message.get("PortNumber").and_then(Value::as_unsigned_integer).map(|p| (p as u16).swap_bytes());
                    let mux = self.refresh().into_iter().find(|(i, ..)| Some(*i) == id).map(|(.., m)| m);
                    match (mux, port) {
                        (Some(mux), Some(port)) => match mux.connect(port, CONNECT_WAIT) {
                            Ok(stream) => {
                                if send(&mut client, tag, result(OK)).is_ok() {
                                    bridge(client, stream);
                                }
                                return;
                            }
                            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => result(REFUSED),
                            // As usbmuxd with a device that doesn't answer:
                            // no answer.
                            Err(e) if e.kind() == io::ErrorKind::TimedOut => return,
                            Err(_) => result(BAD_DEVICE),
                        },
                        _ => result(BAD_DEVICE),
                    }
                }
                "ReadPairRecord" => {
                    let id = message.get("PairRecordID").and_then(Value::as_string).unwrap_or_default();
                    match self.store.read(id) {
                        Some(data) => {
                            let mut d = Dictionary::new();
                            d.insert("PairRecordData".into(), Value::Data(data));
                            d
                        }
                        // usbmuxd: -ENOENT as the number.
                        None => result(2),
                    }
                }
                "SavePairRecord" => {
                    let id = message.get("PairRecordID").and_then(Value::as_string).unwrap_or_default();
                    let data = message.get("PairRecordData").and_then(Value::as_data).unwrap_or_default();
                    match self.store.save(id, data) {
                        Ok(()) => result(OK),
                        Err(e) => {
                            eprintln!("usbmux: keeping the pair record of {id} failed: {e}");
                            result(BAD_COMMAND)
                        }
                    }
                }
                "DeletePairRecord" => {
                    let id = message.get("PairRecordID").and_then(Value::as_string).unwrap_or_default();
                    result(if self.store.delete(id).is_ok() { OK } else { BAD_COMMAND })
                }
                "ReadBUID" => match self.store.buid() {
                    Ok(buid) => {
                        let mut d = Dictionary::new();
                        d.insert("BUID".into(), buid.into());
                        d
                    }
                    Err(e) => {
                        eprintln!("usbmux: this computer's BUID: {e}");
                        result(BAD_COMMAND)
                    }
                },
                _ => result(BAD_COMMAND),
            };
            if send(&mut client, tag, reply).is_err() {
                return;
            }
        }
    }
}

fn attached(id: u64, s: &Seen) -> Dictionary {
    let mut p = Dictionary::new();
    p.insert("ConnectionType".into(), "USB".into());
    p.insert("DeviceID".into(), Value::Integer(id.into()));
    p.insert("ProductID".into(), Value::Integer(u64::from(s.product).into()));
    p.insert("SerialNumber".into(), s.udid.clone().into());
    let mut d = Dictionary::new();
    d.insert("MessageType".into(), "Attached".into());
    d.insert("DeviceID".into(), Value::Integer(id.into()));
    d.insert("Properties".into(), Value::Dictionary(p));
    d
}

fn result(n: u64) -> Dictionary {
    let mut d = Dictionary::new();
    d.insert("MessageType".into(), "Result".into());
    d.insert("Number".into(), Value::Integer(n.into()));
    d
}

fn receive(s: &mut UnixStream) -> io::Result<(u32, Dictionary)> {
    let mut header = [0u8; 16];
    s.read_exact(&mut header)?;
    let field = |i: usize| u32::from_le_bytes(header[4 * i..4 * i + 4].try_into().unwrap());
    let len = field(0);
    if !(16..=MAX_MESSAGE).contains(&len) || field(2) != PLIST {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a usbmuxd property list message"));
    }
    let mut body = vec![0u8; len as usize - 16];
    s.read_exact(&mut body)?;
    let d = Value::from_reader(io::Cursor::new(body)).ok().and_then(Value::into_dictionary).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a property list"))?;
    Ok((field(3), d))
}

fn send(s: &mut UnixStream, tag: u32, message: Dictionary) -> io::Result<()> {
    let mut body = Vec::new();
    Value::Dictionary(message).to_writer_xml(&mut body).map_err(io::Error::other)?;
    let mut out = Vec::with_capacity(16 + body.len());
    for v in [16 + body.len() as u32, 1, PLIST, tag] {
        out.extend(v.to_le_bytes());
    }
    out.extend(body);
    s.write_all(&out)
}

/// The client's socket and the device's port, joined until either ends:
/// the client closing ends the connection (as with usbmuxd, a reset);
/// the device's end reaches the client after what it sent before.
fn bridge(client: UnixStream, stream: Stream) {
    let _ = client.set_read_timeout(None);
    let Ok(mut from_client) = client.try_clone() else { return };
    let mut to_device = stream.clone();
    let up = std::thread::spawn(move || {
        let mut buf = vec![0u8; 65536];
        while let Ok(n @ 1..) = from_client.read(&mut buf) {
            if to_device.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        to_device.close();
    });
    let mut from_device = stream;
    let mut to_client = client;
    let mut buf = vec![0u8; 65536];
    while let Ok(n @ 1..) = from_device.read(&mut buf) {
        if to_client.write_all(&buf[..n]).is_err() {
            break;
        }
    }
    from_device.close();
    let _ = to_client.shutdown(std::net::Shutdown::Both);
    let _ = up.join();
}

/// The devices running iOS on this computer's USB.
pub struct UsbBus;

impl Bus for UsbBus {
    fn scan(&self) -> io::Result<Vec<Seen>> {
        Ok(crate::usb::find()?.into_iter().map(|f| Seen { key: format!("{:?}", f.info.id()), udid: f.udid, product: f.product }).collect())
    }

    fn open(&self, key: &str) -> io::Result<Box<dyn Transport>> {
        let found = crate::usb::find()?.into_iter().find(|f| format!("{:?}", f.info.id()) == key).ok_or(io::ErrorKind::NotFound)?;
        Ok(Box::new(crate::usb::UsbTransport::open(&found)?))
    }

    fn reset(&self, key: &str) -> bool {
        crate::usb::find().ok().and_then(|all| all.into_iter().find(|f| format!("{:?}", f.info.id()) == key)).is_some_and(|f| crate::usb::reset(&f))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::tests::Fake;

    struct FakeBus;
    impl Bus for FakeBus {
        fn scan(&self) -> io::Result<Vec<Seen>> {
            Ok(vec![Seen { key: "1-2".into(), udid: "00008020-001234560A12802E".into(), product: 0x12ab }])
        }
        fn open(&self, _: &str) -> io::Result<Box<dyn Transport>> {
            Ok(Box::new(Fake::new(&[62078])))
        }
    }

    fn options(uid: u32, idle: Duration, stop: impl Fn() -> bool + Send + 'static) -> Options {
        Options { uid, idle, stop: Box::new(stop) }
    }

    /// A device whose pipes don't answer until it was reset.
    #[derive(Default)]
    struct Wedged(std::sync::atomic::AtomicBool);
    impl Bus for Wedged {
        fn scan(&self) -> io::Result<Vec<Seen>> {
            FakeBus.scan()
        }
        fn open(&self, key: &str) -> io::Result<Box<dyn Transport>> {
            match self.0.load(Ordering::SeqCst) {
                true => FakeBus.open(key),
                false => Err(io::Error::other("not responding")),
            }
        }
        fn reset(&self, _: &str) -> bool {
            self.0.store(true, Ordering::SeqCst);
            true
        }
    }

    #[test]
    fn a_device_whose_session_does_not_start_is_reset_once() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::new(Box::new(Wedged::default()), Store::new(dir.path().join("lockdown")));
        assert_eq!(server.refresh().len(), 1);
    }

    struct NoDevices;
    impl Bus for NoDevices {
        fn scan(&self) -> io::Result<Vec<Seen>> {
            Ok(vec![])
        }
        fn open(&self, _: &str) -> io::Result<Box<dyn Transport>> {
            Err(io::ErrorKind::NotFound.into())
        }
    }

    fn served(dir: &std::path::Path, bus: Box<dyn Bus>, o: Options) -> (std::path::PathBuf, std::thread::JoinHandle<io::Result<Ended>>) {
        let path = dir.join("sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = Server::new(bus, Store::new(dir.join("lockdown")));
        (path, std::thread::spawn(move || server.serve(listener, o)))
    }

    #[test]
    fn it_ends_when_idle_but_not_while_a_client_is_connected() {
        let dir = tempfile::tempdir().unwrap();
        let (path, run) = served(dir.path(), Box::new(NoDevices), options(unsafe { libc::getuid() }, Duration::from_millis(300), || false));
        let client = UnixStream::connect(&path).unwrap();
        std::thread::sleep(Duration::from_millis(900));
        assert!(!run.is_finished(), "a client is connected");
        drop(client);
        let started = Instant::now();
        while !run.is_finished() && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(run.join().unwrap().unwrap(), Ended::Idle);
    }

    #[test]
    fn it_stops_and_lets_the_devices_go_when_told() {
        let dir = tempfile::tempdir().unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        let (path, run) = served(dir.path(), Box::new(FakeBus), options(unsafe { libc::getuid() }, Duration::from_secs(600), move || flag.load(Ordering::SeqCst)));
        let (_, list) = request(&path, message("ListDevices", &[]));
        assert_eq!(list.get("DeviceList").and_then(Value::as_array).map(Vec::len), Some(1));
        stop.store(true, Ordering::SeqCst);
        let started = Instant::now();
        while !run.is_finished() && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(run.join().unwrap().unwrap(), Ended::Stopped);
    }

    #[test]
    fn another_user_is_hung_up_on() {
        let dir = tempfile::tempdir().unwrap();
        let other = unsafe { libc::getuid() } + 1;
        let (path, _run) = served(dir.path(), Box::new(FakeBus), options(other, Duration::from_secs(600), || false));
        let mut s = UnixStream::connect(&path).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let _ = send(&mut s, 1, message("ListDevices", &[]));
        assert!(receive(&mut s).is_err(), "no answer, the socket is closed");
    }

    fn request(path: &std::path::Path, message: Dictionary) -> (UnixStream, Dictionary) {
        let mut s = UnixStream::connect(path).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        send(&mut s, 5, message).unwrap();
        let (tag, reply) = receive(&mut s).unwrap();
        assert_eq!(tag, 5);
        (s, reply)
    }

    fn message(kind: &str, fields: &[(&str, Value)]) -> Dictionary {
        let mut d = Dictionary::new();
        d.insert("MessageType".into(), kind.into());
        for (k, v) in fields {
            d.insert((*k).into(), v.clone());
        }
        d
    }

    #[test]
    fn lists_connects_and_keeps_pair_records_like_usbmuxd() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sock");
        let server = Server::new(Box::new(FakeBus), Store::new(dir.path().join("lockdown")));
        let listener = UnixListener::bind(&path).unwrap();
        std::thread::spawn(move || server.serve(listener, options(unsafe { libc::getuid() }, Duration::from_secs(600), || false)));

        let (_, list) = request(&path, message("ListDevices", &[]));
        let devices = list.get("DeviceList").and_then(Value::as_array).unwrap();
        let props = devices[0].as_dictionary().unwrap().get("Properties").and_then(Value::as_dictionary).unwrap();
        assert_eq!(props.get("SerialNumber").and_then(Value::as_string), Some("00008020-001234560A12802E"));
        assert_eq!(props.get("ConnectionType").and_then(Value::as_string), Some("USB"));
        let id = props.get("DeviceID").cloned().unwrap();

        let port = |p: u16| Value::Integer(u64::from(p.swap_bytes()).into());
        let (mut s, reply) = request(&path, message("Connect", &[("DeviceID", id.clone()), ("PortNumber", port(62078))]));
        assert_eq!(reply.get("Number").and_then(Value::as_unsigned_integer), Some(0));
        s.write_all(b"ping").unwrap();
        let mut back = [0u8; 4];
        s.read_exact(&mut back).unwrap();
        assert_eq!(&back, b"ping");
        drop(s);

        let (_, refused) = request(&path, message("Connect", &[("DeviceID", id), ("PortNumber", port(22))]));
        assert_eq!(refused.get("Number").and_then(Value::as_unsigned_integer), Some(3));
        let (_, unknown) = request(&path, message("Connect", &[("DeviceID", Value::Integer(99.into())), ("PortNumber", port(22))]));
        assert_eq!(unknown.get("Number").and_then(Value::as_unsigned_integer), Some(2));

        let udid = || ("PairRecordID", Value::String("00008020-001234560A12802E".into()));
        let (_, none) = request(&path, message("ReadPairRecord", &[udid()]));
        assert!(none.get("PairRecordData").is_none());
        let mut record = Vec::new();
        Value::Dictionary(message("x", &[("HostID", "H".into())])).to_writer_xml(&mut record).unwrap();
        let (_, saved) = request(&path, message("SavePairRecord", &[udid(), ("PairRecordData", Value::Data(record))]));
        assert_eq!(saved.get("Number").and_then(Value::as_unsigned_integer), Some(0));
        let (_, read) = request(&path, message("ReadPairRecord", &[udid()]));
        assert!(read.get("PairRecordData").and_then(Value::as_data).is_some());
        let (_, buid) = request(&path, message("ReadBUID", &[]));
        assert_eq!(buid.get("BUID").and_then(Value::as_string).map(str::len), Some(36));
        let (_, other) = request(&path, message("Listen", &[]));
        assert_eq!(other.get("Number").and_then(Value::as_unsigned_integer), Some(1));
    }
}
