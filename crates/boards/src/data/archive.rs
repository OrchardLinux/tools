//! Members of a ZIP archive such as an IPSW, read without fetching the
//! whole archive.
use super::stored_deflate::{Index, Plan, StoredDeflate};
use orchard_cache::source::{FileSource, Slice, Source};
use orchard_cache::store::{sha256, Store};
use orchard_cache::{Code, Context, Error, Result};
use orchard_formats::zip::{self, Entry, Method};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Directories larger than this are refused. Real IPSWs stay far below it.
const MAX_DIRECTORY: u64 = 64 << 20;
/// Bytes per read while streaming a member: enough ranges for the remote
/// source's connections to fill the link, bounded memory.
const CHUNK: u64 = 32 << 20;

pub struct Archive<S> {
    source: S,
    entries: BTreeMap<String, Entry>,
    directory: u64,
    /// Deflated members read at random so far: see [`Archive::random`].
    indexes: BTreeMap<String, Arc<Index>>,
    /// Inflated fallback copies checked in this process.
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
            indexes: BTreeMap::new(),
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

    /// A member's entry and where its (compressed) data starts in the
    /// archive, for a reader that takes the member's bytes itself.
    pub fn member(&mut self, name: &str) -> Result<(Entry, u64)> {
        self.locate(name)
    }

    /// The archive's bytes.
    pub fn source(&mut self) -> &mut S {
        &mut self.source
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
    pub fn copy(&mut self, name: &str, out: &mut dyn Write) -> Result<u64> {
        let (entry, start) = self.locate(name)?;
        self.copy_from(&entry, start, out).context(name)
    }

    /// Random access to a stored (uncompressed) member, for disk images.
    /// Partial reads are not covered by the member's CRC-32.
    pub fn stored(&mut self, name: &str) -> Result<Slice<&mut S>> {
        let (entry, start) = self.locate(name)?;
        if entry.method != Method::Stored {
            return Err(
                Error::new(Code::Format, "compressed, so it can't be read at random").context(name),
            );
        }
        Slice::new(&mut self.source, start, entry.size).context(name)
    }

    /// Random access to a disk image member: a stored member's bytes as
    /// they are, a deflated member's where the encoder stored them (see
    /// [`StoredDeflate`]). Nothing is inflated or fetched whole. Partial
    /// reads are not covered by the member's CRC-32. Where a deflated
    /// member's bytes are is found once per archive.
    pub fn random(&mut self, name: &str) -> Result<Box<dyn Source + '_>> {
        self.random_with(name, Plan::default())
    }

    pub fn random_with(&mut self, name: &str, plan: Plan) -> Result<Box<dyn Source + '_>> {
        let (entry, start) = self.locate(name)?;
        match entry.method {
            Method::Stored => {
                let bytes = Slice::new(&mut self.source, start, entry.size).context(name)?;
                Ok(Box::new(bytes))
            }
            Method::Deflate => {
                let index = self.index_for(name, &entry, start, plan)?;
                let bytes =
                    Slice::new(&mut self.source, start, entry.compressed_size).context(name)?;
                Ok(Box::new(StoredDeflate::reopen(bytes, entry.size, index)))
            }
            Method::Other(_) => unreachable!("rejected by locate"),
        }
    }

    /// Random access to a disk image member, with a cache (`cache`, a
    /// [`Store`] root; `None` for the default cache) for a deflated member
    /// whose stored blocks cannot be followed in place: it is inflated once
    /// into the cache, checked by size and CRC-32, and read from there.
    /// Members that can be read in place never touch the cache.
    pub fn random_cached(
        &mut self,
        name: &str,
        cache: Option<&Path>,
    ) -> Result<Box<dyn Source + '_>> {
        let (entry, start) = self.locate(name)?;
        match entry.method {
            Method::Stored => {
                let bytes = Slice::new(&mut self.source, start, entry.size).context(name)?;
                Ok(Box::new(bytes))
            }
            Method::Deflate => {
                let index = match self.index_for(name, &entry, start, Plan::default()) {
                    Ok(index) => Some(index),
                    Err(e) if e.code == Code::Format => None,
                    Err(e) => return Err(e),
                };
                match index {
                    Some(index) => {
                        let bytes = Slice::new(&mut self.source, start, entry.compressed_size)
                            .context(name)?;
                        Ok(Box::new(StoredDeflate::reopen(bytes, entry.size, index)))
                    }
                    None => {
                        let dir = Store::open(cache)?.dir().join("files");
                        let path = dir.join(inflated_name(&entry));
                        if self.checked.contains(&path) || intact(&path, &entry) {
                            self.checked.insert(path.clone());
                            return Ok(Box::new(FileSource::open(&path)?));
                        }
                        inflated(
                            &mut self.source,
                            &mut self.checked,
                            name,
                            &entry,
                            start,
                            &dir,
                        )
                    }
                }
            }
            Method::Other(_) => unreachable!("rejected by locate"),
        }
    }

    /// The stored-block index of a deflated member, found once per archive.
    fn index_for(
        &mut self,
        name: &str,
        entry: &Entry,
        start: u64,
        plan: Plan,
    ) -> Result<Arc<Index>> {
        if let Some(index) = self.indexes.get(name) {
            return Ok(index.clone());
        }
        let bytes = Slice::new(&mut self.source, start, entry.compressed_size).context(name)?;
        let member = StoredDeflate::open_with(bytes, entry.size, plan).context(name)?;
        let index = member.index();
        drop(member);
        self.indexes.insert(name.to_owned(), index.clone());
        Ok(index)
    }

    fn copy_from(&mut self, entry: &Entry, start: u64, out: &mut dyn Write) -> Result<u64> {
        copy_from(&mut self.source, entry, start, out)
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

/// Random access to a member inflated once into `dir`: the caller has
/// already found that no intact copy is there, so a failed inflation leaves
/// nothing behind.
fn inflated<S: Source>(
    source: &mut S,
    checked: &mut HashSet<PathBuf>,
    name: &str,
    entry: &Entry,
    start: u64,
    dir: &Path,
) -> Result<Box<dyn Source>> {
    let path = dir.join(inflated_name(entry));
    if !checked.contains(&path) {
        inflate(source, entry, start, &path).context(name)?;
        checked.insert(path.clone());
    }
    Ok(Box::new(FileSource::open(&path)?))
}

/// Inflates a member into `path`, through a temporary file beside it that is
/// renamed only once the whole member checked out.
fn inflate<S: Source>(source: &mut S, entry: &Entry, start: u64, path: &Path) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).context(dir.display())?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temp = Temp(dir.join(format!(".{name}.{}", std::process::id())));
    let mut file = io::BufWriter::with_capacity(
        1 << 20,
        fs::File::create(&temp.0).context(temp.0.display())?,
    );
    copy_from(source, entry, start, &mut file)?;
    file.into_inner()
        .map_err(|e| Error::from(e.into_error()))?
        .sync_all()?;
    fs::rename(&temp.0, path).context(path.display())?;
    Ok(())
}

fn copy_from<S: Source>(
    source: &mut S,
    entry: &Entry,
    start: u64,
    out: &mut dyn Write,
) -> Result<u64> {
    let mut chunks = Chunks {
        source,
        next: start,
        end: start + entry.compressed_size,
        buffer: io::Cursor::new(Vec::new()),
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

/// The cache file name of a deflated member's inflated copy: it changes
/// whenever the member's contents could.
fn inflated_name(entry: &Entry) -> String {
    let identity = format!(
        "zip member {}: {} bytes, {} compressed, CRC-32 {:08x}",
        entry.name, entry.size, entry.compressed_size, entry.crc32
    );
    format!("inflated-{}", sha256(identity.as_bytes()))
}

/// Whether `path` holds the member's inflated bytes. A damaged copy is
/// removed, to be inflated again; a copy that can't be read is treated as
/// damaged, so inflation reports what is wrong with the cache.
fn intact(path: &Path, entry: &Entry) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let size = match file.metadata() {
        Ok(metadata) => metadata.len(),
        Err(_) => return false,
    };
    let good = size == entry.size
        && matches!(copy_checked(&mut file, &mut io::sink(), entry.size),
            Ok((written, crc)) if written == entry.size && crc == entry.crc32);
    if !good {
        let _ = fs::remove_file(path);
    }
    good
}

/// A temporary file, removed when dropped (on success it was renamed away).
struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn copy_checked(from: &mut impl Read, out: &mut (impl Write + ?Sized), size: u64) -> Result<(u64, u32)> {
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
}

impl<S: Source> Read for Chunks<'_, S> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.buffer.position() == self.buffer.get_ref().len() as u64 {
            let len = (self.end - self.next).min(CHUNK) as usize;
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
mod tests {
    use super::*;
    use std::io::Write;

    /// A minimal ZIP writer: (name, data, deflate) per member.
    fn zip(members: &[(&str, &[u8], bool)]) -> Vec<u8> {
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
        let mut archive = Archive::open(sample()).unwrap();
        let mut slice = archive
            .stored("Firmware/all_flash/DeviceTree.im4p")
            .unwrap();
        assert_eq!(slice.size(), 5000);
        assert_eq!(slice.read_at(4998, 2).unwrap(), [7, 7]);
        assert!(archive.stored("BuildManifest.plist").is_err());
    }

    #[test]
    fn random_access_into_a_deflated_member_of_stored_blocks() {
        use crate::data::stored_deflate::tests::{deflate, noise};
        let (start, rest) = (vec![b'e'; 3000], noise(40_000));
        let packed = deflate(&start, &rest, &[16383, 16383, 7234]);
        let plain = [start, rest].concat();
        let mut bytes = zip(&[
            ("a.dmg", &packed, false),
            ("b", b"compressible".repeat(50).as_slice(), true),
        ]);
        // Rewrite the first member as deflated: its sizes and CRC-32 are
        // the plain bytes', the method is DEFLATE.
        let crc = crc32fast::hash(&plain).to_le_bytes();
        let size = (plain.len() as u32).to_le_bytes();
        let central = bytes.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        for (header, method) in [(0, 8), (central, 10)] {
            bytes[header + method] = 8;
            bytes[header + method + 6..header + method + 10].copy_from_slice(&crc);
            bytes[header + method + 14..header + method + 18].copy_from_slice(&size);
        }
        let mut archive = Archive::open(bytes).unwrap();
        assert_eq!(archive.read("a.dmg", 1 << 20).unwrap(), plain);
        let mut image = archive.random("a.dmg").unwrap();
        assert_eq!(image.size(), plain.len() as u64);
        assert_eq!(image.read_at(2990, 30_000).unwrap(), plain[2990..32_990]);
        drop(image);
        // A member compressed throughout has no bytes to read in place.
        assert!(archive.random("b").is_err());
    }

    /// A disk image-like member: different bytes at every offset.
    fn image() -> Vec<u8> {
        (0..300_000u32)
            .flat_map(|i| (i.wrapping_mul(2_654_435_761) >> 7).to_le_bytes())
            .collect()
    }

    #[test]
    fn random_access_to_a_compressed_member_inflates_it_once_into_the_cache() {
        let data = image();
        let bytes = zip(&[("rootfs.dmg", &data, true)]);
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path().join("files");
        let mut archive = Archive::open(bytes.clone()).unwrap();
        let mut member = archive
            .random_cached("rootfs.dmg", Some(dir.path()))
            .unwrap();
        assert_eq!(member.size(), data.len() as u64);
        for (offset, len) in [(0, 16), (200_003, 4096), (data.len() - 7, 7), (65_535, 2)] {
            assert_eq!(
                member.read_at(offset as u64, len).unwrap(),
                data[offset..offset + len]
            );
        }
        assert!(member.read_at(data.len() as u64 - 1, 2).is_err());
        drop(member);
        // One inflated copy, no temporary file left beside it.
        let copies: Vec<_> = fs::read_dir(&files)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(copies.len(), 1);
        assert!(copies[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("inflated-"));

        // Another process reuses the copy; a damaged copy is inflated again.
        let mut again = Archive::open(bytes.clone()).unwrap();
        assert_eq!(
            again
                .random_cached("rootfs.dmg", Some(dir.path()))
                .unwrap()
                .read_at(8, 8)
                .unwrap(),
            data[8..16]
        );
        let mut damaged = fs::read(&copies[0]).unwrap();
        damaged[100] ^= 1;
        fs::write(&copies[0], damaged).unwrap();
        let mut fresh = Archive::open(bytes.clone()).unwrap();
        assert_eq!(
            fresh
                .random_cached("rootfs.dmg", Some(dir.path()))
                .unwrap()
                .read_at(96, 8)
                .unwrap(),
            data[96..104]
        );
        assert_eq!(fs::read(&copies[0]).unwrap(), data);

        // A corrupt deflated member leaves no copy behind.
        let mut bad = bytes;
        bad[1000] ^= 0x55;
        let empty = tempfile::tempdir().unwrap();
        let mut corrupt = Archive::open(bad).unwrap();
        let e = corrupt
            .random_cached("rootfs.dmg", Some(empty.path()))
            .err()
            .unwrap();
        assert_eq!(e.code, Code::Format);
        let files = empty.path().join("files");
        assert!(!files.exists() || fs::read_dir(&files).unwrap().count() == 0);
    }

    #[test]
    fn random_access_in_place_never_touches_the_cache() {
        use crate::data::stored_deflate::tests::{deflate, noise};
        let (start, rest) = (vec![b'e'; 3000], noise(40_000));
        let packed = deflate(&start, &rest, &[16383, 16383, 7234]);
        let plain = [start, rest].concat();
        let mut bytes = zip(&[("a.dmg", &packed, false), ("b", &plain, false)]);
        // Rewrite the first member as deflated of stored blocks: its sizes
        // and CRC-32 are the plain bytes', the method is DEFLATE.
        let crc = crc32fast::hash(&plain).to_le_bytes();
        let size = (plain.len() as u32).to_le_bytes();
        let central = bytes.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        for (header, method) in [(0, 8), (central, 10)] {
            bytes[header + method] = 8;
            bytes[header + method + 6..header + method + 10].copy_from_slice(&crc);
            bytes[header + method + 14..header + method + 18].copy_from_slice(&size);
        }
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("cache");
        let mut archive = Archive::open(bytes).unwrap();
        let mut image = archive.random_cached("a.dmg", Some(&cache)).unwrap();
        assert_eq!(image.read_at(2990, 30_000).unwrap(), plain[2990..32_990]);
        drop(image);
        let mut stored = archive.random_cached("b", Some(&cache)).unwrap();
        assert_eq!(stored.read_at(100, 10).unwrap(), plain[100..110]);
        assert!(!cache.exists());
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
