//! Members of a ZIP archive such as an IPSW, read without fetching the
//! whole archive.
use orchard_cache::source::{FileSource, Slice, Source};
use orchard_cache::store::sha256;
use orchard_cache::{Code, Context, Error, Result};
use orchard_formats::zip::{self, Entry, Method};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Directories larger than this are refused. Real IPSWs stay far below it.
const MAX_DIRECTORY: u64 = 64 << 20;
/// Bytes per read while streaming a member: few round trips, bounded memory.
const CHUNK: u64 = 8 << 20;
/// Bytes per read for a member's first bytes: a deflate stream's first
/// block starts well within this.
const HEAD_CHUNK: u64 = 64 << 10;

pub struct Archive<S> {
    source: S,
    entries: BTreeMap<String, Entry>,
    directory: u64,
    /// Inflated copies already checked in this process.
    checked: HashSet<PathBuf>,
}

impl<S: Source> Archive<S> {
    pub fn open(mut source: S) -> Result<Archive<S>> {
        let tail_len = source.size().min(zip::MAX_TAIL as u64);
        let tail_offset = source.size() - tail_len;
        let tail = source.read_at(tail_offset, tail_len as usize)?;
        let directory = match zip::end(&tail, tail_offset)? {
            zip::End::Directory(d) => d,
            zip::End::Zip64 { locator } => {
                let record = zip::zip64_locator(&source.read_at(locator, zip::ZIP64_LOCATOR)?)?;
                zip::zip64_end(&source.read_at(record, zip::ZIP64_END)?, record)?
            }
        };
        if directory.size > MAX_DIRECTORY
            || directory
                .offset
                .checked_add(directory.size)
                .is_none_or(|end| end > directory.end)
        {
            return Err(Error::new(
                Code::Format,
                "ZIP directory is too large or misplaced",
            ));
        }
        let bytes = source.read_at(directory.offset, directory.size as usize)?;
        let mut entries = BTreeMap::new();
        for entry in zip::entries(&bytes, directory.count)? {
            if let Some(dup) = entries.insert(entry.name.clone(), entry) {
                return Err(Error::new(
                    Code::Format,
                    format!("ZIP member {} appears twice", dup.name),
                ));
            }
        }
        Ok(Archive {
            source,
            entries,
            directory: directory.offset,
            checked: HashSet::new(),
        })
    }

    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.values()
    }

    pub fn entry(&self, name: &str) -> Result<&Entry> {
        self.entries
            .get(name)
            .ok_or_else(|| Error::new(Code::NotFound, "not in the archive").context(name))
    }

    /// Reads a whole member into memory, refusing members larger than `limit`.
    pub fn read(&mut self, name: &str, limit: u64) -> Result<Vec<u8>> {
        if self.entry(name)?.size > limit {
            return Err(
                Error::new(Code::TooLarge, format!("larger than {limit} bytes")).context(name),
            );
        }
        let mut out = Vec::new();
        self.copy(name, &mut out)?;
        Ok(out)
    }

    /// Streams a member into `out`, checking its size and CRC-32. Returns the
    /// number of bytes written.
    pub fn copy(&mut self, name: &str, out: &mut impl Write) -> Result<u64> {
        let (entry, start) = self.locate(name)?;
        self.copy_from(&entry, start, out).context(name)
    }

    /// The first `bytes` bytes of a member (fewer if it is shorter), without
    /// reading or inflating the rest: enough to tell what kind of file it is
    /// before committing to a large download.
    pub fn head(&mut self, name: &str, bytes: usize) -> Result<Vec<u8>> {
        let (entry, start) = self.locate(name)?;
        let mut chunks = Chunks {
            source: &mut self.source,
            next: start,
            end: start + entry.compressed_size,
            buffer: io::Cursor::new(Vec::new()),
            chunk: HEAD_CHUNK,
        };
        let mut out = Vec::with_capacity(bytes);
        let read = match entry.method {
            Method::Stored => (&mut chunks).take(bytes as u64).read_to_end(&mut out),
            Method::Deflate => flate2::read::DeflateDecoder::new(&mut chunks)
                .take(bytes as u64)
                .read_to_end(&mut out),
            Method::Other(_) => unreachable!("rejected by locate"),
        };
        read.map_err(|e| Error::new(Code::Format, e.to_string()).context(name))?;
        Ok(out)
    }

    /// Random access to any member, for disk images. A stored member is read
    /// in place. A compressed one is inflated once into `dir`, its size and
    /// CRC-32 checked, and read from there; later calls, in this process or
    /// another, reuse that copy (checked again once per process). Only the
    /// member asked for is inflated, and a failed inflation leaves nothing
    /// behind.
    pub fn random_access(&mut self, name: &str, dir: &Path) -> Result<Box<dyn Source + '_>> {
        let (entry, start) = self.locate(name)?;
        if entry.method == Method::Stored {
            let slice = Slice::new(&mut self.source, start, entry.size).context(name)?;
            return Ok(Box::new(slice));
        }
        let path = dir.join(inflated_name(&entry));
        if !self.checked.contains(&path) {
            if !intact(&path, &entry)? {
                self.inflate(&entry, start, &path).context(name)?;
            }
            self.checked.insert(path.clone());
        }
        Ok(Box::new(FileSource::open(&path)?))
    }

    /// Inflates a member into `path`, through a temporary file beside it that
    /// is renamed only once the whole member checked out.
    fn inflate(&mut self, entry: &Entry, start: u64, path: &Path) -> Result<()> {
        let dir = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(dir).context(dir.display())?;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let temp = Temp(dir.join(format!(".{name}.{}", std::process::id())));
        let mut file = io::BufWriter::with_capacity(
            1 << 20,
            fs::File::create(&temp.0).context(temp.0.display())?,
        );
        self.copy_from(entry, start, &mut file)?;
        file.into_inner()
            .map_err(|e| Error::from(e.into_error()))?
            .sync_all()?;
        fs::rename(&temp.0, path).context(path.display())?;
        Ok(())
    }

    fn copy_from(&mut self, entry: &Entry, start: u64, out: &mut impl Write) -> Result<u64> {
        let mut chunks = Chunks {
            source: &mut self.source,
            next: start,
            end: start + entry.compressed_size,
            buffer: io::Cursor::new(Vec::new()),
            chunk: CHUNK,
        };
        let (written, crc) = match entry.method {
            Method::Stored => copy_checked(&mut chunks, out, entry.size)?,
            Method::Deflate => {
                let mut inflate = flate2::read::DeflateDecoder::new(&mut chunks);
                let result = copy_checked(&mut inflate, out, entry.size)?;
                if inflate.total_in() != entry.compressed_size {
                    return Err(Error::new(Code::Format, "data after the compressed stream"));
                }
                result
            }
            Method::Other(_) => unreachable!("rejected by locate"),
        };
        if written != entry.size || crc != entry.crc32 {
            return Err(Error::new(Code::Format, "wrong size or CRC-32"));
        }
        Ok(written)
    }

    /// The entry and where its data starts, after checking its local header.
    fn locate(&mut self, name: &str) -> Result<(Entry, u64)> {
        let entry = self.entry(name)?.clone();
        self.data_start(&entry)
            .map(|start| (entry, start))
            .context(name)
    }

    fn data_start(&mut self, entry: &Entry) -> Result<u64> {
        if entry.encrypted || matches!(entry.method, Method::Other(_)) {
            return Err(Error::new(
                Code::Format,
                "encrypted or uses an unsupported compression",
            ));
        }
        if entry.method == Method::Stored && entry.size != entry.compressed_size {
            return Err(Error::new(Code::Format, "stored, but its two sizes differ"));
        }
        let header = self.source.read_at(entry.header, zip::LOCAL_HEADER)?;
        let local = zip::local_header(&header, entry)?;
        let name_at = entry.header + zip::LOCAL_HEADER as u64;
        if self.source.read_at(name_at, local.name_len)? != entry.name.as_bytes() {
            return Err(Error::new(Code::Format, "local header names another file"));
        }
        let start = name_at + (local.name_len + local.extra_len) as u64;
        if start
            .checked_add(entry.compressed_size)
            .is_none_or(|end| end > self.directory)
        {
            return Err(Error::new(Code::Format, "overlaps the ZIP directory"));
        }
        Ok(start)
    }
}

/// The cache file name of a compressed member's inflated copy: it changes
/// whenever the member's contents could.
fn inflated_name(entry: &Entry) -> String {
    let identity = format!(
        "zip member {}: {} bytes, {} compressed, CRC-32 {:08x}",
        entry.name, entry.size, entry.compressed_size, entry.crc32
    );
    format!("inflated-{}", sha256(identity.as_bytes()))
}

/// Whether `path` holds the member's inflated bytes. A damaged copy is
/// removed, to be inflated again.
fn intact(path: &Path, entry: &Entry) -> Result<bool> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(Error::from(e).context(path.display())),
    };
    let size = file.metadata().context(path.display())?.len();
    let good = size == entry.size
        && match copy_checked(&mut file, &mut io::sink(), entry.size) {
            Ok((_, crc)) => crc == entry.crc32,
            Err(e) if e.code == Code::Format => false,
            Err(e) => return Err(e.context(path.display())),
        };
    if !good {
        fs::remove_file(path).context(path.display())?;
    }
    Ok(good)
}

/// A temporary file, removed when dropped (on success it was renamed away).
struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn copy_checked(from: &mut impl Read, out: &mut impl Write, size: u64) -> Result<(u64, u32)> {
    let mut buffer = vec![0; 64 << 10];
    let mut crc = crc32fast::Hasher::new();
    let mut written = 0u64;
    loop {
        let n = from.read(&mut buffer).map_err(read_error)?;
        if n == 0 {
            return Ok((written, crc.finalize()));
        }
        written += n as u64;
        if written > size {
            return Err(Error::new(
                Code::Format,
                "longer than its directory entry says",
            ));
        }
        out.write_all(&buffer[..n])?;
        crc.update(&buffer[..n]);
    }
}

/// Unwraps source errors that passed through `io::Read`. Anything else came
/// from the decompressor, so the data is bad.
fn read_error(e: io::Error) -> Error {
    if e.get_ref().is_some_and(|inner| inner.is::<Error>()) {
        return *e.into_inner().unwrap().downcast::<Error>().unwrap();
    }
    Error::new(Code::Format, e.to_string())
}

/// A member's bytes as an `io::Read`, fetched in large chunks.
struct Chunks<'a, S> {
    source: &'a mut S,
    next: u64,
    end: u64,
    buffer: io::Cursor<Vec<u8>>,
    /// Bytes per read.
    chunk: u64,
}

impl<S: Source> Read for Chunks<'_, S> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.buffer.position() == self.buffer.get_ref().len() as u64 {
            let len = (self.end - self.next).min(self.chunk) as usize;
            if len == 0 {
                return Ok(0);
            }
            self.buffer = io::Cursor::new(
                self.source
                    .read_at(self.next, len)
                    .map_err(io::Error::other)?,
            );
            self.next += len as u64;
        }
        self.buffer.read(out)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// A minimal ZIP writer: (name, data, deflate) per member.
    pub(crate) fn zip(members: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let (mut out, mut directory) = (Vec::new(), Vec::new());
        for (name, data, deflate) in members {
            let stored = if *deflate {
                let mut e =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            } else {
                data.to_vec()
            };
            let method: u16 = if *deflate { 8 } else { 0 };
            let crc = crc32fast::hash(data);
            let fixed = |sig: &[u8], central: bool| {
                let mut h = sig.to_vec();
                if central {
                    h.extend(20u16.to_le_bytes());
                }
                h.extend(20u16.to_le_bytes());
                h.extend(0u16.to_le_bytes());
                h.extend(method.to_le_bytes());
                h.extend([0; 4]);
                h.extend(crc.to_le_bytes());
                h.extend((stored.len() as u32).to_le_bytes());
                h.extend((data.len() as u32).to_le_bytes());
                h.extend((name.len() as u16).to_le_bytes());
                h.extend(0u16.to_le_bytes());
                h
            };
            let offset = out.len() as u32;
            out.extend(fixed(b"PK\x03\x04", false));
            out.extend(name.as_bytes());
            out.extend(&stored);
            directory.extend(fixed(b"PK\x01\x02", true));
            // Comment length, disk, internal and external attributes.
            directory.extend([0; 10]);
            directory.extend(offset.to_le_bytes());
            directory.extend(name.as_bytes());
        }
        let at = out.len() as u32;
        out.extend(&directory);
        out.extend(b"PK\x05\x06\0\0\0\0");
        out.extend((members.len() as u16).to_le_bytes());
        out.extend((members.len() as u16).to_le_bytes());
        out.extend((directory.len() as u32).to_le_bytes());
        out.extend(at.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }

    fn sample() -> Vec<u8> {
        zip(&[
            ("BuildManifest.plist", b"<plist/>", true),
            ("Firmware/all_flash/DeviceTree.im4p", &[7; 5000], false),
        ])
    }

    #[test]
    fn reads_stored_and_deflated_members() {
        let mut archive = Archive::open(sample()).unwrap();
        assert_eq!(archive.entries().count(), 2);
        assert_eq!(
            archive.read("BuildManifest.plist", 100).unwrap(),
            b"<plist/>"
        );
        assert_eq!(
            archive
                .read("Firmware/all_flash/DeviceTree.im4p", 5000)
                .unwrap(),
            [7; 5000]
        );
    }

    #[test]
    fn random_access_into_a_stored_member() {
        let dir = tempfile::tempdir().unwrap();
        let mut archive = Archive::open(sample()).unwrap();
        let mut slice = archive
            .random_access("Firmware/all_flash/DeviceTree.im4p", dir.path())
            .unwrap();
        assert_eq!(slice.size(), 5000);
        assert_eq!(slice.read_at(4998, 2).unwrap(), [7, 7]);
        drop(slice);
        // Read in place: nothing was written.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// A disk image-like member: different bytes at every offset.
    fn image() -> Vec<u8> {
        (0..300_000u32)
            .flat_map(|i| (i.wrapping_mul(2_654_435_761) >> 7).to_le_bytes())
            .collect()
    }

    #[test]
    fn head_reads_the_start_of_stored_and_deflated_members() {
        let data = image();
        let bytes = zip(&[
            ("a.dmg", &data, false),
            ("b.dmg", &data, true),
            ("short", b"abc", true),
        ]);
        let mut archive = Archive::open(bytes).unwrap();
        assert_eq!(archive.head("a.dmg", 8).unwrap(), data[..8]);
        assert_eq!(archive.head("b.dmg", 8).unwrap(), data[..8]);
        assert_eq!(archive.head("short", 8).unwrap(), b"abc");
        assert!(archive.head("missing", 8).is_err());
    }

    #[test]
    fn random_access_into_a_deflated_member() {
        let data = image();
        let bytes = zip(&[
            ("BuildManifest.plist", b"<plist/>", true),
            ("rootfs.dmg", &data, true),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut archive = Archive::open(bytes.clone()).unwrap();
        let mut member = archive.random_access("rootfs.dmg", dir.path()).unwrap();
        assert_eq!(member.size(), data.len() as u64);
        for (offset, len) in [(0, 16), (1_000_003, 4096), (data.len() - 7, 7), (65_535, 2)] {
            assert_eq!(
                member.read_at(offset as u64, len).unwrap(),
                data[offset..offset + len]
            );
        }
        assert!(member.read_at(data.len() as u64 - 1, 2).is_err());
        drop(member);
        // One inflated copy, no temporary file left beside it.
        let files: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(files.len(), 1);
        assert!(files[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("inflated-"));

        // Another process reuses the copy; a damaged copy is inflated again.
        let mut again = Archive::open(bytes.clone()).unwrap();
        assert_eq!(
            again
                .random_access("rootfs.dmg", dir.path())
                .unwrap()
                .read_at(8, 8)
                .unwrap(),
            data[8..16]
        );
        let mut damaged = fs::read(&files[0]).unwrap();
        damaged[100] ^= 1;
        fs::write(&files[0], damaged).unwrap();
        let mut fresh = Archive::open(bytes).unwrap();
        assert_eq!(
            fresh
                .random_access("rootfs.dmg", dir.path())
                .unwrap()
                .read_at(96, 8)
                .unwrap(),
            data[96..104]
        );
        assert_eq!(fs::read(&files[0]).unwrap(), data);
    }

    #[test]
    fn a_corrupt_deflated_member_leaves_no_file() {
        let data = image();
        let mut bytes = zip(&[("rootfs.dmg", &data, true)]);
        bytes[1000] ^= 0x55;
        let dir = tempfile::tempdir().unwrap();
        let mut archive = Archive::open(bytes).unwrap();
        let e = archive
            .random_access("rootfs.dmg", dir.path())
            .err()
            .unwrap();
        assert_eq!(e.code, Code::Format);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn limits_and_missing_members() {
        let mut archive = Archive::open(sample()).unwrap();
        let e = archive.read("BuildManifest.plist", 3).unwrap_err();
        assert_eq!(
            (e.code, e.message.as_str()),
            (Code::TooLarge, "BuildManifest.plist: larger than 3 bytes")
        );
        let e = archive.read("nope", 100).unwrap_err();
        assert_eq!(
            (e.code, e.message.as_str()),
            (Code::NotFound, "nope: not in the archive")
        );
    }

    #[test]
    fn detects_corrupted_data() {
        let mut bytes = sample();
        let at = bytes.windows(3).position(|w| w == [7, 7, 7]).unwrap();
        bytes[at] = 8;
        let mut archive = Archive::open(bytes).unwrap();
        let e = archive
            .read("Firmware/all_flash/DeviceTree.im4p", 5000)
            .unwrap_err();
        assert_eq!(e.code, Code::Format);
    }

    #[test]
    fn duplicate_names_are_refused() {
        assert!(Archive::open(zip(&[("a", b"1", false), ("a", b"2", false)])).is_err());
    }
}
