//! A usbmuxd of orchard's own on a private socket, served by the process
//! that opened the devices: every orchard process (and the `usbmux-proxy`
//! that ssh starts) talks to it with the same client code it uses for the
//! system's usbmuxd, and only one of them holds the USB interface.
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
}

impl Server {
    pub fn new(bus: Box<dyn Bus>, store: Store) -> Arc<Server> {
        Arc::new(Server { bus, store, devices: Mutex::new(Devices { next_id: 1, ..Default::default() }) })
    }

    /// Serves clients on `listener` on a thread of its own.
    pub fn spawn(self: &Arc<Self>, listener: UnixListener) -> io::Result<()> {
        let server = self.clone();
        std::thread::Builder::new().name("usbmux-server".into()).spawn(move || {
            for client in listener.incoming().flatten() {
                let server = server.clone();
                let _ = std::thread::Builder::new().name("usbmux-client".into()).spawn(move || server.client(client));
            }
        })?;
        Ok(())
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
        d.attached.retain(|a| a.mux.gone().is_none() && seen.iter().any(|s| s.key == a.seen.key));
        d.failed.retain(|k, _| seen.iter().any(|s| &s.key == k));
        for s in seen {
            if d.attached.iter().any(|a| a.seen.key == s.key) || d.failed.get(&s.key).is_some_and(|t| t.elapsed() < RETRY) {
                continue;
            }
            match self.bus.open(&s.key).and_then(|t| Mux::start(t, Duration::from_secs(5))) {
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
        server.spawn(UnixListener::bind(&path).unwrap()).unwrap();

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
