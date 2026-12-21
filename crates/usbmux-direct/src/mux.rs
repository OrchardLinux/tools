//! A device's usbmux session over its bulk pipes: the version exchange,
//! then any number of connections to its ports, each a [`Stream`].
//!
//! One lock guards the session. Packets are stamped with the session's
//! counters under it and queued in that order; a writer thread sends them,
//! so a device slow to take a packet holds up no one but the queue (as
//! usbmuxd, which has no send timeout either). A thread reads the device's
//! packets and wakes whoever waits on a connection.
use crate::conn::{self, Conn, State};
use crate::wire::{self, Reassembler, Tcp};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

/// The bulk pipes to one device (USB, or a fake in tests).
pub trait Transport: Send + Sync + 'static {
    /// One whole packet to the device.
    fn send(&self, packet: &[u8]) -> io::Result<()>;
    /// What the device sent next: one transfer's bytes, empty after a short
    /// wait with nothing, an error once the device is gone.
    fn receive(&self) -> io::Result<Vec<u8>>;
}

struct Session {
    /// The protocol version the device agreed to; None before it answered.
    version: Option<u32>,
    tx_seq: u16,
    rx_seq: u16,
    next_sport: u16,
    conns: HashMap<u16, Conn>,
    /// Why the session ended.
    gone: Option<String>,
    /// The writer thread's queue.
    out: mpsc::Sender<Vec<u8>>,
}

struct Inner {
    transport: Arc<dyn Transport>,
    session: Mutex<Session>,
    changed: Condvar,
    stop: AtomicBool,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queues one packet, stamped with the session's counters.
    fn send(&self, s: &mut Session, protocol: u32, body: &[u8]) -> io::Result<()> {
        if let Some(why) = &s.gone {
            return Err(io::Error::new(io::ErrorKind::NotConnected, why.clone()));
        }
        let version = s.version.unwrap_or(0);
        let mut seq = (0, 0);
        if version >= 2 {
            // usbmuxd starts both counters again with the setup packet.
            if protocol == wire::SETUP {
                s.tx_seq = 0;
                s.rx_seq = 0xffff;
            }
            seq = (s.tx_seq, s.rx_seq);
            s.tx_seq = s.tx_seq.wrapping_add(1);
        }
        let packet = wire::encode(version, protocol, seq, body);
        s.out.send(packet).map_err(|_| io::Error::new(io::ErrorKind::NotConnected, "the session's writer ended"))
    }

    fn send_tcp(&self, s: &mut Session, tcp: Tcp, payload: &[u8]) -> io::Result<()> {
        self.send(s, wire::TCP, &tcp.encode(payload))
    }

    fn end(&self, why: String) {
        let mut s = self.lock();
        s.gone.get_or_insert(why);
        for c in s.conns.values_mut() {
            c.lost();
        }
        self.changed.notify_all();
    }

    /// One packet from the device.
    fn input(&self, packet: &[u8]) {
        let mut s = self.lock();
        let Ok(p) = wire::decode(s.version.unwrap_or(0), packet) else { return };
        if let Some((_, rx_seq)) = p.seq {
            // As usbmuxd: the host echoes the counter the device last put in
            // its own second field.
            s.rx_seq = rx_seq;
        }
        match p.protocol {
            wire::VERSION if s.version.is_none() && p.body.len() >= 12 => {
                let major = u32::from_be_bytes(p.body[..4].try_into().unwrap());
                if major != 1 && major != 2 {
                    s.gone = Some(format!("the device speaks usbmux version {major}"));
                } else {
                    s.version = Some(major);
                    if major >= 2 {
                        let _ = self.send(&mut s, wire::SETUP, &[0x07]);
                    }
                }
                self.changed.notify_all();
            }
            wire::CONTROL => {
                // 3: error, 5: warning, 7: information.
                if let Some((&kind @ (3 | 5), text)) = p.body.split_first() {
                    eprintln!("usbmux: the device says ({}): {}", if kind == 3 { "error" } else { "warning" }, String::from_utf8_lossy(text).trim_end());
                }
            }
            wire::TCP => {
                let Ok((tcp, payload)) = Tcp::decode(&p.body) else { return };
                let reply = match s.conns.get_mut(&tcp.dport).filter(|c| c.dport == tcp.sport) {
                    Some(c) => c.input(&tcp, payload),
                    // Nothing of ours: reset it, as usbmuxd does, unless it
                    // is a reset itself.
                    None if tcp.flags & wire::RST == 0 => {
                        Some(Tcp { sport: tcp.dport, dport: tcp.sport, seq: 0, ack: tcp.seq, flags: wire::RST, window: 0 })
                    }
                    None => None,
                };
                if let Some(reply) = reply {
                    let _ = self.send_tcp(&mut s, reply, &[]);
                }
                self.changed.notify_all();
            }
            _ => {}
        }
    }

    /// Waits for a change, until `deadline` (None: as long as it takes).
    fn wait<'a>(&self, s: MutexGuard<'a, Session>, deadline: Option<Instant>) -> io::Result<MutexGuard<'a, Session>> {
        match deadline {
            None => Ok(self.changed.wait(s).unwrap_or_else(|e| e.into_inner())),
            Some(d) => {
                let left = d.checked_duration_since(Instant::now()).filter(|l| !l.is_zero());
                let Some(left) = left else { return Err(io::ErrorKind::TimedOut.into()) };
                Ok(self.changed.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0)
            }
        }
    }
}

/// A device's usbmux session.
pub struct Mux {
    inner: Arc<Inner>,
}

impl Mux {
    /// Starts the session: asks for version 2 and waits up to `timeout`
    /// for the device's answer.
    pub fn start(transport: impl Transport, timeout: Duration) -> io::Result<Mux> {
        let (out, queue) = mpsc::channel::<Vec<u8>>();
        let inner = Arc::new(Inner {
            transport: Arc::new(transport),
            session: Mutex::new(Session { version: None, tx_seq: 0, rx_seq: 0xffff, next_sport: 1, conns: HashMap::new(), gone: None, out }),
            changed: Condvar::new(),
            stop: AtomicBool::new(false),
        });
        // The writer: ends with the session (its queue's sender), or when
        // the device takes no more packets.
        let (transport, session): (Arc<dyn Transport>, Weak<Inner>) = (inner.transport.clone(), Arc::downgrade(&inner));
        std::thread::Builder::new().name("usbmux-writer".into()).spawn(move || {
            for packet in queue {
                if let Err(e) = transport.send(&packet) {
                    if let Some(inner) = session.upgrade() {
                        inner.end(format!("sending to the device failed: {e}"));
                    }
                    return;
                }
            }
        })?;
        let reader = inner.clone();
        std::thread::Builder::new().name("usbmux-reader".into()).spawn(move || {
            let mut packets = Reassembler::default();
            while !reader.stop.load(Ordering::Relaxed) {
                match reader.transport.receive() {
                    Ok(data) => match packets.push(&data) {
                        Ok(Some(packet)) => reader.input(&packet),
                        Ok(None) => {}
                        Err(e) => eprintln!("usbmux: {e}"),
                    },
                    Err(e) => return reader.end(format!("the device is gone ({e})")),
                }
            }
        })?;
        let mux = Mux { inner };
        let deadline = Instant::now() + timeout;
        let mut s = mux.inner.lock();
        mux.inner.send(&mut s, wire::VERSION, &wire::version_body(2, 0))?;
        while s.version.is_none() {
            if let Some(why) = &s.gone {
                return Err(io::Error::new(io::ErrorKind::ConnectionAborted, why.clone()));
            }
            s = mux.inner.wait(s, Some(deadline)).map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the device didn't answer usbmux's version request"))?;
        }
        drop(s);
        Ok(mux)
    }

    /// The protocol version the device agreed to.
    pub fn version(&self) -> u32 {
        self.inner.lock().version.unwrap_or(0)
    }

    /// Why the session ended, once it did.
    pub fn gone(&self) -> Option<String> {
        self.inner.lock().gone.clone()
    }

    /// A connection to `port` on the device: refused (ConnectionRefused)
    /// when nothing listens there, TimedOut when the device doesn't answer
    /// within `timeout` (locked since it started, or asleep).
    pub fn connect(&self, port: u16, timeout: Duration) -> io::Result<Stream> {
        let deadline = Instant::now() + timeout;
        let mut s = self.inner.lock();
        if s.conns.len() >= usize::from(u16::MAX) - 1 {
            return Err(io::Error::other("no free usbmux port"));
        }
        let mut sport = s.next_sport;
        while sport == 0 || s.conns.contains_key(&sport) {
            sport = sport.wrapping_add(1);
        }
        s.next_sport = sport.wrapping_add(1);
        let c = Conn::new(sport, port);
        let syn = c.syn();
        s.conns.insert(sport, c);
        if let Err(e) = self.inner.send_tcp(&mut s, syn, &[]) {
            s.conns.remove(&sport);
            return Err(e);
        }
        loop {
            match s.conns[&sport].state {
                State::Connected => break,
                State::Refused => {
                    s.conns.remove(&sport);
                    return Err(io::Error::new(io::ErrorKind::ConnectionRefused, format!("nothing listens on port {port} on the device")));
                }
                State::Closed => {
                    let why = s.gone.clone().unwrap_or_else(|| "the device closed the connection".into());
                    s.conns.remove(&sport);
                    return Err(io::Error::new(io::ErrorKind::ConnectionAborted, why));
                }
                State::Connecting => match self.inner.wait(s, Some(deadline)) {
                    Ok(next) => s = next,
                    Err(_) => {
                        let mut s = self.inner.lock();
                        if let Some(rst) = s.conns.get_mut(&sport).and_then(Conn::close) {
                            let _ = self.inner.send_tcp(&mut s, rst, &[]);
                        }
                        s.conns.remove(&sport);
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "the device does not answer over the cable"));
                    }
                },
            }
        }
        drop(s);
        Ok(Stream { handle: Arc::new(Handle { inner: self.inner.clone(), sport }), read_timeout: None })
    }
}

impl Drop for Mux {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Relaxed);
    }
}

struct Handle {
    inner: Arc<Inner>,
    sport: u16,
}

impl Drop for Handle {
    fn drop(&mut self) {
        let mut s = self.inner.lock();
        if let Some(mut c) = s.conns.remove(&self.sport) {
            if let Some(rst) = c.close() {
                let _ = self.inner.send_tcp(&mut s, rst, &[]);
            }
        }
        self.inner.changed.notify_all();
    }
}

/// A connection to a port on the device. Clones share it; it ends (RST)
/// when the last clone is dropped, or with [`Stream::close`].
#[derive(Clone)]
pub struct Stream {
    handle: Arc<Handle>,
    read_timeout: Option<Duration>,
}

impl Stream {
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) {
        self.read_timeout = timeout;
    }

    /// Ends the connection for every clone: the device gets its RST, reads
    /// still return what came before.
    pub fn close(&self) {
        let inner = &self.handle.inner;
        let mut s = inner.lock();
        if let Some(rst) = s.conns.get_mut(&self.handle.sport).and_then(Conn::close) {
            let _ = inner.send_tcp(&mut s, rst, &[]);
        }
        inner.changed.notify_all();
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let inner = &self.handle.inner;
        let deadline = self.read_timeout.map(|t| Instant::now() + t);
        let mut s = inner.lock();
        loop {
            let Some(c) = s.conns.get_mut(&self.handle.sport) else { return Ok(0) };
            if c.buffered() > 0 {
                let (data, ack) = c.take(buf.len());
                buf[..data.len()].copy_from_slice(&data);
                if let Some(ack) = ack {
                    let _ = inner.send_tcp(&mut s, ack, &[]);
                }
                return Ok(data.len());
            }
            if c.state != State::Connected {
                return Ok(0);
            }
            s = inner.wait(s, deadline).map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, "no answer from the device in time"))?;
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let inner = &self.handle.inner;
        let mut s = inner.lock();
        loop {
            let c = s.conns.get_mut(&self.handle.sport).ok_or(io::ErrorKind::BrokenPipe)?;
            if c.state != State::Connected {
                let why = c.reason.clone().or_else(|| s.gone.clone()).unwrap_or_else(|| "the device closed the connection".into());
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, why));
            }
            let n = c.sendable().min(buf.len()).min(conn::MAX_PAYLOAD);
            if n > 0 {
                let tcp = c.send(n);
                inner.send_tcp(&mut s, tcp, &buf[..n])?;
                return Ok(n);
            }
            s = inner.wait(s, None)?;
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::wire::{ACK, RST, SYN};
    use std::sync::mpsc;

    /// A device on the other end of the pipes: answers version 2, takes
    /// connections on `listening`, echoes what it gets, and gives the host
    /// a 256-byte window at first.
    pub struct Fake {
        to_host: Mutex<mpsc::Receiver<Vec<u8>>>,
        device: Mutex<FakeDevice>,
        pub sent: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    struct FakeDevice {
        out: mpsc::Sender<Vec<u8>>,
        listening: Vec<u16>,
        version: u32,
        seq: u16,
        /// What it puts in its version 2 headers' magic field.
        magic: u32,
        /// Per host port: next seq of the device, bytes acknowledged by the host.
        conns: HashMap<u16, u32>,
    }

    impl FakeDevice {
        fn reply(&mut self, protocol: u32, body: &[u8]) {
            let mut p = wire::encode(if protocol == wire::VERSION { 0 } else { self.version }, protocol, (self.seq, 0), body);
            if protocol != wire::VERSION && self.version >= 2 {
                p[8..12].copy_from_slice(&self.magic.to_be_bytes());
            }
            self.seq = self.seq.wrapping_add(1);
            // Split as USB would: at most 16 KiB per transfer.
            for chunk in p.chunks(wire::MRU) {
                let _ = self.out.send(chunk.to_vec());
            }
        }

        fn tcp(&mut self, to: &Tcp, flags: u8, ack: u32, window: u16, payload: &[u8]) {
            let seq = *self.conns.get(&to.sport).unwrap_or(&0);
            let t = Tcp { sport: to.dport, dport: to.sport, seq, ack, flags, window };
            self.reply(wire::TCP, &t.encode(payload));
            if let Some(s) = self.conns.get_mut(&to.sport) {
                *s += payload.len() as u32;
            }
        }
    }

    impl Fake {
        pub fn new(listening: &[u16]) -> Fake {
            let (out, to_host) = mpsc::channel();
            Fake {
                to_host: Mutex::new(to_host),
                device: Mutex::new(FakeDevice { out, listening: listening.to_vec(), version: 0, seq: 0, magic: wire::MAGIC, conns: HashMap::new() }),
                sent: Arc::default(),
            }
        }

        /// A device whose version 2 headers carry `magic` instead of 0xfeedface.
        pub fn with_magic(self, magic: u32) -> Fake {
            self.device.lock().unwrap().magic = magic;
            self
        }
    }

    impl Transport for Fake {
        fn send(&self, packet: &[u8]) -> io::Result<()> {
            self.sent.lock().unwrap().push(packet.to_vec());
            let mut d = self.device.lock().unwrap();
            let p = wire::decode(d.version, packet)?;
            match p.protocol {
                wire::VERSION => {
                    d.version = 2;
                    d.reply(wire::VERSION, &wire::version_body(2, 0));
                }
                wire::TCP => {
                    let (t, payload) = Tcp::decode(&p.body)?;
                    if t.flags == SYN {
                        if d.listening.contains(&t.dport) {
                            d.conns.insert(t.sport, 0);
                            d.tcp(&t, SYN | ACK, 1, 1, &[]);
                            d.conns.insert(t.sport, 1);
                        } else {
                            d.tcp(&t, RST | ACK, 1, 0, &[]);
                        }
                    } else if t.flags == ACK && !payload.is_empty() {
                        // Acknowledge with a large window, then echo.
                        let ack = t.seq + payload.len() as u32;
                        d.tcp(&t, ACK, ack, 512, &[]);
                        d.tcp(&t, ACK, ack, 512, payload);
                    } else if t.flags == RST {
                        d.conns.remove(&t.sport);
                    }
                }
                _ => {}
            }
            Ok(())
        }

        fn receive(&self) -> io::Result<Vec<u8>> {
            match self.to_host.lock().unwrap().recv_timeout(Duration::from_millis(50)) {
                Ok(data) => Ok(data),
                Err(mpsc::RecvTimeoutError::Timeout) => Ok(Vec::new()),
                Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::ErrorKind::NotConnected.into()),
            }
        }
    }

    #[test]
    fn version_2_then_the_setup_packet() {
        let fake = Fake::new(&[]);
        let sent = fake.sent.clone();
        let mux = Mux::start(fake, Duration::from_secs(5)).unwrap();
        assert_eq!(mux.version(), 2);
        // The reader answers the version with the setup packet, which the
        // writer thread sends: it may still be on its way when start returns.
        let deadline = Instant::now() + Duration::from_secs(5);
        while sent.lock().unwrap().len() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let sent = sent.lock().unwrap();
        assert_eq!(sent[0], wire::encode(0, wire::VERSION, (0, 0), &wire::version_body(2, 0)));
        assert_eq!(sent[1], wire::encode(2, wire::SETUP, (0, 0xffff), &[7]));
    }

    #[test]
    fn a_connection_carries_bytes_both_ways_beyond_the_window() {
        let mux = Mux::start(Fake::new(&[62078]), Duration::from_secs(5)).unwrap();
        let mut s = mux.connect(62078, Duration::from_secs(5)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5)));
        // Larger than the first 256-byte window and than one segment: the
        // writer waits for the device's ACKs, the reader reassembles.
        let message: Vec<u8> = (0..100_000u32).map(|i| i as u8).collect();
        let mut writer = s.clone();
        let sending = message.clone();
        let w = std::thread::spawn(move || writer.write_all(&sending).unwrap());
        let mut back = vec![0u8; message.len()];
        s.read_exact(&mut back).unwrap();
        w.join().unwrap();
        assert!(back == message);
    }

    #[test]
    fn a_device_with_another_magic_is_understood() {
        // iOS 13.3 on an iPhone 7 Plus answers with 0xfaceface (#395).
        let mux = Mux::start(Fake::new(&[62078]).with_magic(0xface_face), Duration::from_secs(5)).unwrap();
        let mut s = mux.connect(62078, Duration::from_secs(5)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5)));
        s.write_all(b"hello").unwrap();
        let mut back = [0u8; 5];
        s.read_exact(&mut back).unwrap();
        assert_eq!(&back, b"hello");
    }

    #[test]
    fn a_port_nobody_listens_on_is_refused() {
        let mux = Mux::start(Fake::new(&[62078]), Duration::from_secs(5)).unwrap();
        let e = mux.connect(22, Duration::from_secs(5)).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::ConnectionRefused);
        // The next connection gets another port of its own.
        assert!(mux.connect(62078, Duration::from_secs(5)).is_ok());
    }

    #[test]
    fn dropping_the_last_clone_resets_the_connection() {
        let fake = Fake::new(&[62078]);
        let sent = fake.sent.clone();
        let mux = Mux::start(fake, Duration::from_secs(5)).unwrap();
        let s = mux.connect(62078, Duration::from_secs(5)).unwrap();
        let other = s.clone();
        drop(s);
        let resets = || sent.lock().unwrap().iter().filter(|p| wire::decode(2, p).is_ok_and(|p| p.protocol == wire::TCP && p.body[13] == RST)).count();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(resets(), 0);
        drop(other);
        // Sent by the writer thread.
        let started = Instant::now();
        while resets() == 0 && started.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(resets(), 1);
    }

    /// A device that never answers the version request.
    struct Silent;
    impl Transport for Silent {
        fn send(&self, _: &[u8]) -> io::Result<()> {
            Ok(())
        }
        fn receive(&self) -> io::Result<Vec<u8>> {
            std::thread::sleep(Duration::from_millis(20));
            Ok(Vec::new())
        }
    }

    /// A device unplugged at once.
    struct Unplugged;
    impl Transport for Unplugged {
        fn send(&self, _: &[u8]) -> io::Result<()> {
            Ok(())
        }
        fn receive(&self) -> io::Result<Vec<u8>> {
            Err(io::ErrorKind::NotConnected.into())
        }
    }

    /// A device that takes the version exchange, then no packet until the
    /// gate opens.
    struct Stuck {
        fake: Fake,
        gate: Arc<(Mutex<bool>, Condvar)>,
    }
    impl Transport for Stuck {
        fn send(&self, packet: &[u8]) -> io::Result<()> {
            if wire::decode(2, packet).is_ok_and(|p| p.protocol == wire::TCP) {
                let (open, cv) = &*self.gate;
                let mut o = open.lock().unwrap();
                while !*o {
                    o = cv.wait(o).unwrap();
                }
            }
            self.fake.send(packet)
        }
        fn receive(&self) -> io::Result<Vec<u8>> {
            self.fake.receive()
        }
    }

    #[test]
    fn a_device_slow_to_take_a_packet_holds_up_no_one_else() {
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let mux = Arc::new(Mux::start(Stuck { fake: Fake::new(&[62078]), gate: gate.clone() }, Duration::from_secs(5)).unwrap());
        let connecting = {
            let mux = mux.clone();
            std::thread::spawn(move || mux.connect(62078, Duration::from_secs(10)).map(drop))
        };
        std::thread::sleep(Duration::from_millis(100));
        // The SYN waits in the queue; the session isn't held meanwhile.
        let asked = Instant::now();
        assert_eq!(mux.version(), 2);
        assert!(mux.gone().is_none());
        assert!(asked.elapsed() < Duration::from_millis(500));
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        connecting.join().unwrap().unwrap();
    }

    #[test]
    fn a_silent_or_gone_device_fails_in_time() {
        let started = Instant::now();
        assert_eq!(Mux::start(Silent, Duration::from_millis(200)).err().unwrap().kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(Mux::start(Unplugged, Duration::from_secs(5)).is_err());
    }
}
