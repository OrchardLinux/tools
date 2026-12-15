//! AFC, the file service of a device running iOS or iPadOS, read-only: the
//! media folder (`com.apple.afc`, rooted at `/var/mobile/Media`) where the
//! companion's helper keeps the split's copy, and the crash reports
//! (`com.apple.crashreportcopymobile`, an AFC rooted at the reports), which
//! hold a panic's report after the device restarted. Files are copied, never
//! removed: Settings' Analytics Data keeps them for the user.
//!
//! AFC's framing: a 40-byte header (magic `CFA6LPAA`, the whole packet's
//! length, the length of header and header data, a packet number and the
//! operation, all 64-bit little-endian), the operation's header data, then
//! its payload.
use crate::lockdown;
use orchard_cache::{Code, Error, Result};
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

const MAGIC: &[u8; 8] = b"CFA6LPAA";
const HEADER: u64 = 40;
/// The longest answer read (a panic report is a few hundred KiB).
const MAX_PACKET: u64 = 16 << 20;

const STATUS: u64 = 0x01;
const DATA: u64 = 0x02;
const READ_DIR: u64 = 0x03;
const GET_FILE_INFO: u64 = 0x0a;
const FILE_OPEN: u64 = 0x0d;
const FILE_OPEN_RESULT: u64 = 0x0e;
const FILE_READ: u64 = 0x0f;
const FILE_CLOSE: u64 = 0x14;
/// FILE_OPEN's mode: read only.
const READ_ONLY: u64 = 1;
/// STATUS's code for a path that isn't there.
const NO_SUCH_FILE: u64 = 8;

fn fail(message: impl Into<String>) -> Error {
    Error::new(Code::Network, message.into())
}

/// An AFC connection.
pub struct Afc<S> {
    stream: S,
    number: u64,
}

/// A file's size and when it was last changed (Unix seconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Info {
    pub size: u64,
    pub modified: u64,
}

impl<S: Read + Write> Afc<S> {
    pub fn new(stream: S) -> Afc<S> {
        Afc { stream, number: 0 }
    }

    fn send(&mut self, operation: u64, header: &[u8], payload: &[u8]) -> Result<()> {
        let this = HEADER + header.len() as u64;
        let mut packet = Vec::with_capacity(this as usize + payload.len());
        packet.extend_from_slice(MAGIC);
        for v in [this + payload.len() as u64, this, self.number, operation] {
            packet.extend_from_slice(&v.to_le_bytes());
        }
        packet.extend_from_slice(header);
        packet.extend_from_slice(payload);
        self.number += 1;
        self.stream.write_all(&packet)?;
        Ok(())
    }

    /// One answer: its operation, header data and payload.
    fn receive(&mut self) -> Result<(u64, Vec<u8>, Vec<u8>)> {
        let mut header = [0u8; HEADER as usize];
        self.stream.read_exact(&mut header)?;
        if &header[..8] != MAGIC {
            return Err(fail("the device's file service sent something that isn't AFC"));
        }
        let field = |i: usize| u64::from_le_bytes(header[8 + 8 * i..16 + 8 * i].try_into().unwrap());
        let (whole, this, operation) = (field(0), field(1), field(3));
        if this < HEADER || whole < this || whole > MAX_PACKET {
            return Err(fail("the device's file service sent a malformed packet"));
        }
        let mut data = vec![0u8; (this - HEADER) as usize];
        self.stream.read_exact(&mut data)?;
        let mut payload = vec![0u8; (whole - this) as usize];
        self.stream.read_exact(&mut payload)?;
        Ok((operation, data, payload))
    }

    /// An answer that is data (or a status, an error unless 0).
    fn expect(&mut self, wanted: u64) -> Result<(Vec<u8>, Vec<u8>)> {
        let (operation, data, payload) = self.receive()?;
        if operation == STATUS {
            let code = data.get(..8).map_or(u64::MAX, |b| u64::from_le_bytes(b.try_into().unwrap()));
            return match code {
                0 if wanted == STATUS => Ok((data, payload)),
                NO_SUCH_FILE => Err(Error::new(Code::NotFound, "no such file on the device")),
                code => Err(fail(format!("the device's file service answered with error {code}"))),
            };
        }
        if operation != wanted {
            return Err(fail(format!("the device's file service answered operation {operation:#x}")));
        }
        Ok((data, payload))
    }

    fn path(path: &str) -> Vec<u8> {
        let mut bytes = path.as_bytes().to_vec();
        bytes.push(0);
        bytes
    }

    /// The names in a folder, without `.` and `..`.
    pub fn list(&mut self, dir: &str) -> Result<Vec<String>> {
        self.send(READ_DIR, &Self::path(dir), &[])?;
        let (_, payload) = self.expect(DATA)?;
        Ok(strings(&payload).into_iter().filter(|n| n != "." && n != "..").collect())
    }

    pub fn info(&mut self, path: &str) -> Result<Info> {
        self.send(GET_FILE_INFO, &Self::path(path), &[])?;
        let (_, payload) = self.expect(DATA)?;
        Ok(parse_info(&payload))
    }

    /// The whole file, up to `limit` bytes.
    pub fn read(&mut self, path: &str, limit: u64) -> Result<Vec<u8>> {
        let mut open = READ_ONLY.to_le_bytes().to_vec();
        open.extend(Self::path(path));
        self.send(FILE_OPEN, &open, &[])?;
        let (data, _) = self.expect(FILE_OPEN_RESULT)?;
        let handle = data.get(..8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).ok_or_else(|| fail("the device opened the file without a handle"))?;
        let mut out = Vec::new();
        let result = (|| -> Result<()> {
            while (out.len() as u64) < limit {
                let mut request = handle.to_le_bytes().to_vec();
                request.extend((limit - out.len() as u64).min(1 << 20).to_le_bytes());
                self.send(FILE_READ, &request, &[])?;
                let (_, payload) = self.expect(DATA)?;
                if payload.is_empty() {
                    break;
                }
                out.extend(payload);
            }
            Ok(())
        })();
        let _ = self.send(FILE_CLOSE, &handle.to_le_bytes(), &[]).and_then(|()| self.expect(STATUS).map(drop));
        result.map(|()| out)
    }
}

/// NUL-separated strings.
fn strings(payload: &[u8]) -> Vec<String> {
    payload.split(|b| *b == 0).filter(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect()
}

/// GET_FILE_INFO's pairs (`st_size`, `st_mtime` in nanoseconds, …).
fn parse_info(payload: &[u8]) -> Info {
    let parts = strings(payload);
    let value = |key: &str| parts.chunks(2).find(|p| p[0] == key).and_then(|p| p.get(1)).and_then(|v| v.parse::<u64>().ok());
    Info { size: value("st_size").unwrap_or(0), modified: value("st_mtime").unwrap_or(0) / 1_000_000_000 }
}

/// The media folder of the device with this UDID.
pub fn media(socket: &Path, udid: &str) -> Result<Afc<lockdown::Service>> {
    Ok(Afc::new(lockdown::start_service(socket, udid, "com.apple.afc")?))
}

/// The device's crash reports: the mover first, which puts new reports
/// (a panic's among them) where the copy service serves them, and answers
/// "ping" once it has.
pub fn crash_reports(socket: &Path, udid: &str) -> Result<Afc<lockdown::Service>> {
    if let Ok(mut mover) = lockdown::start_service(socket, udid, "com.apple.crashreportmover") {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut said = Vec::new();
        let mut buffer = [0u8; 16];
        while Instant::now() < deadline && !said.windows(4).any(|w| w == b"ping") {
            match mover.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => said.extend_from_slice(&buffer[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(_) => break,
            }
        }
    }
    Ok(Afc::new(lockdown::start_service(socket, udid, "com.apple.crashreportcopymobile")?))
}

/// A kernel panic's report: `panic-full-2026-11-25-214340.000.ips`.
pub fn is_panic(name: &str) -> bool {
    name.starts_with("panic-full-") && name.ends_with(".ips")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::os::unix::net::UnixStream;

    /// An AFC server on one end of a socket pair, serving `files` (path →
    /// contents, modified at `mtime` Unix seconds).
    pub fn serve(files: BTreeMap<String, (Vec<u8>, u64)>) -> UnixStream {
        let (host, mut device) = UnixStream::pair().unwrap();
        std::thread::spawn(move || {
            let mut handles: BTreeMap<u64, (Vec<u8>, usize)> = BTreeMap::new();
            let reply = |s: &mut UnixStream, number: u64, operation: u64, data: &[u8], payload: &[u8]| {
                let this = HEADER + data.len() as u64;
                let mut p = MAGIC.to_vec();
                for v in [this + payload.len() as u64, this, number, operation] {
                    p.extend(v.to_le_bytes());
                }
                p.extend(data);
                p.extend(payload);
                s.write_all(&p).unwrap();
            };
            loop {
                let mut header = [0u8; 40];
                if device.read_exact(&mut header).is_err() {
                    return;
                }
                let field = |i: usize| u64::from_le_bytes(header[8 + 8 * i..16 + 8 * i].try_into().unwrap());
                let mut rest = vec![0u8; (field(0) - 40) as usize];
                device.read_exact(&mut rest).unwrap();
                let (number, op) = (field(2), field(3));
                let text = |b: &[u8]| String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap()).into_owned();
                let status = |code: u64| code.to_le_bytes().to_vec();
                match op {
                    READ_DIR => {
                        let dir = text(&rest);
                        let prefix = if dir == "/" { String::new() } else { format!("{}/", dir.trim_end_matches('/')) };
                        let mut names = b".\0..\0".to_vec();
                        for path in files.keys().filter_map(|p| p.strip_prefix(&prefix)).filter(|p| !p.contains('/')) {
                            names.extend(path.as_bytes());
                            names.push(0);
                        }
                        reply(&mut device, number, DATA, &[], &names);
                    }
                    GET_FILE_INFO => match files.get(&text(&rest)) {
                        Some((bytes, mtime)) => {
                            let pairs = format!("st_size\0{}\0st_blocks\0{}\0st_nlink\x001\0st_ifmt\0S_IFREG\0st_mtime\0{}\0", bytes.len(), bytes.len() / 512 + 1, mtime * 1_000_000_000);
                            reply(&mut device, number, DATA, &[], pairs.as_bytes());
                        }
                        None => reply(&mut device, number, STATUS, &status(NO_SUCH_FILE), &[]),
                    },
                    FILE_OPEN => match files.get(&text(&rest[8..])) {
                        Some((bytes, _)) => {
                            let handle = handles.len() as u64 + 1;
                            handles.insert(handle, (bytes.clone(), 0));
                            reply(&mut device, number, FILE_OPEN_RESULT, &handle.to_le_bytes(), &[]);
                        }
                        None => reply(&mut device, number, STATUS, &status(NO_SUCH_FILE), &[]),
                    },
                    FILE_READ => {
                        let handle = u64::from_le_bytes(rest[..8].try_into().unwrap());
                        let length = u64::from_le_bytes(rest[8..16].try_into().unwrap()) as usize;
                        // Small chunks: the reader loops.
                        let (bytes, at) = handles.get_mut(&handle).unwrap();
                        let end = (*at + length.min(7)).min(bytes.len());
                        let chunk = bytes[*at..end].to_vec();
                        *at = end;
                        reply(&mut device, number, DATA, &[], &chunk);
                    }
                    FILE_CLOSE => reply(&mut device, number, STATUS, &status(0), &[]),
                    _ => reply(&mut device, number, STATUS, &status(1), &[]),
                }
            }
        });
        host
    }

    #[test]
    fn lists_reads_and_dates_files_and_says_what_isnt_there() {
        let mut files = BTreeMap::new();
        files.insert("Orchard/split.json".to_owned(), (b"{\"status\":\"running\"}\n".to_vec(), 1_796_000_000));
        files.insert("panic-full-2026-11-25-214340.000.ips".to_owned(), (vec![b'x'; 100], 1_796_000_100));
        let mut afc = Afc::new(serve(files));
        assert_eq!(afc.read("Orchard/split.json", 1 << 20).unwrap(), b"{\"status\":\"running\"}\n");
        assert_eq!(afc.read("Orchard/split.json", 5).unwrap().len(), 5);
        assert_eq!(afc.info("panic-full-2026-11-25-214340.000.ips").unwrap(), Info { size: 100, modified: 1_796_000_100 });
        assert_eq!(afc.list("/").unwrap(), vec!["panic-full-2026-11-25-214340.000.ips".to_owned()]);
        assert_eq!(afc.read("Orchard/missing.json", 10).unwrap_err().code, Code::NotFound);
        assert!(is_panic("panic-full-2026-11-25-214340.000.ips"));
        assert!(!is_panic("JetsamEvent-2026-11-25-214340.ips"));
    }
}
