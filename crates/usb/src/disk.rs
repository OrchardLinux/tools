//! The disk protocol, host side: serves a disk file on this computer to
//! the device's `orchard-disk-usb`, which hands it to the kernel as a block
//! device (orchard's `docs/disk-protocol.md`, version 1).
//!
//! The host says Hello with the disk's size and id; after that the device
//! sends the kernel's network block device requests as they are, and the
//! host answers each from the file in its order. A write is answered once
//! it is in the file, a flush once it is on the disk (`F_FULLFSYNC` on
//! macOS). The device keeps every request until it is answered, so a host
//! that loses the link opens a new session with the same disk and the
//! device sends again what is still owed. A device that finds its session
//! stuck halts its IN endpoint: the host's read stalls, and it starts a new
//! session the same way.
use crate::error::{Fault, Kind};
use crate::install::{needs_zlp, Inbound, Outbound};
use crate::{Device, Error};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const CLASS: u8 = 0xff;
pub const SUBCLASS: u8 = 0x4f;
pub const PROTOCOL: u8 = 0x02;
pub const VERSION: u32 = 1;
/// A disk is whole blocks of this size.
pub const BLOCK: u64 = 4096;
const HELLO: usize = 32;
const ARM32_OUT_CHUNKS: u32 = 1;
/// Full chunks end with a short packet below the 32-bit DWC2 receiver's 16 KiB read.
const ARM32_OUT: usize = (8 << 10) - 16;
const _: () = assert!(
    ARM32_OUT < 16 * 1024
        && !ARM32_OUT.is_multiple_of(64)
        && !ARM32_OUT.is_multiple_of(512)
        && !ARM32_OUT.is_multiple_of(1024)
);
const REQUEST: usize = 28;
const REQUEST_MAGIC: u32 = 0x2560_9513;
const REPLY_MAGIC: u32 = 0x6744_6698;
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// How often a waiting write checks that it may wait longer.
const WRITE_SLICE: Duration = Duration::from_secs(1);
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// The most one request may ask for; the device holds the kernel lower.
const MAX_REQUEST: u32 = 32 << 20;
const EIO: u32 = 5;
const EINVAL: u32 = 22;

/// What the device said to the Hello.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// It serves this disk (attached now, or the one it had).
    Attached,
    /// It already has another disk.
    OtherDisk,
    /// It has this disk, with another size.
    OtherSize,
    /// It couldn't attach the disk, or speaks another version.
    NotAttached,
    Unknown(u32),
}

impl Status {
    fn from(value: u32) -> Status {
        match value {
            0 => Status::Attached,
            1 => Status::OtherDisk,
            2 => Status::OtherSize,
            3 => Status::NotAttached,
            v => Status::Unknown(v),
        }
    }
}

/// How serving ended.
#[derive(Debug)]
pub enum End {
    /// The device's kernel let the disk go (shut down cleanly).
    Detached,
    /// The device didn't take this disk.
    Refused(Status),
    /// The link went: unplugged, or the device restarted. What the device
    /// still owes it sends again in the next session.
    Lost(Error),
}

/// A disk file: whole blocks, with its GPT's disk GUID as its id.
pub struct Disk {
    file: File,
    pub size: u64,
    pub id: [u8; 16],
}

impl Disk {
    pub fn open(path: &Path) -> std::io::Result<Disk> {
        let file = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
        let size = file.metadata()?.len();
        let invalid = |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{}: {what}", path.display()));
        if size == 0 || size % BLOCK != 0 {
            return Err(invalid("not whole 4 KiB blocks"));
        }
        let id = disk_guid(&file).ok_or_else(|| invalid("no GPT"))?;
        Ok(Disk { file, size, id })
    }
}

/// The GPT's disk GUID, with 512- or 4096-byte sectors.
pub fn disk_guid(file: &File) -> Option<[u8; 16]> {
    [512u64, 4096].iter().find_map(|&sector| {
        let mut header = [0u8; 92];
        file.read_exact_at(&mut header, sector).ok()?;
        (&header[..8] == b"EFI PART").then(|| header[56..72].try_into().unwrap())
    })
}

fn hello(disk: &Disk) -> [u8; HELLO] {
    let mut out = [0u8; HELLO];
    out[..4].copy_from_slice(b"ORDK");
    out[4..8].copy_from_slice(&VERSION.to_le_bytes());
    out[8..16].copy_from_slice(&disk.size.to_le_bytes());
    out[16..].copy_from_slice(&disk.id);
    out
}

fn reply(handle: u64, error: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    out.extend_from_slice(&REPLY_MAGIC.to_be_bytes());
    out.extend_from_slice(&error.to_be_bytes());
    out.extend_from_slice(&handle.to_be_bytes());
    out
}

/// One request as the device sent it.
#[derive(Debug)]
struct Request {
    flags: u16,
    kind: u16,
    handle: u64,
    offset: u64,
    length: u32,
    data: Vec<u8>,
}

enum Incoming {
    Hello(Status, u32),
    Request(Request),
}

/// Takes the byte stream apart: the Hello answer, then requests. It ends
/// with its session (`ended`): a reader left over would keep the interface
/// claimed and take the next session's first transfers.
fn reader(mut input: impl Inbound, to: mpsc::Sender<Result<Incoming, Fault>>, ended: &AtomicBool) {
    let mut buffer: Vec<u8> = Vec::new();
    let mut greeted = false;
    loop {
        if ended.load(Ordering::SeqCst) {
            return;
        }
        match input.read(Duration::from_millis(500)) {
            Ok(bytes) => buffer.extend_from_slice(&bytes),
            Err(f) if f.kind == Kind::Timeout => continue,
            Err(f) => {
                let _ = to.send(Err(f));
                return;
            }
        }
        loop {
            if !greeted {
                if buffer.len() < HELLO {
                    break;
                }
                let status = if &buffer[..4] != b"ORDK" {
                    let _ = to.send(Err(Fault::unexpected("the device's disk program didn't answer the Hello")));
                    return;
                } else if u32::from_le_bytes(buffer[4..8].try_into().unwrap()) != VERSION {
                    Status::NotAttached
                } else {
                    Status::from(u32::from_le_bytes(buffer[8..12].try_into().unwrap()))
                };
                let flags = u32::from_le_bytes(buffer[12..16].try_into().unwrap());
                buffer.drain(..HELLO);
                greeted = true;
                if to.send(Ok(Incoming::Hello(status, flags))).is_err() {
                    return;
                }
                continue;
            }
            if buffer.len() < REQUEST {
                break;
            }
            let be32 = |at: usize| u32::from_be_bytes(buffer[at..at + 4].try_into().unwrap());
            let be64 = |at: usize| u64::from_be_bytes(buffer[at..at + 8].try_into().unwrap());
            let (magic, length) = (be32(0), be32(24));
            if magic != REQUEST_MAGIC || length > MAX_REQUEST {
                let _ = to.send(Err(Fault::unexpected("the device sent a malformed disk request")));
                return;
            }
            let kind = u16::from_be_bytes([buffer[6], buffer[7]]);
            let carries = if kind == 1 { length as usize } else { 0 };
            if buffer.len() < REQUEST + carries {
                break;
            }
            let request = Request {
                flags: u16::from_be_bytes([buffer[4], buffer[5]]),
                kind,
                handle: be64(8),
                offset: be64(16),
                length,
                data: buffer[REQUEST..REQUEST + carries].to_vec(),
            };
            buffer.drain(..REQUEST + carries);
            if to.send(Ok(Incoming::Request(request))).is_err() {
                return;
            }
        }
    }
}

/// Makes what was written so far survive a power cut of this computer.
fn full_sync(file: &File) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        // fsync only reaches the drive's cache on macOS.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) } == 0 {
            return Ok(());
        }
    }
    file.sync_all()
}

/// Gives a trimmed range back to the computer's filesystem; best effort.
fn punch(file: &File, offset: u64, length: u64) {
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "linux")]
    unsafe {
        libc::fallocate(
            file.as_raw_fd(),
            libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
            offset as libc::off_t,
            length as libc::off_t,
        );
    }
    #[cfg(target_os = "macos")]
    unsafe {
        let hole = libc::fpunchhole_t { fp_flags: 0, reserved: 0, fp_offset: offset as libc::off_t, fp_length: length as libc::off_t };
        libc::fcntl(file.as_raw_fd(), libc::F_PUNCHHOLE, &hole);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = (file.as_raw_fd(), offset, length);
}

/// The answer to one request: the reply (with a read's data), or None for
/// the device letting the disk go.
fn answer(disk: &Disk, r: &Request) -> Option<Vec<u8>> {
    let inside = r.offset.checked_add(r.length as u64).is_some_and(|end| end <= disk.size);
    let done = |result: std::io::Result<()>| reply(r.handle, if result.is_ok() { 0 } else { EIO });
    Some(match r.kind {
        0 if inside => {
            let mut out = reply(r.handle, 0);
            out.resize(16 + r.length as usize, 0);
            if disk.file.read_exact_at(&mut out[16..], r.offset).is_err() {
                return Some(reply(r.handle, EIO));
            }
            out
        }
        1 if inside => done(disk.file.write_all_at(&r.data, r.offset).and_then(|()| {
            // FUA: this write on the disk before it is answered.
            if r.flags & 1 != 0 {
                disk.file.sync_data()
            } else {
                Ok(())
            }
        })),
        2 => {
            let _ = full_sync(&disk.file);
            return None;
        }
        3 => done(full_sync(&disk.file)),
        4 if inside => {
            punch(&disk.file, r.offset, r.length as u64);
            reply(r.handle, 0)
        }
        _ => reply(r.handle, EINVAL),
    })
}

/// A write's `alive` for the disk program: it shows life for `limit` from now.
fn within(limit: Duration) -> impl Fn() -> bool {
    let start = Instant::now();
    move || start.elapsed() < limit
}

fn write_answer(out: &mut impl Outbound, bytes: &[u8], flags: u32) -> Result<(), Fault> {
    let alive = within(WRITE_TIMEOUT);
    let packet = out.packet();
    if flags & ARM32_OUT_CHUNKS == 0 || packet == 0 {
        return out.write(bytes, &alive);
    }
    let mut chunks = bytes.chunks_exact(ARM32_OUT);
    for chunk in &mut chunks {
        out.write(chunk, &alive)?;
    }
    let tail = chunks.remainder();
    if !tail.is_empty() {
        out.write(tail, &alive)?;
        if needs_zlp(tail.len(), packet) {
            out.write(&[], &alive)?;
        }
    }
    Ok(())
}

/// One session over an opened link: Hello, then answers until the link goes
/// or the device lets the disk go. Its reader has stopped when it returns.
pub(crate) fn serve_link(disk: &Disk, out: impl Outbound, input: impl Inbound) -> End {
    serve_link_told(disk, out, input, &|| {})
}

/// [`serve_link`]; `attached` is called once the device has taken the disk
/// in this session.
fn serve_link_told(disk: &Disk, out: impl Outbound, input: impl Inbound, attached: &dyn Fn()) -> End {
    let ended = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let reading = {
        let ended = ended.clone();
        std::thread::spawn(move || reader(input, tx, &ended))
    };
    let end = session(disk, out, rx, attached);
    ended.store(true, Ordering::SeqCst);
    let _ = reading.join();
    end
}

fn session(disk: &Disk, mut out: impl Outbound, rx: mpsc::Receiver<Result<Incoming, Fault>>, attached: &dyn Fn()) -> End {
    let lost = |fault: Fault| End::Lost(Error { action: "serve the disk", kind: fault.kind, detail: fault.detail });
    if let Err(f) = out.write(&hello(disk), &within(WRITE_TIMEOUT)) {
        return lost(f);
    }
    let flags = match rx.recv_timeout(HELLO_TIMEOUT) {
        Ok(Ok(Incoming::Hello(Status::Attached, flags))) => flags,
        Ok(Ok(Incoming::Hello(status, _))) => return End::Refused(status),
        Ok(Ok(Incoming::Request(_))) => unreachable!("requests come after the Hello"),
        Ok(Err(f)) => return lost(f),
        Err(RecvTimeoutError::Timeout) => return lost(Fault::new(Kind::Timeout, "the device didn't answer the Hello")),
        Err(RecvTimeoutError::Disconnected) => return lost(Fault::new(Kind::Disconnected, "the link closed")),
    };
    attached();
    loop {
        let request = match rx.recv() {
            Ok(Ok(Incoming::Request(r))) => r,
            Ok(Ok(Incoming::Hello(..))) => unreachable!("one Hello per session"),
            Ok(Err(f)) => return lost(f),
            Err(_) => return lost(Fault::new(Kind::Disconnected, "the link closed")),
        };
        match answer(disk, &request) {
            Some(bytes) => {
                if let Err(f) = write_answer(&mut out, &bytes, flags) {
                    return lost(f);
                }
            }
            None => return End::Detached,
        }
    }
}

/// Whether the device at `device`'s place on USB has the disk program's
/// interface, read off its descriptors without opening it. An install
/// system started for an install into the device's own storage has none.
pub fn has_interface(device: &Device) -> Result<bool, Error> {
    usb_link::has_interface(device).map_err(|f| Error { action: "look for the device's disk interface", kind: f.kind, detail: f.detail })
}

/// One session with the device's disk program over USB.
pub fn serve(device: &Device, disk: &Disk) -> End {
    serve_told(device, disk, &|| {})
}

/// [`serve`]; `attached` is called once the device has taken the disk in
/// this session: from then on it is served.
pub fn serve_told(device: &Device, disk: &Disk, attached: &dyn Fn()) -> End {
    match usb_link::open(device) {
        Ok((out, input)) => serve_link_told(disk, out, input, attached),
        Err(f) => End::Lost(Error { action: "open the device's disk interface", kind: f.kind, detail: f.detail }),
    }
}

/// One session with `orchard-disk-usb --test DIR` on its Unix socket
/// (DIR/socket), as tests and development run it.
pub fn serve_socket(path: &Path, disk: &Disk) -> End {
    let connected = std::os::unix::net::UnixStream::connect(path).and_then(|s| Ok((s.try_clone()?, s)));
    match connected {
        Ok((out, input)) => serve_link(disk, SocketOut(out), SocketIn(input)),
        Err(e) => End::Lost(Error { action: "connect to the disk program", kind: Kind::Disconnected, detail: e.to_string() }),
    }
}

struct SocketOut(std::os::unix::net::UnixStream);
struct SocketIn(std::os::unix::net::UnixStream);

impl Outbound for SocketOut {
    fn write(&mut self, data: &[u8], _: &dyn Fn() -> bool) -> Result<(), Fault> {
        use std::io::Write;
        self.0.write_all(data).map_err(|e| Fault::new(Kind::Disconnected, e.to_string()))
    }
}

impl Inbound for SocketIn {
    fn read(&mut self, timeout: Duration) -> Result<Vec<u8>, Fault> {
        use std::io::Read;
        let _ = self.0.set_read_timeout(Some(timeout));
        let mut buffer = vec![0u8; 1 << 20];
        match self.0.read(&mut buffer) {
            Ok(0) => Err(Fault::new(Kind::Disconnected, "the disk program closed the socket")),
            Ok(n) => {
                buffer.truncate(n);
                Ok(buffer)
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                Err(Fault::new(Kind::Timeout, "quiet"))
            }
            Err(e) => Err(Fault::new(Kind::Disconnected, e.to_string())),
        }
    }
}

/// What a read on the device's IN endpoint got. A read its timeout ended
/// keeps the bytes that came before: the device sends a request in pieces
/// (`orchard-disk-usb`, a few KiB each), and a pause between two of them
/// must not lose the first.
fn received(status: Result<(), nusb::transfer::TransferError>, bytes: &[u8]) -> Result<Vec<u8>, Fault> {
    match status {
        Err(nusb::transfer::TransferError::Cancelled) if !bytes.is_empty() => Ok(bytes.to_vec()),
        status => status.map(|()| bytes.to_vec()).map_err(Fault::from),
    }
}

/// The real link: the disk program's vendor interface, found by class,
/// subclass and protocol on the device at the discovered location.
mod usb_link {
    use super::*;
    use crate::discovery::location;
    use nusb::descriptors::TransferType;
    use nusb::transfer::{Buffer, Bulk, In, Out};
    use nusb::MaybeFuture;

    pub struct UsbOut(nusb::Endpoint<Bulk, Out>, #[allow(dead_code)] nusb::Device);
    pub struct UsbIn(nusb::Endpoint<Bulk, In>);

    impl Outbound for UsbOut {
        fn packet(&self) -> usize {
            self.0.max_packet_size()
        }

        fn write(&mut self, data: &[u8], alive: &dyn Fn() -> bool) -> Result<(), Fault> {
            self.0.submit(data.to_vec().into());
            let done = loop {
                if let Some(done) = self.0.wait_next_complete(WRITE_SLICE) {
                    break done;
                }
                if !alive() {
                    self.0.cancel_all();
                    while self.0.wait_next_complete(WRITE_SLICE).is_none() {}
                    return Err(Fault::new(Kind::Timeout, "the device's disk program stopped taking data"));
                }
            };
            done.status?;
            if done.actual_len != data.len() {
                return Err(Fault::unexpected("incomplete write to the device's disk program"));
            }
            Ok(())
        }
    }

    impl Inbound for UsbIn {
        fn read(&mut self, timeout: Duration) -> Result<Vec<u8>, Fault> {
            // Whole packets. A larger request comes over several reads.
            let packet = self.0.max_packet_size().max(1);
            let len = ((1 << 20) + 4096usize).div_ceil(packet) * packet;
            let done = self.0.transfer_blocking(Buffer::new(len), timeout);
            received(done.status, &done.buffer[..done.actual_len])
        }
    }

    #[track_caller]
    pub fn has_interface(device: &Device) -> Result<bool, Fault> {
        crate::guard::fault("looking at a USB device")?;
        let info = nusb::list_devices()
            .wait()?
            .find(|i| location(i) == device.location)
            .ok_or_else(|| Fault::new(Kind::Disconnected, "the device is gone"))?;
        let has = info.interfaces().any(|i| (i.class(), i.subclass(), i.protocol()) == (CLASS, SUBCLASS, PROTOCOL));
        Ok(has)
    }

    #[track_caller]
    pub fn open(device: &Device) -> Result<(UsbOut, UsbIn), Fault> {
        crate::guard::fault("opening a USB device")?;
        let info = nusb::list_devices()
            .wait()?
            .find(|i| location(i) == device.location)
            .ok_or_else(|| Fault::new(Kind::Disconnected, "the device is gone"))?;
        // A serial number that names an ECID must name this device's.
        let ecid = info.serial_number().map(crate::Identity::parse).and_then(|id| id.ecid);
        if ecid.is_some() && ecid != device.identity.ecid {
            return Err(Fault::new(Kind::WrongMode, "this is another device"));
        }
        let opened = crate::error::open_device(&info)?;
        let config = opened.active_configuration().map_err(|e| Fault::new(Kind::Other, e.to_string()))?;
        let mut found = None;
        for setting in config.interface_alt_settings() {
            if (setting.class(), setting.subclass(), setting.protocol()) != (CLASS, SUBCLASS, PROTOCOL) {
                continue;
            }
            let bulk = |dir_in: bool| {
                setting
                    .endpoints()
                    .find(|e| e.transfer_type() == TransferType::Bulk && (e.address() & 0x80 != 0) == dir_in)
                    .map(|e| e.address())
            };
            if let (Some(i), Some(o)) = (bulk(true), bulk(false)) {
                found = Some((setting.interface_number(), i, o));
                break;
            }
        }
        let (number, ep_in, ep_out) =
            found.ok_or_else(|| Fault::new(Kind::Unsupported, "the device has no disk interface"))?;
        let mut tries = 0;
        let interface = loop {
            match opened.claim_interface(number).wait() {
                Ok(i) => break i,
                Err(_) if tries < 20 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(250));
                }
                Err(e) => return Err(e.into()),
            }
        };
        // A fresh session on the device: what was half-sent is dropped, and
        // the device sends again what it still owes.
        interface.set_alt_setting(0).wait()?;
        std::thread::sleep(crate::wire::AFTER_RESET);
        let mut input = interface.endpoint::<Bulk, In>(ep_in)?;
        let output = interface.endpoint::<Bulk, Out>(ep_out)?;
        // The device halts its IN endpoint to end a stuck session, and
        // clears that itself on the Hello; this clears this computer's side.
        let _ = input.clear_halt().wait();
        Ok((UsbOut(output, opened), UsbIn(input)))
    }
}

#[cfg(test)]
mod tests;
