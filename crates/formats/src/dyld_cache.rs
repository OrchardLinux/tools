//! Apple's dyld shared cache: the files of one, its images and the bytes at
//! a virtual address.
//!
//! From iOS 15 the cache is split into a main file and subcaches
//! (`dyld_shared_cache_arm64.1`, …). Each file carries the image list and
//! its own mappings, so any set of them that holds the addresses a caller
//! reads is enough; the main file is not needed.
use crate::{macho, Error, Result};

const MAGIC: &[u8] = b"dyld_v1 ";
/// Headers this long or longer keep the image list at 0x1c0; older ones at
/// 0x18.
const IMAGES_MOVED: u32 = 0x1c8;
const MAPPING: usize = 32;
const IMAGE: usize = 32;
const MAX_MAPPINGS: u32 = 64;
const MAX_IMAGES: u32 = 1 << 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mapping {
    address: u64,
    size: u64,
    offset: u64,
}

#[derive(Debug)]
struct File<'a> {
    data: &'a [u8],
    mappings: Vec<Mapping>,
}

/// Several files of one cache, read in place.
#[derive(Debug)]
pub struct Cache<'a> {
    files: Vec<File<'a>>,
}

impl<'a> Cache<'a> {
    /// Reads the headers and mappings of `files`, files of the same cache.
    pub fn new(files: &[&'a [u8]]) -> Result<Cache<'a>> {
        let files = files
            .iter()
            .map(|&data| {
                if !data.starts_with(MAGIC) {
                    return Err(Error("not a dyld shared cache"));
                }
                let (offset, count) = (word(data, 0x10)?, word(data, 0x14)?);
                if count > MAX_MAPPINGS {
                    return Err(Error("dyld cache has too many mappings"));
                }
                let mappings = (0..count as usize)
                    .map(|i| {
                        let at = offset as usize + MAPPING * i;
                        let mapping = Mapping {
                            address: quad(data, at)?,
                            size: quad(data, at + 8)?,
                            offset: quad(data, at + 16)?,
                        };
                        let end = mapping.offset.checked_add(mapping.size);
                        if end.is_none_or(|end| end > data.len() as u64)
                            || mapping.address.checked_add(mapping.size).is_none()
                        {
                            return Err(Error("dyld cache mapping extends past its file"));
                        }
                        Ok(mapping)
                    })
                    .collect::<Result<_>>()?;
                Ok(File { data, mappings })
            })
            .collect::<Result<_>>()?;
        Ok(Cache { files })
    }

    /// The address of the Mach-O header of the image at `path`, from the
    /// image list of whichever file has it.
    pub fn image(&self, path: &str) -> Result<u64> {
        for file in &self.files {
            let data = file.data;
            let (offset, count) = match word(data, 0x10)? >= IMAGES_MOVED {
                true => (word(data, 0x1c0)?, word(data, 0x1c4)?),
                false => (word(data, 0x18)?, word(data, 0x1c)?),
            };
            if count > MAX_IMAGES {
                return Err(Error("dyld cache has too many images"));
            }
            for i in 0..count as usize {
                let at = offset as usize + IMAGE * i;
                let name = word(data, at + 24)? as usize;
                if c_string(data, name)? == path.as_bytes() {
                    return quad(data, at);
                }
            }
        }
        Err(Error("the dyld cache has no such image"))
    }

    /// `size` bytes at `address`, from the one mapping that holds them all.
    pub fn bytes(&self, address: u64, size: u64) -> Result<&'a [u8]> {
        let (data, offset) = self.locate(address, size)?;
        Ok(&data[offset..offset + size as usize])
    }

    /// Whether the C string at `address` is `text`.
    pub fn c_string_is(&self, address: u64, text: &str) -> bool {
        let size = text.len() as u64 + 1;
        self.bytes(address, size)
            .is_ok_and(|b| b[..b.len() - 1] == *text.as_bytes() && b[b.len() - 1] == 0)
    }

    /// The Mach-O header at `address`: its segments and sections, with the
    /// cache's addresses.
    pub fn macho(&self, address: u64) -> Result<macho::Header> {
        let (data, offset) = self.locate(address, 32)?;
        macho::parse(data, offset)
    }

    /// The file and offset of `address`, where one mapping holds `size`
    /// bytes from there.
    fn locate(&self, address: u64, size: u64) -> Result<(&'a [u8], usize)> {
        self.files
            .iter()
            .find_map(|file| {
                file.mappings.iter().find_map(|m| {
                    let start = address.checked_sub(m.address)?;
                    (start.checked_add(size)? <= m.size)
                        .then(|| (file.data, (m.offset + start) as usize))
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

fn c_string(data: &[u8], at: usize) -> Result<&[u8]> {
    let rest = data.get(at..).ok_or(Error("truncated dyld cache"))?;
    let end = rest
        .iter()
        .position(|&b| b == 0)
        .ok_or(Error("unterminated dyld cache string"))?;
    Ok(&rest[..end])
}

/// Builds small caches for tests: files with mappings, images and bytes at
/// addresses.
#[cfg(test)]
pub(crate) mod build {
    /// One file: (address, file offset, bytes) per mapping, and images by
    /// (path, header address).
    pub fn file(mappings: &[(u64, usize, &[u8])], images: &[(&str, u64)]) -> Vec<u8> {
        let mapping_offset = 0x1c8usize;
        let images_offset = mapping_offset + 32 * mappings.len();
        let paths_offset = images_offset + 32 * images.len();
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
        put(&mut out, 0x1c0, &(images_offset as u32).to_le_bytes());
        put(&mut out, 0x1c4, &(images.len() as u32).to_le_bytes());
        let mut path_at = paths_offset;
        for (i, (path, address)) in images.iter().enumerate() {
            let at = images_offset + 32 * i;
            put(&mut out, at, &address.to_le_bytes());
            put(&mut out, at + 24, &(path_at as u32).to_le_bytes());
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
        let cache = Cache::new(&[&one, &two]).unwrap();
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
    fn refuses_what_is_not_a_cache() {
        assert!(Cache::new(&[b"not a cache at all"]).is_err());
        let mut bad = build::file(&[(0x1000, 0x400, b"x")], &[]);
        // The mapping's size now runs past the file.
        bad[0x1c8 + 8] = 0xff;
        assert!(Cache::new(&[&bad]).is_err());
        let short = &build::file(&[], &[])[..0x12];
        assert!(Cache::new(&[short]).is_err());
    }
}
