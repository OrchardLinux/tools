//! Giving a file of an HFS+ volume new contents, in the volume's own bytes
//! and without restructuring it: no B-tree gains, loses or moves a record.
//! What changes is the file's data in its blocks, fixed-width fields of its
//! catalog record (the fork's size and extents) and of its compression
//! header, and, only when the contents need more blocks than the file has,
//! the allocation bitmap and the volume headers' free block count.
//!
//! Made for Apple's restore ramdisks before iOS 16, which are HFSX volumes
//! whose programs are zlib-compressed into their resource forks (decmpfs
//! type 4). A file like that stays one: the new contents are compressed
//! into the same fork. A plain file's data fork is written as it is.
use crate::decmpfs::{self, Codec, Header};
use crate::hfs::UF_COMPRESSED;
use crate::Error;

/// Why a file was not replaced. The volume is unchanged then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The volume or the file is not what this module changes.
    Format(Error),
    /// The contents take `needs` bytes on the volume; the file's fork has
    /// `has`, and no run of free blocks next to it or elsewhere (`free`
    /// bytes are free in all) holds the rest.
    TooLarge { needs: u64, has: u64, free: u64 },
}

impl From<Error> for Refusal {
    fn from(e: Error) -> Refusal {
        Refusal::Format(e)
    }
}

/// What [`replace`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Replaced {
    /// The file's compression header before, when it was compressed.
    pub compressed: Option<Header>,
    /// The bytes written into the fork (the compressed stream, or the
    /// contents of a plain file).
    pub takes: u64,
    /// The bytes the fork's blocks held before.
    pub had: u64,
    /// The bytes of free blocks the fork was given.
    pub added: u64,
}

const HEADER_AT: usize = 1024;
const TRUNCATED: Error = Error("truncated HFS structure");

fn be16(b: &[u8], at: usize) -> Result<u16, Error> {
    b.get(at..at + 2).map(|s| u16::from_be_bytes([s[0], s[1]])).ok_or(TRUNCATED)
}

fn be32(b: &[u8], at: usize) -> Result<u32, Error> {
    b.get(at..at + 4).map(|s| u32::from_be_bytes(s.try_into().unwrap())).ok_or(TRUNCATED)
}

fn be64(b: &[u8], at: usize) -> Result<u64, Error> {
    b.get(at..at + 8).map(|s| u64::from_be_bytes(s.try_into().unwrap())).ok_or(TRUNCATED)
}

/// Whether `image` starts with an HFS+ or HFSX volume.
pub fn is_volume(image: &[u8]) -> bool {
    matches!(image.get(HEADER_AT..HEADER_AT + 2), Some(b"H+" | b"HX"))
}

/// A fork whose eight extents in its record hold all of it.
#[derive(Debug, Clone, Copy)]
struct Fork {
    size: u64,
    blocks: u32,
    extents: [(u32, u32); 8],
}

impl Fork {
    fn used(&self) -> usize {
        self.extents.iter().take_while(|e| e.1 != 0).count()
    }

    /// The 80-byte record with this fork's size and extents (its clump
    /// size stays).
    fn put(&self, record: &mut [u8]) {
        record[..8].copy_from_slice(&self.size.to_be_bytes());
        record[12..16].copy_from_slice(&self.blocks.to_be_bytes());
        for (i, (start, count)) in self.extents.iter().enumerate() {
            record[16 + 8 * i..20 + 8 * i].copy_from_slice(&start.to_be_bytes());
            record[20 + 8 * i..24 + 8 * i].copy_from_slice(&count.to_be_bytes());
        }
    }
}

/// A leaf record: its key, and where its value is in the tree's fork.
struct Record {
    key: Vec<u8>,
    at: u64,
    len: u64,
}

struct Volume<'a> {
    image: &'a mut [u8],
    block: u64,
    blocks: u64,
}

impl Volume<'_> {
    fn header(&self) -> &[u8] {
        &self.image[HEADER_AT..HEADER_AT + 512]
    }

    fn fork(&self, record: &[u8]) -> Result<Fork, Error> {
        let mut extents = [(0, 0); 8];
        for (i, extent) in extents.iter_mut().enumerate() {
            *extent = (be32(record, 16 + 8 * i)?, be32(record, 20 + 8 * i)?);
        }
        let fork = Fork { size: be64(record, 0)?, blocks: be32(record, 12)?, extents };
        let held: u64 = extents.iter().map(|e| u64::from(e.1)).sum();
        if held != u64::from(fork.blocks) || extents[fork.used()..].iter().any(|e| e.1 != 0) {
            return Err(Error("an HFS fork in more than eight extents is not changed here"));
        }
        if extents.iter().any(|&(start, count)| u64::from(start) + u64::from(count) > self.blocks) {
            return Err(Error("HFS extent outside the volume"));
        }
        if fork.size > held * self.block {
            return Err(Error("HFS extents do not cover the fork"));
        }
        Ok(fork)
    }

    /// The image's byte ranges that hold `len` bytes of `fork`'s blocks
    /// from `offset` on.
    fn ranges(&self, fork: &Fork, mut offset: u64, mut len: u64) -> Result<Vec<std::ops::Range<usize>>, Error> {
        let mut out = Vec::new();
        for &(start, count) in &fork.extents {
            if len == 0 {
                break;
            }
            let span = u64::from(count) * self.block;
            if offset >= span {
                offset -= span;
                continue;
            }
            let take = len.min(span - offset);
            let at = u64::from(start) * self.block + offset;
            out.push(at as usize..(at + take) as usize);
            len -= take;
            offset = 0;
        }
        match len {
            0 => Ok(out),
            _ => Err(Error("read outside HFS fork")),
        }
    }

    fn read(&self, fork: &Fork, offset: u64, len: u64) -> Result<Vec<u8>, Error> {
        Ok(self.ranges(fork, offset, len)?.into_iter().flat_map(|r| &self.image[r]).copied().collect())
    }

    fn write(&mut self, fork: &Fork, offset: u64, data: &[u8]) -> Result<(), Error> {
        let mut rest = data;
        for range in self.ranges(fork, offset, data.len() as u64)? {
            let (now, later) = rest.split_at(range.len());
            self.image[range].copy_from_slice(now);
            rest = later;
        }
        Ok(())
    }

    /// Every leaf record of the B-tree in `tree`, in key order.
    fn leaves(&self, tree: &Fork) -> Result<Vec<Record>, Error> {
        let mut out = Vec::new();
        if tree.size == 0 {
            return Ok(out);
        }
        let header = self.read(tree, 0, 64)?;
        let size = u64::from(be16(&header, 32)?);
        if size < 512 || !size.is_power_of_two() {
            return Err(Error("invalid HFS B-tree node size"));
        }
        let nodes = tree.size / size;
        let mut number = u64::from(be32(&header, 24)?);
        let mut visited = 0;
        while number != 0 {
            visited += 1;
            if visited > nodes || number >= nodes {
                return Err(Error("HFS B-tree cycle"));
            }
            let node = self.read(tree, number * size, size)?;
            if node[8] != 0xff {
                return Err(Error("HFS leaf chain reaches a non-leaf node"));
            }
            let count = usize::from(be16(&node, 10)?);
            let table = (size as usize).checked_sub(2 * (count + 1)).filter(|t| *t >= 14).ok_or(Error("invalid HFS record offsets"))?;
            let offset = |i: usize| be16(&node, size as usize - 2 * (i + 1)).map(usize::from);
            for i in 0..count {
                let (a, b) = (offset(i)?, offset(i + 1)?);
                if a < 14 || a + 2 > b || b > table {
                    return Err(Error("invalid HFS record offsets"));
                }
                let key = usize::from(be16(&node, a)?);
                let value = (a + 2 + key + 1) & !1;
                if key < 6 || value > b {
                    return Err(Error("invalid HFS key"));
                }
                out.push(Record { key: node[a + 2..a + 2 + key].to_vec(), at: number * size + value as u64, len: (b - value) as u64 });
            }
            number = u64::from(be32(&node, 0)?);
        }
        Ok(out)
    }

    /// The catalog's record of the file at `path`. Names are compared as
    /// they are written (code unit by code unit).
    fn file<'r>(&self, catalog: &Fork, records: &'r [Record], path: &str) -> Result<(&'r Record, Vec<u8>), Error> {
        let names: Vec<&str> = path.trim_matches('/').split('/').collect();
        if names.iter().any(|n| n.is_empty() || *n == "." || *n == "..") {
            return Err(Error("invalid HFS file path"));
        }
        let mut parent = 2u32;
        let mut found = None;
        for (i, name) in names.iter().enumerate() {
            let units: Vec<u8> = name.encode_utf16().flat_map(u16::to_be_bytes).collect();
            let mut key = parent.to_be_bytes().to_vec();
            key.extend(((units.len() / 2) as u16).to_be_bytes());
            key.extend(units);
            let record = records.iter().find(|r| r.key == key).ok_or(Error("HFS file not found"))?;
            let value = self.read(catalog, record.at, record.len)?;
            let (kind, min) = if i == names.len() - 1 { (2, 248) } else { (1, 88) };
            if value.len() < min || be16(&value, 0)? != kind {
                return Err(Error("unexpected HFS catalog record"));
            }
            parent = be32(&value, 8)?;
            found = Some((record, value));
        }
        found.ok_or(Error("invalid HFS file path"))
    }

    /// Gives `fork` the blocks `bytes` bytes take, from the free blocks
    /// right after its last extent, else from the first run of free blocks
    /// that holds them all, as one more extent. Returns the bitmap to write
    /// and how many blocks were added; nothing is written here.
    fn fit(&self, fork: &mut Fork, bytes: u64) -> Result<Option<(Fork, Vec<u8>, u32)>, Refusal> {
        let need = bytes.div_ceil(self.block);
        if need <= u64::from(fork.blocks) {
            return Ok(None);
        }
        let header = self.header();
        let free = u64::from(be32(header, 48)?);
        let refused = Refusal::TooLarge { needs: bytes, has: u64::from(fork.blocks) * self.block, free: free * self.block };
        let extra = need - u64::from(fork.blocks);
        let bitmap_fork = self.fork(&header[112..192])?;
        let bytes_of_map = self.blocks.div_ceil(8);
        if bitmap_fork.size < bytes_of_map {
            return Err(Error("HFS allocation file is shorter than the volume").into());
        }
        let mut bitmap = self.read(&bitmap_fork, 0, bytes_of_map)?;
        if extra > free {
            return Err(refused);
        }
        let is_free = |bitmap: &[u8], b: u64| bitmap[(b / 8) as usize] & (0x80 >> (b % 8)) == 0;
        let run_at = |bitmap: &[u8], start: u64| start + extra <= self.blocks && (start..start + extra).all(|b| is_free(bitmap, b));
        let used = fork.used();
        let after = used.checked_sub(1).map(|last| u64::from(fork.extents[last].0) + u64::from(fork.extents[last].1));
        let start = match after {
            Some(after) if run_at(&bitmap, after) => {
                fork.extents[used - 1].1 += extra as u32;
                after
            }
            _ if used == 8 => return Err(refused),
            _ => {
                // The first run of free blocks long enough.
                let (mut start, mut found) = (0, None);
                while start + extra <= self.blocks {
                    match (start..start + extra).rev().find(|&b| !is_free(&bitmap, b)) {
                        Some(taken) => start = taken + 1,
                        None => {
                            found = Some(start);
                            break;
                        }
                    }
                }
                let start = found.ok_or(refused)?;
                fork.extents[used] = (start as u32, extra as u32);
                start
            }
        };
        for b in start..start + extra {
            bitmap[(b / 8) as usize] |= 0x80 >> (b % 8);
        }
        fork.blocks = need as u32;
        Ok(Some((bitmap_fork, bitmap, extra as u32)))
    }

    /// Writes the bitmap [`Volume::fit`] made and takes its blocks off the
    /// free count, in the volume header and in the alternate one (which is
    /// 1024 bytes before the end of the device the volume was made on).
    fn allocate(&mut self, bitmap_fork: &Fork, bitmap: &[u8], added: u32) -> Result<(), Error> {
        self.write(bitmap_fork, 0, bitmap)?;
        let free = (be32(self.header(), 48)? - added).to_be_bytes();
        let primary: [u8; 48] = self.header()[..48].try_into().unwrap();
        let ends = [self.image.len() as u64, self.blocks * self.block];
        let mut at = vec![HEADER_AT];
        for end in ends {
            let alternate = (end as usize).saturating_sub(1024);
            // The same volume: its signature, block size and block count.
            let same = self.image.get(alternate..alternate + 48).is_some_and(|a| a[..2] == primary[..2] && a[40..] == primary[40..]);
            if same && !at.contains(&alternate) {
                at.push(alternate);
            }
        }
        for at in at {
            self.image[at + 48..at + 52].copy_from_slice(&free);
        }
        Ok(())
    }
}

/// Writes `data` as the contents of the file at `path` (`a/b/c` from the
/// root) of the HFS+ volume `image` starts with. A file compressed into its
/// resource fork with zlib keeps that form; a plain file's data fork takes
/// the data as it is. Where the file's blocks are too few, free blocks are
/// added to it. Anything else (a file compressed inside its attribute or
/// with another codec, a fork in more than eight extents, a hard link) is
/// refused, and so is data that finds no room.
pub fn replace(image: &mut [u8], path: &str, data: &[u8]) -> Result<Replaced, Refusal> {
    let header = image.get(HEADER_AT..HEADER_AT + 512).ok_or(Error("not an HFS+ volume"))?.to_vec();
    if &header[..2] != b"H+" && &header[..2] != b"HX" {
        return Err(Error("not an HFS+ volume").into());
    }
    let block = u64::from(be32(&header, 40)?);
    let blocks = u64::from(be32(&header, 44)?);
    if block < 512 || !block.is_power_of_two() || blocks == 0 || block.checked_mul(blocks).is_none_or(|end| end > image.len() as u64) {
        return Err(Error("invalid HFS volume geometry").into());
    }
    let mut volume = Volume { image, block, blocks };
    let catalog = volume.fork(&header[272..352])?;
    let attributes = volume.fork(&header[352..432])?;
    let records = volume.leaves(&catalog)?;
    let (record, mut value) = volume.file(&catalog, &records, path)?;
    if value[48..56] == *b"hlnkhfs+" {
        return Err(Error("an HFS hard link is not changed here").into());
    }
    let id = be32(&value, 8)?;

    // What goes into which fork, and the compression header to change.
    let (fork_at, contents, attribute) = if value[41] & UF_COMPRESSED == 0 {
        (88, data.to_vec(), None)
    } else {
        let mut key = vec![0, 0];
        key.extend(id.to_be_bytes());
        key.extend([0; 4]);
        key.extend((decmpfs::ATTRIBUTE.len() as u16).to_be_bytes());
        key.extend(decmpfs::ATTRIBUTE.encode_utf16().flat_map(u16::to_be_bytes));
        let records = volume.leaves(&attributes)?;
        let attribute = records.iter().find(|r| r.key == key).ok_or(Error("HFS compression attribute missing"))?;
        let stored = volume.read(&attributes, attribute.at, attribute.len)?;
        // Kept in the record itself (kHFSPlusAttrInlineData).
        if stored.len() < 32 || be32(&stored, 0)? != 0x10 || (be32(&stored, 12)? as usize) < 16 {
            return Err(Error("unsupported or truncated HFS attribute").into());
        }
        let header = Header::parse(&stored[16..])?;
        if header.codec != Codec::Zlib || !header.in_fork {
            return Err(Error("an HFS file compressed other than with zlib into its resource fork is not changed here").into());
        }
        let old = volume.fork(&value[168..248])?;
        let old = volume.read(&old, 0, old.size)?;
        let map = decmpfs::fork_map(&old)?;
        let new = decmpfs::zlib_fork(data, map, None).ok_or(Error("the data does not compress into a resource fork"))?;
        (168, new, Some((attribute.at, header)))
    };
    let mut fork = volume.fork(&value[fork_at..fork_at + 80])?;
    let had = u64::from(fork.blocks) * block;
    let allocation = volume.fit(&mut fork, contents.len() as u64)?;
    fork.size = contents.len() as u64;
    // The ranges every write below goes to, checked before the first one.
    let held = u64::from(fork.blocks) * block;
    volume.ranges(&fork, 0, held)?;
    volume.ranges(&catalog, record.at, record.len)?;
    if let Some((at, _)) = attribute {
        volume.ranges(&attributes, at + 16 + 8, 8)?;
    }

    let added = match &allocation {
        Some((bitmap_fork, bitmap, added)) => {
            volume.allocate(bitmap_fork, bitmap, *added)?;
            u64::from(*added) * block
        }
        None => 0,
    };
    let mut padded = contents.clone();
    padded.resize(held as usize, 0);
    volume.write(&fork, 0, &padded)?;
    fork.put(&mut value[fork_at..fork_at + 80]);
    volume.write(&catalog, record.at, &value)?;
    if let Some((at, _)) = attribute {
        // The decompressed size, after the header's magic and type.
        volume.write(&attributes, at + 16 + 8, &(data.len() as u64).to_le_bytes())?;
    }
    Ok(Replaced { compressed: attribute.map(|(_, header)| header), takes: contents.len() as u64, had, added })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hfs::{self, Entry, Kind, Meta};
    use crate::hfs_write::{write, Options};

    const BLOCK: usize = 4096;

    fn put32(image: &mut [u8], at: usize, v: u32) {
        image[at..at + 4].copy_from_slice(&v.to_be_bytes());
    }

    /// A volume with /usr/libexec/tool (`tool`), /usr/libexec/other and
    /// `slack` bytes free.
    fn image(tool: &[u8], slack: u64) -> Vec<u8> {
        let meta = Meta { mode: 0o755, ..Meta::default() };
        let entry = |path: &str, kind| Entry { path: path.into(), meta, kind };
        let entries = [
            entry("/", Kind::Folder),
            entry("/usr", Kind::Folder),
            entry("/usr/libexec", Kind::Folder),
            entry("/usr/libexec/tool", Kind::File(tool.to_vec())),
            entry("/usr/libexec/other", Kind::File(vec![9; 3 * BLOCK])),
        ];
        let options = Options { name: "Test".into(), block_size: BLOCK as u32, created: 1, modified: 2, finder: [0; 32], min_size: 0, slack };
        write(&entries, &options).unwrap()
    }

    /// Takes `count` free blocks at `start` for a test's own use.
    fn take(image: &mut [u8], start: u32, count: u32) {
        let bitmap = be32(image, HEADER_AT + 112 + 16).unwrap() as usize * BLOCK;
        for b in start..start + count {
            assert_eq!(image[bitmap + b as usize / 8] & (0x80 >> (b % 8)), 0, "block {b} is free");
            image[bitmap + b as usize / 8] |= 0x80 >> (b % 8);
        }
        let end = image.len();
        for header in [HEADER_AT, end - 1024] {
            let free = be32(image, header + 48).unwrap();
            put32(image, header + 48, free - count);
        }
    }

    /// The first block after the volume's files.
    fn first_free(image: &[u8]) -> u32 {
        be32(image, HEADER_AT + 52).unwrap()
    }

    /// Makes /usr/libexec/tool a file compressed as the ramdisks' programs
    /// are: an attributes tree with its compression header, and the zlib
    /// stream in a resource fork of `fork_blocks` blocks.
    fn compress(image: &mut [u8], contents: &[u8], fork_blocks: u32) {
        let stream = decmpfs::zlib_fork(contents, &[7; 50], None).unwrap();
        assert!(stream.len() <= fork_blocks as usize * BLOCK);
        let at = first_free(image);
        // Two nodes of attributes (the header node and a leaf), then the fork.
        take(image, at, 2 + fork_blocks);
        let (tree, fork) = (at as usize * BLOCK, (at + 2) as usize * BLOCK);
        image[fork..fork + stream.len()].copy_from_slice(&stream);

        let (catalog_at, id) = {
            let volume = Volume { image: &mut image[..], block: BLOCK as u64, blocks: 0 };
            let header = volume.header().to_vec();
            let volume = Volume { blocks: u64::from(be32(&header, 44).unwrap()), ..volume };
            let catalog = volume.fork(&header[272..352]).unwrap();
            let records = volume.leaves(&catalog).unwrap();
            let (record, value) = volume.file(&catalog, &records, "usr/libexec/tool").unwrap();
            (volume.ranges(&catalog, record.at, 248).unwrap()[0].start, be32(&value, 8).unwrap())
        };
        // The catalog record: compressed, no data fork, the resource fork.
        image[catalog_at + 41] |= UF_COMPRESSED;
        image[catalog_at + 88..catalog_at + 248].fill(0);
        image[catalog_at + 168..catalog_at + 176].copy_from_slice(&(stream.len() as u64).to_be_bytes());
        put32(image, catalog_at + 168 + 12, fork_blocks);
        put32(image, catalog_at + 168 + 16, at + 2);
        put32(image, catalog_at + 168 + 20, fork_blocks);

        // The attributes tree: the empty one's header node, with one leaf.
        let old = be32(image, HEADER_AT + 352 + 16).unwrap() as usize * BLOCK;
        image.copy_within(old..old + BLOCK, tree);
        for (field, v) in [(14, 1 << 16), (16, 1), (20, 1), (24, 1), (28, 1), (36, 2)] {
            put32(image, tree + field, v);
        }
        image[tree + 14 + 106 + 128] = 0xc0;
        let mut record = vec![0, 0];
        record.extend(id.to_be_bytes());
        record.extend([0; 4]);
        record.extend((decmpfs::ATTRIBUTE.len() as u16).to_be_bytes());
        record.extend(decmpfs::ATTRIBUTE.encode_utf16().flat_map(u16::to_be_bytes));
        record.splice(0..0, (record.len() as u16).to_be_bytes());
        record.extend(0x10u32.to_be_bytes());
        record.extend([0; 8]);
        record.extend(16u32.to_be_bytes());
        record.extend(b"fpmc");
        record.extend(4u32.to_le_bytes());
        record.extend((contents.len() as u64).to_le_bytes());
        let leaf = tree + BLOCK;
        image[leaf + 8] = 0xff;
        image[leaf + 9] = 1;
        image[leaf + 11] = 1;
        image[leaf + 14..leaf + 14 + record.len()].copy_from_slice(&record);
        image[leaf + BLOCK - 2..leaf + BLOCK].copy_from_slice(&14u16.to_be_bytes());
        image[leaf + BLOCK - 4..leaf + BLOCK - 2].copy_from_slice(&(14 + record.len() as u16).to_be_bytes());
        for header in [HEADER_AT, image.len() - 1024] {
            image[header + 352..header + 360].copy_from_slice(&(2 * BLOCK as u64).to_be_bytes());
            put32(image, header + 352 + 12, 2);
            put32(image, header + 352 + 16, at);
            put32(image, header + 352 + 20, 2);
        }
    }

    fn free(image: &[u8]) -> u32 {
        let alternate = be32(image, image.len() - 1024 + 48).unwrap();
        let primary = be32(image, HEADER_AT + 48).unwrap();
        assert_eq!(primary, alternate, "both headers count the same free blocks");
        // And the bitmap agrees with them.
        let bitmap = be32(image, HEADER_AT + 112 + 16).unwrap() as usize * BLOCK;
        let blocks = be32(image, HEADER_AT + 44).unwrap() as usize;
        let clear = (0..blocks).filter(|b| image[bitmap + b / 8] & (0x80 >> (b % 8)) == 0).count();
        assert_eq!(clear, primary as usize);
        primary
    }

    fn read(image: &[u8], path: &str) -> Vec<u8> {
        hfs::Volume::open(image, 0).unwrap().read(path).unwrap()
    }

    /// As incompressible as it gets, so sizes on the volume are known.
    fn noise(len: usize) -> Vec<u8> {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect()
    }

    #[test]
    fn a_plain_file_takes_new_contents_in_its_blocks() {
        let mut image = image(&[1; 6000], 0);
        let before = free(&image);
        let done = replace(&mut image, "usr/libexec/tool", b"shorter").unwrap();
        assert_eq!(done, Replaced { compressed: None, takes: 7, had: 2 * BLOCK as u64, added: 0 });
        assert_eq!(read(&image, "usr/libexec/tool"), b"shorter");
        let longer = noise(2 * BLOCK);
        replace(&mut image, "/usr/libexec/tool", &longer).unwrap();
        assert_eq!(read(&image, "usr/libexec/tool"), longer);
        assert_eq!(read(&image, "usr/libexec/other"), vec![9; 3 * BLOCK]);
        assert_eq!(free(&image), before);
    }

    #[test]
    fn a_plain_file_grows_into_free_blocks() {
        // The file is followed by another, so its new blocks are a second extent.
        let mut image = image(&[1; 6000], 64 << 10);
        let before = free(&image);
        let longer = noise(5 * BLOCK + 1);
        let done = replace(&mut image, "usr/libexec/tool", &longer).unwrap();
        assert_eq!((done.had, done.added), (2 * BLOCK as u64, 4 * BLOCK as u64));
        assert_eq!(read(&image, "usr/libexec/tool"), longer);
        assert_eq!(read(&image, "usr/libexec/other"), vec![9; 3 * BLOCK]);
        assert_eq!(free(&image), before - 4);
        // Once more: the blocks after its last extent are free, which grows instead.
        let longest = noise(8 * BLOCK);
        assert_eq!(replace(&mut image, "usr/libexec/tool", &longest).unwrap().added, 2 * BLOCK as u64);
        assert_eq!(read(&image, "usr/libexec/tool"), longest);
        assert_eq!(free(&image), before - 6);
    }

    #[test]
    fn what_finds_no_room_is_refused_and_changes_nothing() {
        let mut image = image(&[1; 6000], 0);
        let original = image.clone();
        let available = u64::from(free(&image)) * BLOCK as u64;
        let refused = replace(&mut image, "usr/libexec/tool", &noise(64 * BLOCK)).unwrap_err();
        assert_eq!(refused, Refusal::TooLarge { needs: 64 * BLOCK as u64, has: 2 * BLOCK as u64, free: available });
        assert_eq!(image, original);
        assert_eq!(replace(&mut image, "usr/libexec/absent", b"x").unwrap_err(), Refusal::Format(Error("HFS file not found")));
        assert_eq!(replace(&mut image, "usr/libexec", b"x").unwrap_err(), Refusal::Format(Error("unexpected HFS catalog record")));
        assert_eq!(image, original);
        assert!(is_volume(&image) && !is_volume(&image[1..]));
    }

    #[test]
    fn a_compressed_file_stays_compressed() {
        let old: Vec<u8> = (0..90_000u32).map(|i| (i % 7) as u8).collect();
        let mut image = image(b"", 256 << 10);
        compress(&mut image, &old, 2);
        assert_eq!(read(&image, "usr/libexec/tool"), old);
        let before = free(&image);

        // Smaller on the volume than what it replaces: the same blocks.
        let small: Vec<u8> = (0..70_000u32).map(|i| (i % 5) as u8).collect();
        let done = replace(&mut image, "usr/libexec/tool", &small).unwrap();
        let header = Header { codec: Codec::Zlib, in_fork: true, size: 90_000 };
        assert_eq!((done.compressed, done.had, done.added), (Some(header), 2 * BLOCK as u64, 0));
        assert_eq!(read(&image, "usr/libexec/tool"), small);
        assert_eq!(hfs::Volume::open(&image[..], 0).unwrap().file_size("usr/libexec/tool").unwrap(), 70_000);
        assert_eq!(free(&image), before);

        // Larger, and longer than the file was: blocks are added to the fork.
        let large = noise(100_000);
        let done = replace(&mut image, "usr/libexec/tool", &large).unwrap();
        assert!(done.takes > 100_000 && done.added == (done.takes.div_ceil(BLOCK as u64) - 2) * BLOCK as u64);
        assert_eq!(read(&image, "usr/libexec/tool"), large);
        assert_eq!(read(&image, "usr/libexec/other"), vec![9; 3 * BLOCK]);
        assert_eq!(free(&image), before - (done.added / BLOCK as u64) as u32);
        // The resource map of the fork it replaced is kept.
        let stream = decmpfs::zlib_fork(&large, &[7; 50], None).unwrap();
        assert_eq!(done.takes, stream.len() as u64);
    }

    #[test]
    fn other_compressed_forms_are_refused() {
        let mut image = image(b"", 256 << 10);
        compress(&mut image, &[3; 5000], 1);
        // LZVN in the resource fork (type 8).
        let at = image.windows(8).position(|w| w == b"fpmc\x04\0\0\0").unwrap();
        image[at + 4] = 8;
        let original = image.clone();
        assert!(matches!(replace(&mut image, "usr/libexec/tool", b"x"), Err(Refusal::Format(_))));
        assert_eq!(image, original);
    }
}
