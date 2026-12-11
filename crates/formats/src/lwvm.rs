//! LwVM, the partition scheme of the 32-bit boards' flash: one 4 KiB header
//! at the start of the medium and a copy at the end of its first chunk. The
//! medium is cut into chunks; the header lists up to eight partitions and
//! says, for every physical chunk, which partition's which logical chunk it
//! holds. All offsets are bytes; identifiers are stored in network order.
//!
//! As orchard's Python (`lwvm.py`, from Shayne Legault's LwVM installer),
//! which this gives the same answers as, byte for byte.

use crate::{Error, Result};

pub const MAGIC: [u8; 16] = [0x6a, 0x90, 0x88, 0xcf, 0x8a, 0xfd, 0x63, 0x0a, 0xe3, 0x51, 0xe2, 0x48, 0x87, 0xe0, 0xb9, 0x8b];
pub const HEADER_BYTES: usize = 4096;
/// The type of a Linux partition.
pub const LINUX_TYPE: &str = "0fc63daf-8483-4772-8e79-3d69d8477de4";
/// The Discoverable Partitions Specification type for an XBOOTLDR partition.
pub const XBOOTLDR_TYPE: &str = "bc13c2ff-59e6-4262-a352-b275fd6f7172";
/// The type of an HFS+ partition (iOS's system and data).
pub const HFS_TYPE: &str = "48465300-0000-11aa-aa11-00306543ecac";
/// A physical chunk nobody owns.
const FREE_CHUNK: u16 = 0xf111;
const MOST_PARTITIONS: usize = 8;
const DESCRIPTORS: usize = 0x200;
const DESCRIPTOR: usize = 128;
const MAP: usize = 0x800;
const MAP_WORDS: usize = 1024;

/// A run of a partition that lies in one piece on the medium.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extent {
    pub logical: u64,
    pub physical: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partition {
    /// Counted from 1, in the header's order.
    pub number: usize,
    pub kind: String,
    pub partuuid: String,
    /// Its range in the virtual space the header describes.
    pub begin: u64,
    pub end: u64,
    pub bytes: u64,
    pub attributes: u64,
    pub name: String,
    pub extents: Vec<Extent>,
}

/// A header pair that was checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub media_bytes: u64,
    pub chunk_bytes: u64,
    /// Where the header's copy lies.
    pub backup_offset: u64,
    pub partitions: Vec<Partition>,
}

/// A checked, in-memory plan for splitting whole trailing chunks from an
/// existing Linux entry. The caller writes `header` as both LwVM copies only
/// after it has checked the returned partition geometry against its install
/// plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailSplit {
    pub header: Vec<u8>,
    pub source: Partition,
    pub root: Partition,
    pub boot: Partition,
    /// The first physical chunk reassigned from `source` to `boot`.
    pub tail_first_chunk: u64,
    pub tail_chunks: u64,
}

fn le32(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
}

fn le64(data: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(data[at..at + 8].try_into().unwrap())
}

fn word(header: &[u8], physical: usize) -> u16 {
    u16::from_le_bytes(header[MAP + physical * 2..MAP + physical * 2 + 2].try_into().unwrap())
}

/// An identifier as text: the 16 bytes in network order.
fn uuid_text(bytes: &[u8]) -> String {
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

fn uuid_bytes(text: &str) -> Result<[u8; 16]> {
    let hex: String = text.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 || text.len() != 36 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(Error("not a partition identifier"));
    }
    let mut bytes = [0u8; 16];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| Error("not a partition identifier"))?;
    }
    Ok(bytes)
}

/// The size of a chunk on a medium of `media_bytes`: the power of two that
/// cuts it into at most 1024 chunks.
pub fn chunk_size(media_bytes: u64) -> Result<u64> {
    if media_bytes < 8192 || media_bytes % HEADER_BYTES as u64 != 0 {
        return Err(Error("LwVM medium size is unsupported"));
    }
    let shifted = (media_bytes - 1) >> 10;
    if shifted == 0 || shifted > 0xffff_ffff {
        return Err(Error("LwVM chunk geometry is unsupported"));
    }
    let chunk = 1u64 << (64 - shifted.leading_zeros());
    if chunk < 2 * HEADER_BYTES as u64 || media_bytes / chunk < 2 {
        return Err(Error("LwVM chunk geometry is unsupported"));
    }
    Ok(chunk)
}

/// The header's CRC-32, over the header with its checksum field zero.
pub fn checksum(header: &[u8]) -> u32 {
    let mut checked = header.to_vec();
    checked[0x2c..0x30].fill(0);
    crc32fast::hash(&checked)
}

/// The iPhone 5's (N42) Data end as the 12H321 restore leaves it, and after
/// iOS's own release of its tail for a Data filesystem shrunk to 3 GiB.
pub const N42_DATA_ORIGINAL_END: u64 = 15_854_493_696;
pub const N42_DATA_RELEASED_END: u64 = 5_605_498_880;

/// iOS's own LwVM tail release, byte for byte (resize-hfs-n42
/// `n42_release_header`, Shayne Legault, MIT; what AppleLwVM writes): the
/// second entry (Data) ends at `end`, every chunk of Data past it is marked
/// free and the CRC is computed again. Nothing else changes. The device's
/// kernel takes the result only where Data's own filesystem fits `end`.
pub fn release_tail(header: &[u8], end: u64) -> Result<Vec<u8>> {
    let snapshot = parse(header, header, None)?;
    let data = snapshot.partitions.iter().find(|p| p.number == 2).ok_or_else(|| Error("the table has no second entry to release"))?;
    let at = DESCRIPTORS + DESCRIPTOR;
    let (begin, old_end) = (le64(header, at + 32), le64(header, at + 40));
    let chunk = snapshot.chunk_bytes;
    if end <= begin || end >= old_end || (end - begin) % chunk != 0 || data.extents.is_empty() {
        return Err(Error("the second entry cannot be released to that end"));
    }
    let keep = (end - begin) / chunk;
    let mut next = header.to_vec();
    next[at + 40..at + 48].copy_from_slice(&end.to_le_bytes());
    for slot in 1..MAP_WORDS {
        let w = word(&next, slot);
        if w >> 12 == 1 && u64::from(w & 0x3ff) >= keep {
            next[MAP + 2 * slot..MAP + 2 * slot + 2].copy_from_slice(&FREE_CHUNK.to_le_bytes());
        }
    }
    let crc = checksum(&next);
    next[0x2c..0x30].copy_from_slice(&crc.to_le_bytes());
    parse(&next, &next, None)?;
    Ok(next)
}

static N42_RELEASE_ALLOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether iOS has confirmed, in this run, that Data's filesystem is 3 GiB
/// (resize-hfs-n42 `verify-shrink`): Linux can't read it, iOS encrypts it.
/// Only then does an install plan iOS's release of Data's tail.
pub fn allow_n42_release(allowed: bool) {
    N42_RELEASE_ALLOWED.store(allowed, std::sync::atomic::Ordering::SeqCst);
}

/// The released header on an iPhone 5 whose table is still the restore's
/// (two entries, Data ending at [`N42_DATA_ORIGINAL_END`]) and whose shrink
/// iOS has confirmed ([`allow_n42_release`]); None otherwise.
pub fn n42_released(header: &[u8]) -> Option<Vec<u8>> {
    if !N42_RELEASE_ALLOWED.load(std::sync::atomic::Ordering::SeqCst) {
        return None;
    }
    let s = parse(header, header, None).ok()?;
    let at = DESCRIPTORS + DESCRIPTOR;
    (s.partitions.len() == 2 && le64(header, at + 40) == N42_DATA_ORIGINAL_END && s.chunk_bytes == 16 << 20)
        .then(|| release_tail(header, N42_DATA_RELEASED_END).ok())
        .flatten()
}

/// Checks a header and its copy and reads the partitions. `media_bytes` is
/// the medium's size as its provider gives it, where that is known.
pub fn parse(primary: &[u8], backup: &[u8], media_bytes: Option<u64>) -> Result<Snapshot> {
    if primary.len() != HEADER_BYTES || primary != backup || primary[..16] != MAGIC {
        return Err(Error("LwVM header pair is incomplete or disagrees"));
    }
    if checksum(primary) != le32(primary, 0x2c) {
        return Err(Error("LwVM header CRC differs"));
    }
    let (size, count) = (le64(primary, 0x20), le32(primary, 0x28) as usize);
    let chunk = chunk_size(size)?;
    if media_bytes.is_some_and(|media| media != size) {
        return Err(Error("LwVM medium size differs from the provider"));
    }
    if primary[0x10..0x20].iter().all(|b| *b == 0) {
        return Err(Error("LwVM medium identity is zero"));
    }
    if !(1..=MOST_PARTITIONS).contains(&count) {
        return Err(Error("LwVM descriptor count is unsupported"));
    }
    let mut parts: Vec<Partition> = Vec::new();
    for index in 0..count {
        let raw = &primary[DESCRIPTORS + index * DESCRIPTOR..DESCRIPTORS + (index + 1) * DESCRIPTOR];
        let (kind, identity) = (&raw[..16], &raw[16..32]);
        let (begin, end, attributes) = (le64(raw, 32), le64(raw, 40), le64(raw, 48));
        let partuuid = uuid_text(identity);
        if kind.iter().all(|b| *b == 0) || identity.iter().all(|b| *b == 0) || parts.iter().any(|p| p.partuuid == partuuid) {
            return Err(Error("LwVM partition identity is zero or repeated"));
        }
        let header = HEADER_BYTES as u64;
        if begin < header || begin >= end || end > size || begin % header != 0 || end % header != 0 {
            return Err(Error("LwVM partition range is invalid"));
        }
        if parts.iter().any(|p| begin < p.end && end > p.begin) {
            return Err(Error("LwVM virtual partition ranges overlap"));
        }
        let units: Vec<u16> = raw[56..128].chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
        let name = String::from_utf16(&units).map_err(|_| Error("LwVM partition name is not text"))?;
        parts.push(Partition {
            number: index + 1,
            kind: uuid_text(kind),
            partuuid,
            begin,
            end,
            bytes: end - begin,
            attributes,
            name: name.trim_end_matches('\0').to_owned(),
            extents: Vec::new(),
        });
    }
    // Which physical chunk holds each partition's logical chunks.
    let chunks = (size / chunk) as usize;
    let mut owned: Vec<std::collections::BTreeMap<u64, u64>> = vec![Default::default(); count];
    for physical in 0..MAP_WORDS {
        let entry = word(primary, physical);
        let (owner, logical) = ((entry >> 12) as usize, u64::from(entry & 0xfff));
        if owner == 15 {
            let known = (physical == 0 && entry == 0xf000) || (physical > 0 && physical < chunks && entry == FREE_CHUNK) || (physical >= chunks && entry == 0xf3ff);
            if !known {
                return Err(Error("LwVM has an unknown allocation sentinel"));
            }
            continue;
        }
        if owner >= count || physical == 0 || physical >= chunks {
            return Err(Error("LwVM chunk owner or physical address is invalid"));
        }
        if owned[owner].insert(logical, physical as u64).is_some() {
            return Err(Error("LwVM logical chunk is aliased"));
        }
    }
    for (part, owned) in parts.iter_mut().zip(&owned) {
        let needed = part.bytes.div_ceil(chunk);
        if owned.len() as u64 != needed || !owned.keys().copied().eq(0..needed) {
            return Err(Error("LwVM partition chunk coverage is incomplete"));
        }
        for (&logical, &physical) in owned {
            let length = chunk.min(part.bytes - logical * chunk);
            let offset = physical * chunk;
            if offset + length > size {
                return Err(Error("LwVM partition extent exceeds the medium"));
            }
            match part.extents.last_mut() {
                Some(last) if last.physical + last.bytes == offset => last.bytes += length,
                _ => part.extents.push(Extent { logical: logical * chunk, physical: offset, bytes: length }),
            }
        }
    }
    Ok(Snapshot { media_bytes: size, chunk_bytes: chunk, backup_offset: chunk - HEADER_BYTES as u64, partitions: parts })
}

/// `(first physical chunk, chunks)` of the unallocated chunks that lie back
/// to back, longest first. Only such a run can hold a Linux partition the
/// kernel's LwVM reader adds: it takes one whose chunks are in order and in
/// one piece.
pub fn free_runs(header: &[u8], snapshot: &Snapshot) -> Vec<(u64, u64)> {
    let chunks = snapshot.media_bytes / snapshot.chunk_bytes;
    let (mut runs, mut start) = (Vec::new(), None);
    for physical in 1..=chunks {
        let free = physical < chunks && word(header, physical as usize) == FREE_CHUNK;
        match (free, start) {
            (true, None) => start = Some(physical),
            (false, Some(first)) => {
                runs.push((first, physical - first));
                start = None;
            }
            _ => {}
        }
    }
    runs.sort_by_key(|&(first, count)| (std::cmp::Reverse(count), first));
    runs
}

/// `(first byte, bytes)` of the virtual space behind every partition, where
/// a new entry's range goes.
pub fn virtual_room(snapshot: &Snapshot) -> (u64, u64) {
    let header = HEADER_BYTES as u64;
    let begin = snapshot.partitions.iter().map(|p| p.end).max().unwrap_or(0).max(header).div_ceil(header) * header;
    (begin, virtual_end(snapshot).saturating_sub(begin))
}

/// Where iOS lets a partition end in the virtual space (iOS 8.4.1 LwVM,
/// N42 kernelcache: the geometry at 0x80a71afc, the header check at
/// 0x80a71f30): the media's whole chunks less eight, after the header
/// reserve of two blocks and 16 KiB. A header with a partition past it
/// fails iOS's sanity check, and iOS then waits for its root device.
pub fn virtual_end(snapshot: &Snapshot) -> u64 {
    let chunks = snapshot.media_bytes / snapshot.chunk_bytes;
    match chunks.checked_sub(8) {
        Some(usable) if usable > 0 => usable * snapshot.chunk_bytes + 2 * HEADER_BYTES as u64 + 0x4000,
        _ => 0,
    }
}

/// `(first chunk, chunks)` a new Linux entry could take: the free runs, cut
/// to the virtual room that is left.
pub fn free_space(header: &[u8], snapshot: &Snapshot) -> Vec<(u64, u64)> {
    if snapshot.partitions.len() >= MOST_PARTITIONS {
        return Vec::new();
    }
    let most = virtual_room(snapshot).1 / snapshot.chunk_bytes;
    free_runs(header, snapshot).into_iter().map(|(first, count)| (first, count.min(most))).filter(|&(_, count)| count > 0).collect()
}

/// A new header with a Linux entry over the free chunks `first` to
/// `first + chunks - 1`, and that entry. Nothing else changes: the entry is
/// appended, its virtual range follows every other partition's, and the
/// chunks are mapped to it in order. The result is parsed again before it
/// is returned.
pub fn allocate_free(primary: &[u8], backup: &[u8], linux_uuid: &str, first: u64, chunks: u64) -> Result<(Vec<u8>, Partition)> {
    allocate(primary, backup, LINUX_TYPE, "Linux", linux_uuid, first, chunks)
}

/// [`allocate_free`] for an entry of any kind: `kind` is its type and
/// `name` its name (at most 36 UTF-16 units).
pub fn allocate(primary: &[u8], backup: &[u8], kind: &str, name: &str, linux_uuid: &str, first: u64, chunks: u64) -> Result<(Vec<u8>, Partition)> {
    let before = parse(primary, backup, None)?;
    let count = before.partitions.len();
    let slot = DESCRIPTORS + count * DESCRIPTOR;
    if count == MOST_PARTITIONS || primary[slot..slot + DESCRIPTOR].iter().any(|b| *b != 0) {
        return Err(Error("No empty LwVM descriptor is available"));
    }
    if !free_space(primary, &before).iter().any(|&(start, length)| start <= first && first + chunks <= start + length) || chunks == 0 {
        return Err(Error("The chosen chunks are not free LwVM space"));
    }
    let identity = uuid_bytes(linux_uuid)?;
    let text = uuid_text(&identity);
    if identity.iter().all(|b| *b == 0) || before.partitions.iter().any(|p| p.partuuid == text) {
        return Err(Error("Linux partition identity is zero or repeated"));
    }
    let begin = virtual_room(&before).0;
    let end = begin + chunks * before.chunk_bytes;
    let mut header = primary.to_vec();
    header[0x28..0x2c].copy_from_slice(&(count as u32 + 1).to_le_bytes());
    let mut descriptor = [0u8; DESCRIPTOR];
    descriptor[..16].copy_from_slice(&uuid_bytes(kind)?);
    descriptor[16..32].copy_from_slice(&identity);
    descriptor[32..40].copy_from_slice(&begin.to_le_bytes());
    descriptor[40..48].copy_from_slice(&end.to_le_bytes());
    if name.encode_utf16().count() > 36 {
        return Err(Error("an LwVM partition name is at most 36 characters"));
    }
    for (i, unit) in name.encode_utf16().enumerate() {
        descriptor[56 + i * 2..58 + i * 2].copy_from_slice(&unit.to_le_bytes());
    }
    header[slot..slot + DESCRIPTOR].copy_from_slice(&descriptor);
    for logical in 0..chunks {
        let at = MAP + (first + logical) as usize * 2;
        header[at..at + 2].copy_from_slice(&((count as u16) << 12 | logical as u16).to_le_bytes());
    }
    let sum = checksum(&header);
    header[0x2c..0x30].copy_from_slice(&sum.to_le_bytes());
    let after = parse(&header, &header, Some(before.media_bytes))?;
    let made = after.partitions.into_iter().find(|p| p.partuuid == text).ok_or(Error("LwVM partition identity was not found"))?;
    Ok((header, made))
}

/// Plan an XBOOTLDR partition in whole chunks taken from the physical tail of
/// the final LwVM entry. The source must be one contiguous, unencrypted Linux
/// entry. Its identity, start, partial final chunk and every leading chunk stay
/// with `root`. The next descriptor must be entirely zero. No bytes outside
/// the entry count and checksum, source end, destination descriptor and moved
/// allocation words may change.
///
/// `boot_bytes` must be a nonzero whole number of LwVM chunks.
/// `minimum_root_bytes` is the smallest root the caller can use and must be
/// aligned to an LwVM header block. The returned bytes remain an in-memory
/// plan; this function performs no I/O.
pub fn split_linux_tail(
    primary: &[u8],
    backup: &[u8],
    number: usize,
    boot_partuuid: &str,
    boot_bytes: u64,
    minimum_root_bytes: u64,
) -> Result<TailSplit> {
    let before = parse(primary, backup, None)?;
    let count = before.partitions.len();
    let index = number
        .checked_sub(1)
        .ok_or(Error("LwVM Linux partition number is invalid"))?;
    let source = before
        .partitions
        .get(index)
        .ok_or(Error("LwVM Linux partition was not found"))?;
    if index.checked_add(1) != Some(count)
        || source.end
            != before
                .partitions
                .iter()
                .map(|part| part.end)
                .max()
                .unwrap_or(0)
    {
        return Err(Error("only the final LwVM Linux entry can be split"));
    }
    if source.kind != LINUX_TYPE || source.attributes != 0 || source.extents.len() != 1 {
        return Err(Error(
            "the LwVM entry to split is not contiguous, unencrypted Linux space",
        ));
    }
    if before
        .partitions
        .iter()
        .any(|partition| partition.end > virtual_end(&before))
    {
        return Err(Error("an LwVM partition exceeds iOS's virtual range"));
    }
    if count >= MOST_PARTITIONS {
        return Err(Error("the LwVM header has no destination entry"));
    }
    let slot = DESCRIPTORS
        .checked_add(
            count
                .checked_mul(DESCRIPTOR)
                .ok_or(Error("LwVM descriptor offset overflow"))?,
        )
        .ok_or(Error("LwVM descriptor offset overflow"))?;
    let slot_end = slot
        .checked_add(DESCRIPTOR)
        .ok_or(Error("LwVM descriptor offset overflow"))?;
    if slot_end > primary.len() || primary[slot..slot_end].iter().any(|byte| *byte != 0) {
        return Err(Error("the LwVM destination descriptor is not zero"));
    }

    let chunk = before.chunk_bytes;
    if boot_bytes == 0 || !boot_bytes.is_multiple_of(chunk) {
        return Err(Error(
            "the XBOOTLDR size is not aligned to whole LwVM chunks",
        ));
    }
    if minimum_root_bytes == 0 || !minimum_root_bytes.is_multiple_of(HEADER_BYTES as u64) {
        return Err(Error("the minimum root size is not LwVM-block aligned"));
    }
    let root_bytes = source
        .bytes
        .checked_sub(boot_bytes)
        .ok_or(Error("the LwVM Linux tail is larger than its source"))?;
    if root_bytes < minimum_root_bytes {
        return Err(Error(
            "splitting the LwVM Linux tail leaves too little root space",
        ));
    }
    let total_chunks = source
        .bytes
        .checked_add(chunk - 1)
        .ok_or(Error("LwVM chunk count overflow"))?
        / chunk;
    let root_chunks = root_bytes
        .checked_add(chunk - 1)
        .ok_or(Error("LwVM chunk count overflow"))?
        / chunk;
    let tail_chunks = boot_bytes / chunk;
    if root_chunks.checked_add(tail_chunks) != Some(total_chunks) {
        return Err(Error(
            "the XBOOTLDR tail does not preserve the root's partial chunk",
        ));
    }
    let split = source
        .begin
        .checked_add(root_bytes)
        .ok_or(Error("LwVM partition range overflow"))?;
    if split <= source.begin || split.checked_add(boot_bytes) != Some(source.end) {
        return Err(Error(
            "the split LwVM virtual ranges do not cover their source",
        ));
    }

    let extent = &source.extents[0];
    if extent.logical != 0 || extent.bytes != source.bytes || !extent.physical.is_multiple_of(chunk)
    {
        return Err(Error(
            "the LwVM Linux entry is not a whole contiguous mapping",
        ));
    }
    let first_chunk = extent.physical / chunk;
    let tail_first_chunk = first_chunk
        .checked_add(root_chunks)
        .ok_or(Error("LwVM physical chunk overflow"))?;
    let tail_end = tail_first_chunk
        .checked_add(tail_chunks)
        .ok_or(Error("LwVM physical chunk overflow"))?;
    if tail_end > before.media_bytes / chunk || tail_end > MAP_WORDS as u64 {
        return Err(Error("the LwVM Linux tail exceeds the allocation map"));
    }
    for logical in 0..tail_chunks {
        let physical = tail_first_chunk
            .checked_add(logical)
            .ok_or(Error("LwVM physical chunk overflow"))?;
        let physical =
            usize::try_from(physical).map_err(|_| Error("LwVM physical chunk overflow"))?;
        let expected_logical = root_chunks
            .checked_add(logical)
            .ok_or(Error("LwVM logical chunk overflow"))?;
        if expected_logical > 0xfff
            || word(primary, physical) != ((index as u16) << 12 | expected_logical as u16)
        {
            return Err(Error(
                "the LwVM Linux tail is not owned contiguously by its source",
            ));
        }
    }

    let identity = uuid_bytes(boot_partuuid)?;
    let boot_uuid = uuid_text(&identity);
    if identity.iter().all(|byte| *byte == 0)
        || before
            .partitions
            .iter()
            .any(|part| part.partuuid == boot_uuid)
    {
        return Err(Error("LwVM partition identity is zero or repeated"));
    }
    let boot_kind = uuid_bytes(XBOOTLDR_TYPE)?;

    let mut header = primary.to_vec();
    let new_count = u32::try_from(
        count
            .checked_add(1)
            .ok_or(Error("LwVM descriptor count overflow"))?,
    )
    .map_err(|_| Error("LwVM descriptor count overflow"))?;
    header[0x28..0x2c].copy_from_slice(&new_count.to_le_bytes());
    let root_end = DESCRIPTORS
        .checked_add(
            index
                .checked_mul(DESCRIPTOR)
                .ok_or(Error("LwVM descriptor offset overflow"))?,
        )
        .and_then(|at| at.checked_add(40))
        .ok_or(Error("LwVM descriptor offset overflow"))?;
    header[root_end..root_end + 8].copy_from_slice(&split.to_le_bytes());

    let mut descriptor = [0u8; DESCRIPTOR];
    descriptor[..16].copy_from_slice(&boot_kind);
    descriptor[16..32].copy_from_slice(&identity);
    descriptor[32..40].copy_from_slice(&split.to_le_bytes());
    descriptor[40..48].copy_from_slice(&source.end.to_le_bytes());
    for (offset, unit) in "Boot".encode_utf16().enumerate() {
        descriptor[56 + offset * 2..58 + offset * 2].copy_from_slice(&unit.to_le_bytes());
    }
    header[slot..slot_end].copy_from_slice(&descriptor);

    let map_first =
        usize::try_from(tail_first_chunk).map_err(|_| Error("LwVM physical chunk overflow"))?;
    let map_last = usize::try_from(tail_end).map_err(|_| Error("LwVM physical chunk overflow"))?;
    for logical in 0..tail_chunks {
        let physical = usize::try_from(tail_first_chunk + logical)
            .map_err(|_| Error("LwVM physical chunk overflow"))?;
        let at = MAP
            .checked_add(
                physical
                    .checked_mul(2)
                    .ok_or(Error("LwVM map offset overflow"))?,
            )
            .ok_or(Error("LwVM map offset overflow"))?;
        header[at..at + 2].copy_from_slice(&((count as u16) << 12 | logical as u16).to_le_bytes());
    }
    let sum = checksum(&header);
    header[0x2c..0x30].copy_from_slice(&sum.to_le_bytes());

    let map_start = MAP + map_first * 2;
    let map_end = MAP + map_last * 2;
    for (at, (old, new)) in primary.iter().zip(&header).enumerate() {
        let allowed = (0x28..0x30).contains(&at)
            || (root_end..root_end + 8).contains(&at)
            || (slot..slot_end).contains(&at)
            || (map_start..map_end).contains(&at);
        if old != new && !allowed {
            return Err(Error(
                "splitting the LwVM Linux tail changed unrelated bytes",
            ));
        }
    }

    let after = parse(&header, &header, Some(before.media_bytes))?;
    if after.partitions.len() != count + 1
        || after.partitions[..index] != before.partitions[..index]
    {
        return Err(Error(
            "splitting the LwVM Linux tail changed another partition",
        ));
    }
    let root = after.partitions[index].clone();
    let boot = after.partitions[count].clone();
    if root.number != source.number
        || root.kind != source.kind
        || root.partuuid != source.partuuid
        || root.begin != source.begin
        || root.end != split
        || root.bytes != root_bytes
        || root.attributes != source.attributes
        || root.name != source.name
        || root.extents.len() != 1
        || root.extents[0].logical != 0
        || root.extents[0].physical != extent.physical
        || root.extents[0].bytes != root_bytes
        || boot.number != count + 1
        || boot.kind != XBOOTLDR_TYPE
        || boot.partuuid != boot_uuid
        || boot.begin != split
        || boot.end != source.end
        || boot.bytes != boot_bytes
        || boot.attributes != 0
        || boot.name != "Boot"
        || boot.extents.len() != 1
        || boot.extents[0].logical != 0
        || boot.extents[0].physical != tail_first_chunk * chunk
        || boot.extents[0].bytes != boot_bytes
    {
        return Err(Error(
            "the split LwVM entries differ from their planned geometry",
        ));
    }
    Ok(TailSplit {
        header,
        source: source.clone(),
        root,
        boot,
        tail_first_chunk,
        tail_chunks,
    })
}
