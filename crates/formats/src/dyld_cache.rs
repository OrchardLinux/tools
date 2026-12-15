//! Apple's dyld shared cache: the files of one, its images and the bytes at
//! a virtual address.
//!
//! From iOS 15 the cache is split into a main file and subcaches
//! (`dyld_shared_cache_arm64.1`, …). Each file carries the image list and
//! its own mappings, so any set of them that holds the addresses a caller
//! reads is enough; the main file is not needed.
//!
//! The files are read through a [`Reader`], only where a caller looks: the
//! header, the mapping and image tables, and the bytes asked for. A cache
//! of over a GB inside a remote disk image costs a few MB that way.
use crate::{macho, Error, Result};

const MAGIC: &[u8] = b"dyld_v1 ";
/// Headers this long or longer keep the image list at 0x1c0; older ones at
/// 0x18.
const IMAGES_MOVED: u32 = 0x1c8;
/// Headers this long or longer have the image text list at 0x88, whose
/// paths are in one table near the header. The image list's paths may point
/// into each image's own load commands, all over the file.
const IMAGES_TEXT: u32 = 0x98;
const MAPPING: usize = 32;
const IMAGE: usize = 32;
const MAX_MAPPINGS: u32 = 64;
const MAX_IMAGES: u32 = 1 << 16;
/// Mach-O load commands larger than this are refused.
const MAX_COMMANDS: u64 = 1 << 20;

/// Random access to one cache file.
pub trait Reader {
    /// What a failed read returns; format errors become one too.
    type Error: From<Error>;

    fn size(&self) -> u64;

    /// Exactly `len` bytes at `offset`, which the caller has checked lie
    /// inside the file.
    fn read(&mut self, offset: u64, len: usize) -> std::result::Result<Vec<u8>, Self::Error>;
}

/// A file already in memory.
impl Reader for &[u8] {
    type Error = Error;

    fn size(&self) -> u64 {
        self.len() as u64
    }

    fn read(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        Ok(self[offset as usize..offset as usize + len].to_vec())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mapping {
    address: u64,
    size: u64,
    offset: u64,
}

#[derive(Debug)]
struct File<R> {
    reader: R,
    mappings: Vec<Mapping>,
    /// Offset and count of the image list.
    images: (u32, u32),
    /// Offset and count of the image text list; none in older caches.
    text: (u64, u64),
}

impl<R: Reader> File<R> {
    /// `len` bytes at `offset`, failing as a truncated cache when they run
    /// past the file's end.
    fn at(&mut self, offset: u64, len: usize) -> std::result::Result<Vec<u8>, R::Error> {
        if offset
            .checked_add(len as u64)
            .is_none_or(|end| end > self.reader.size())
        {
            return Err(Error("truncated dyld cache").into());
        }
        self.reader.read(offset, len)
    }
}

#[derive(Clone, Copy)]
enum List {
    Text,
    Images,
}

/// Several files of one cache, read where they are looked at.
#[derive(Debug)]
pub struct Cache<R> {
    files: Vec<File<R>>,
}

impl<R: Reader> Cache<R> {
    /// Reads the headers and mappings of `files`, files of the same cache.
    pub fn new(files: Vec<R>) -> std::result::Result<Cache<R>, R::Error> {
        let files = files
            .into_iter()
            .map(|reader| {
                let mut file = File {
                    reader,
                    mappings: Vec::new(),
                    images: (0, 0),
                    text: (0, 0),
                };
                // Too short for a header is not a cache; a read that fails
                // is the reader's error (a dropped connection is not a
                // format problem, and is retried as one).
                if file.reader.size() < 0x20 {
                    return Err(Error("not a dyld shared cache").into());
                }
                let head = file.at(0, 0x20)?;
                if !head.starts_with(MAGIC) {
                    return Err(Error("not a dyld shared cache").into());
                }
                let (offset, count) = (word(&head, 0x10)?, word(&head, 0x14)?);
                if count > MAX_MAPPINGS {
                    return Err(Error("dyld cache has too many mappings").into());
                }
                let table = file.at(u64::from(offset), MAPPING * count as usize)?;
                file.mappings = table
                    .chunks_exact(MAPPING)
                    .map(|m| {
                        let mapping = Mapping {
                            address: quad(m, 0)?,
                            size: quad(m, 8)?,
                            offset: quad(m, 16)?,
                        };
                        let end = mapping.offset.checked_add(mapping.size);
                        if end.is_none_or(|end| end > file.reader.size())
                            || mapping.address.checked_add(mapping.size).is_none()
                        {
                            return Err(Error("dyld cache mapping extends past its file"));
                        }
                        Ok(mapping)
                    })
                    .collect::<Result<_>>()?;
                file.images = match offset >= IMAGES_MOVED {
                    true => {
                        let at = file.at(0x1c0, 8)?;
                        (word(&at, 0)?, word(&at, 4)?)
                    }
                    false => (word(&head, 0x18)?, word(&head, 0x1c)?),
                };
                if offset >= IMAGES_TEXT {
                    let at = file.at(0x88, 16)?;
                    file.text = (quad(&at, 0)?, quad(&at, 8)?);
                }
                if file.images.1 > MAX_IMAGES || file.text.1 > u64::from(MAX_IMAGES) {
                    return Err(Error("dyld cache has too many images").into());
                }
                Ok(file)
            })
            .collect::<std::result::Result<_, R::Error>>()?;
        Ok(Cache { files })
    }

    /// The address of the Mach-O header of the image at `path`, from the
    /// image text list or else the image list of whichever file has it.
    pub fn image(&mut self, path: &str) -> std::result::Result<u64, R::Error> {
        let wanted = [path.as_bytes(), b"\0"].concat();
        // An image text entry is a UUID, the load address, the text size
        // and the path's offset; an image entry the address, modification
        // time, inode and the path's offset.
        for list in [List::Text, List::Images] {
            for file in &mut self.files {
                let (offset, count) = match list {
                    List::Text => file.text,
                    List::Images => (u64::from(file.images.0), u64::from(file.images.1)),
                };
                let (address, name) = match list {
                    List::Text => (16, 28),
                    List::Images => (0, 24),
                };
                let table = file.at(offset, IMAGE * count as usize)?;
                for image in table.chunks_exact(IMAGE) {
                    let at = u64::from(word(image, name)?);
                    // A name shorter than the path may end the file early;
                    // it is not the path either way.
                    let size = file.reader.size();
                    let len = (wanted.len() as u64).min(size.saturating_sub(at)) as usize;
                    if len == 0 {
                        return Err(Error("truncated dyld cache").into());
                    }
                    if file.at(at, len)? == wanted {
                        return Ok(quad(image, address)?);
                    }
                }
            }
        }
        Err(Error("the dyld cache has no such image").into())
    }

    /// `size` bytes at `address`, from the one mapping that holds them all.
    pub fn bytes(&mut self, address: u64, size: u64) -> std::result::Result<Vec<u8>, R::Error> {
        let (file, offset) = self.locate(address, size)?;
        let len = usize::try_from(size).map_err(|_| Error("dyld cache range is too large"))?;
        self.files[file].at(offset, len)
    }

    /// Whether the C string at `address` is `text`.
    pub fn c_string_is(&mut self, address: u64, text: &str) -> bool {
        let size = text.len() as u64 + 1;
        self.bytes(address, size)
            .is_ok_and(|b| b[..b.len() - 1] == *text.as_bytes() && b[b.len() - 1] == 0)
    }

    /// The Mach-O header at `address`: its segments and sections, with the
    /// cache's addresses.
    pub fn macho(&mut self, address: u64) -> std::result::Result<macho::Header, R::Error> {
        let head = self.bytes(address, 32)?;
        let commands = u64::from(word(&head, 20)?);
        if commands > MAX_COMMANDS {
            return Err(Error("Mach-O load commands extend past the file").into());
        }
        let header = self
            .bytes(address, 32 + commands)
            .map_err(|_| Error("Mach-O load commands extend past the file"))?;
        Ok(macho::parse(&header, 0)?)
    }

    /// The file and offset of `address`, where one mapping holds `size`
    /// bytes from there.
    fn locate(&self, address: u64, size: u64) -> Result<(usize, u64)> {
        self.files
            .iter()
            .enumerate()
            .find_map(|(i, file)| {
                file.mappings.iter().find_map(|m| {
                    let start = address.checked_sub(m.address)?;
                    (start.checked_add(size)? <= m.size).then(|| (i, m.offset + start))
                })
            })
            .ok_or(Error("address is in none of the given dyld cache files"))
    }
}

fn word(data: &[u8], at: usize) -> Result<u32> {
    data.get(at..at.wrapping_add(4))
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .ok_or(Error("truncated dyld cache"))
}

fn quad(data: &[u8], at: usize) -> Result<u64> {
    data.get(at..at.wrapping_add(8))
        .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
        .ok_or(Error("truncated dyld cache"))
}

/// Builds small caches for tests: files with mappings, images and bytes at
/// addresses.
#[cfg(test)]
pub(crate) mod build {
    /// One file: (address, file offset, bytes) per mapping, and images by
    /// (path, header address).
    pub fn file(mappings: &[(u64, usize, &[u8])], images: &[(&str, u64)]) -> Vec<u8> {
        layout(0x1c8, mappings, images)
    }

    /// The same with an iOS 12 header, which keeps the image list at 0x18
    /// and has an image text list. The image list's paths point elsewhere
    /// (to the header's start here), as they point into each image in a
    /// real cache: the text list has them.
    pub fn old_file(mappings: &[(u64, usize, &[u8])], images: &[(&str, u64)]) -> Vec<u8> {
        layout(0x138, mappings, images)
    }

    fn layout(
        mapping_offset: usize,
        mappings: &[(u64, usize, &[u8])],
        images: &[(&str, u64)],
    ) -> Vec<u8> {
        let old = mapping_offset < 0x1c8;
        let images_offset = mapping_offset + 32 * mappings.len();
        let text_offset = images_offset + 32 * images.len();
        let paths_offset = text_offset + if old { 32 * images.len() } else { 0 };
        let mut out = b"dyld_v1   arm64\0".to_vec();
        out.resize(0x200.max(paths_offset), 0);
        let put = |out: &mut Vec<u8>, at: usize, bytes: &[u8]| {
            if out.len() < at + bytes.len() {
                out.resize(at + bytes.len(), 0);
            }
            out[at..at + bytes.len()].copy_from_slice(bytes);
        };
        put(&mut out, 0x10, &(mapping_offset as u32).to_le_bytes());
        put(&mut out, 0x14, &(mappings.len() as u32).to_le_bytes());
        let list = if old { 0x18 } else { 0x1c0 };
        put(&mut out, list, &(images_offset as u32).to_le_bytes());
        put(&mut out, list + 4, &(images.len() as u32).to_le_bytes());
        if old {
            put(&mut out, 0x88, &(text_offset as u64).to_le_bytes());
            put(&mut out, 0x90, &(images.len() as u64).to_le_bytes());
        }
        let mut path_at = paths_offset;
        for (i, (path, address)) in images.iter().enumerate() {
            let at = images_offset + 32 * i;
            put(&mut out, at, &address.to_le_bytes());
            if old {
                let text = text_offset + 32 * i;
                put(&mut out, text + 16, &address.to_le_bytes());
                put(&mut out, text + 28, &(path_at as u32).to_le_bytes());
            } else {
                put(&mut out, at + 24, &(path_at as u32).to_le_bytes());
            }
            put(&mut out, path_at, path.as_bytes());
            put(&mut out, path_at + path.len(), &[0]);
            path_at += path.len() + 1;
        }
        for (i, (address, offset, bytes)) in mappings.iter().enumerate() {
            assert!(*offset >= path_at, "mapping overlaps the header");
            let at = mapping_offset + 32 * i;
            put(&mut out, at, &address.to_le_bytes());
            put(&mut out, at + 8, &(bytes.len() as u64).to_le_bytes());
            put(&mut out, at + 16, &(*offset as u64).to_le_bytes());
            put(&mut out, *offset, bytes);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_images_and_bytes_across_files() {
        let one = build::file(&[(0x1000, 0x400, b"hello\0world")], &[("/a", 0x1000)]);
        let two = build::file(&[(0x9000, 0x300, b"data")], &[("/b", 0x9000)]);
        let mut cache = Cache::new(vec![&one[..], &two[..]]).unwrap();
        assert_eq!(cache.image("/a").unwrap(), 0x1000);
        assert_eq!(cache.image("/b").unwrap(), 0x9000);
        assert_eq!(
            cache.image("/c").unwrap_err().0,
            "the dyld cache has no such image"
        );
        assert_eq!(cache.bytes(0x1006, 5).unwrap(), b"world");
        assert_eq!(cache.bytes(0x9000, 4).unwrap(), b"data");
        assert!(cache.c_string_is(0x1000, "hello"));
        assert!(!cache.c_string_is(0x1000, "hell"));
        assert!(
            !cache.c_string_is(0x1006, "world"),
            "no terminator in the mapping"
        );
        // A range must lie in one mapping.
        assert!(cache.bytes(0x9002, 4).is_err());
        assert!(cache.bytes(0x5000, 1).is_err());
        assert!(cache.bytes(u64::MAX, 2).is_err());
    }

    #[test]
    fn reads_the_ios_12_header() {
        let one = build::old_file(
            &[(0x1000, 0x400, b"code")],
            &[("/a", 0x1000), ("/ab", 0x1004)],
        );
        let mut cache = Cache::new(vec![&one[..]]).unwrap();
        assert_eq!(cache.image("/ab").unwrap(), 0x1004);
        assert_eq!(cache.image("/a").unwrap(), 0x1000);
        assert!(cache.image("/abc").is_err());
        assert_eq!(cache.bytes(0x1000, 4).unwrap(), b"code");
    }

    /// Counts what is read, as a remote file would be.
    struct Counted<'a>(&'a [u8], &'a std::cell::Cell<u64>);

    impl Reader for Counted<'_> {
        type Error = Error;
        fn size(&self) -> u64 {
            self.0.len() as u64
        }
        fn read(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
            self.1.set(self.1.get() + len as u64);
            Ok(self.0[offset as usize..][..len].to_vec())
        }
    }

    #[test]
    fn reads_only_what_is_looked_at() {
        let big = vec![7u8; 1 << 20];
        let one = build::file(&[(0x1000, 0x400, &big)], &[("/a", 0x1000)]);
        let read = std::cell::Cell::new(0);
        let mut cache = Cache::new(vec![Counted(&one, &read)]).unwrap();
        assert_eq!(cache.image("/a").unwrap(), 0x1000);
        assert_eq!(cache.bytes(0x1000 + 5000, 3).unwrap(), [7; 3]);
        assert!(read.get() < 200, "read {} bytes", read.get());
    }

    /// A remote file whose connection drops.
    #[derive(Debug)]
    struct Dropped;

    impl Reader for Dropped {
        type Error = Error;
        fn size(&self) -> u64 {
            1 << 20
        }
        fn read(&mut self, _: u64, _: usize) -> Result<Vec<u8>> {
            Err(Error("connection reset"))
        }
    }

    #[test]
    fn a_failed_read_is_not_a_format_error() {
        assert_eq!(Cache::new(vec![Dropped]).unwrap_err().0, "connection reset");
    }

    #[test]
    fn refuses_what_is_not_a_cache() {
        assert!(Cache::new(vec![&b"not a cache at all"[..]]).is_err());
        let mut bad = build::file(&[(0x1000, 0x400, b"x")], &[]);
        // The mapping's size now runs past the file.
        bad[0x1c8 + 8] = 0xff;
        assert!(Cache::new(vec![&bad[..]]).is_err());
        let short = &build::file(&[], &[])[..0x12];
        assert!(Cache::new(vec![short]).is_err());
    }
}
