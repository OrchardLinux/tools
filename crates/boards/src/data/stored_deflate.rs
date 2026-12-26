//! Random access to a DEFLATE-compressed archive member whose data could
//! not be compressed, without inflating it. Ported from orchard's
//! `sparse_deflate.py`.
//!
//! The iOS 8 and 9 restore images of the 32-bit boards hold their root
//! filesystem image as a deflated ZIP member. The image is encrypted, so
//! after a short compressed start the encoder gave up and wrote stored
//! blocks: the image's own bytes, with a five-byte header before each block.
//! Reading at an offset needs only those headers. They are followed one by
//! one, each from the length the one before it gives; guesses of where the
//! next ones are only decide which bytes are fetched ahead, several ranges
//! per request. Any other layout is refused: nothing here inflates or
//! downloads the whole member.
use orchard_cache::source::Source;
use orchard_cache::{Code, Error, Result};
use std::collections::HashMap;
use std::sync::Arc;

/// The compressed start may be this long, and decode to this much.
const MAX_PREFIX: u64 = 1 << 20;
const MAX_PREFIX_DECODED: usize = 16 << 20;
/// A stored block's header: its type bits in one byte, then its length and
/// the length's complement.
const HEADER: usize = 5;
/// Windows fetched ahead in one batch, and how far around the place a
/// header is expected each reaches: more the further ahead it is.
const WINDOWS: u64 = 128;
const RADIUS: u64 = 24;
const RADIUS_GROWTH: u64 = 5;
/// Blocks whose lengths say where the next ones are expected.
const RECENT: usize = 256;

fn bad(what: &'static str) -> Error {
    Error::new(Code::Format, what)
}

/// The compressed stream read bit by bit, a small buffer at a time.
struct Bits<'a, S> {
    source: &'a mut S,
    bit: u64,
    base: u64,
    buffer: Vec<u8>,
}

impl<S: Source> Bits<'_, S> {
    fn get(&mut self, count: u32) -> Result<u32> {
        let mut value = 0;
        for i in 0..count {
            let at = self.bit / 8;
            if at >= MAX_PREFIX {
                return Err(bad("compressed start of the member is longer than 1 MiB"));
            }
            if at < self.base || at >= self.base + self.buffer.len() as u64 {
                let len = (self.source.size().saturating_sub(at)).min(64 << 10) as usize;
                if len == 0 {
                    return Err(bad("compressed member ends early"));
                }
                self.buffer = self.source.read_at(at, len)?;
                self.base = at;
            }
            let byte = self.buffer[(at - self.base) as usize];
            value |= u32::from((byte >> (self.bit % 8)) & 1) << i;
            self.bit += 1;
        }
        Ok(value)
    }
}

/// A Huffman code: symbols by (length, code as read, first bit lowest).
struct Huffman(HashMap<(u32, u32), u16>);

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Huffman> {
        let mut counts = [0u32; 16];
        for &n in lengths {
            counts[usize::from(n)] += 1;
        }
        counts[0] = 0;
        let mut next = [0u32; 16];
        let mut code = 0u32;
        for n in 1..16 {
            code = (code + counts[n - 1]) << 1;
            if code + counts[n] > 1 << n {
                return Err(bad("oversubscribed DEFLATE Huffman code"));
            }
            next[n] = code;
        }
        let mut table = HashMap::new();
        for (symbol, &n) in lengths.iter().enumerate() {
            let n = u32::from(n);
            if n != 0 {
                let code = next[n as usize];
                next[n as usize] += 1;
                table.insert((n, code.reverse_bits() >> (32 - n)), symbol as u16);
            }
        }
        Ok(Huffman(table))
    }

    fn decode<S: Source>(&self, bits: &mut Bits<S>) -> Result<u16> {
        let mut code = 0;
        for n in 1..16 {
            code |= bits.get(1)? << (n - 1);
            if let Some(&symbol) = self.0.get(&(n, code)) {
                return Ok(symbol);
            }
        }
        Err(bad("invalid DEFLATE Huffman code"))
    }
}

/// Where the first stored block's header byte is, and whether that block is
/// the last. The compressed blocks before it are walked, not decoded.
fn first_stored<S: Source>(source: &mut S) -> Result<(u64, bool)> {
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let mut bits = Bits {
        source,
        bit: 0,
        base: 0,
        buffer: Vec::new(),
    };
    loop {
        let last = bits.get(1)? == 1;
        let (literal, distance) = match bits.get(2)? {
            0 => return Ok((bits.bit.div_ceil(8) - 1, last)),
            1 => {
                let mut lengths = vec![8u8; 144];
                lengths.extend([9; 112]);
                lengths.extend([7; 24]);
                lengths.extend([8; 8]);
                (Huffman::new(&lengths)?, Huffman::new(&[5; 32])?)
            }
            2 => {
                let literals = bits.get(5)? as usize + 257;
                let distances = bits.get(5)? as usize + 1;
                let codes = bits.get(4)? as usize + 4;
                if literals > 286 {
                    return Err(bad("invalid DEFLATE literal count"));
                }
                let mut lengths = [0u8; 19];
                for &slot in &ORDER[..codes] {
                    lengths[slot] = bits.get(3)? as u8;
                }
                let code = Huffman::new(&lengths)?;
                let mut lengths: Vec<u8> = Vec::with_capacity(literals + distances);
                while lengths.len() < literals + distances {
                    let (value, repeat) = match code.decode(&mut bits)? {
                        symbol @ 0..=15 => (symbol as u8, 1),
                        16 => {
                            let previous = *lengths
                                .last()
                                .ok_or_else(|| bad("DEFLATE repeat without a predecessor"))?;
                            (previous, bits.get(2)? + 3)
                        }
                        17 => (0, bits.get(3)? + 3),
                        _ => (0, bits.get(7)? + 11),
                    };
                    lengths.extend(std::iter::repeat_n(value, repeat as usize));
                }
                if lengths.len() != literals + distances || lengths[256] == 0 {
                    return Err(bad("invalid DEFLATE code lengths"));
                }
                (
                    Huffman::new(&lengths[..literals])?,
                    Huffman::new(&lengths[literals..])?,
                )
            }
            _ => return Err(bad("reserved DEFLATE block type")),
        };
        loop {
            let symbol = u32::from(literal.decode(&mut bits)?);
            if symbol == 256 {
                break;
            }
            if symbol > 256 {
                if symbol > 285 {
                    return Err(bad("invalid DEFLATE length code"));
                }
                if (265..285).contains(&symbol) {
                    bits.get((symbol - 261) / 4)?;
                }
                let distance = u32::from(distance.decode(&mut bits)?);
                if distance > 29 {
                    return Err(bad("invalid DEFLATE distance code"));
                }
                if distance >= 4 {
                    bits.get(distance / 2 - 1)?;
                }
            }
        }
        if last {
            return Err(bad(
                "the member is compressed throughout, so it can't be read in parts",
            ));
        }
    }
}

/// Follows stored block headers, each from the length the one before gives.
struct Walker<'a, S: ?Sized> {
    source: &'a mut S,
    /// Where the next block's header is.
    next: u64,
    /// Header to header distances of the blocks seen last.
    recent: Vec<u64>,
    /// Bytes fetched ahead around where headers are expected, by offset.
    windows: Vec<(u64, Vec<u8>)>,
    finished: bool,
}

impl<S: Source + ?Sized> Walker<'_, S> {
    /// The header at `self.next`: from the bytes fetched ahead, else by a
    /// new batch around where the next headers are expected.
    fn header(&mut self) -> Result<Vec<u8>> {
        let after = self.windows.partition_point(|w| w.0 <= self.next);
        if let Some((start, data)) = after.checked_sub(1).map(|i| &self.windows[i]) {
            let at = (self.next - start) as usize;
            if at + HEADER <= data.len() {
                return Ok(data[at..at + HEADER].to_vec());
            }
        }
        let size = self.source.size();
        if self.next + HEADER as u64 > size {
            return Err(bad("compressed member ends early"));
        }
        // The usual distance is the middle of the lengths seen last, so a
        // short or long outlier among them doesn't count; the windows are
        // placed by the mean of the lengths near it, which is finer than
        // any one of them.
        let mut sorted = self.recent.clone();
        sorted.sort_unstable();
        let mut ranges = vec![(self.next, HEADER)];
        if let Some(&middle) = sorted.get(sorted.len() / 2) {
            let near: Vec<u64> = sorted
                .iter()
                .copied()
                .filter(|s| s.abs_diff(middle) <= 64)
                .collect();
            let (sum, count) = (near.iter().sum::<u64>(), near.len() as u64);
            let mut previous_end = self.next + HEADER as u64;
            for i in 1..WINDOWS {
                let radius = RADIUS + RADIUS_GROWTH * i.isqrt();
                let middle = self.next + (i * sum + count / 2) / count;
                let start = previous_end.max(middle.saturating_sub(radius));
                let end = size.min(middle + radius + HEADER as u64);
                if start + HEADER as u64 > end {
                    break;
                }
                ranges.push((start, (end - start) as usize));
                previous_end = end;
            }
        }
        let data = self.source.read_ranges(&ranges)?;
        self.windows = ranges.iter().map(|r| r.0).zip(data).collect();
        Ok(self.windows[0].1.clone())
    }

    /// Adds blocks (where their bytes are, how many) until the next header
    /// is at or past `until`, `count` blocks were added, or the last block
    /// was.
    fn walk(&mut self, until: u64, count: usize, blocks: &mut Vec<(u64, u64)>) -> Result<()> {
        let stop = blocks.len().saturating_add(count);
        while !self.finished && self.next < until && blocks.len() < stop {
            let raw = self.header()?;
            let length = u64::from(stored_header(&raw).ok_or_else(|| {
                bad("the member has compressed blocks after its stored ones, so it can't be read in parts")
            })?);
            let data = self.next + HEADER as u64;
            if data + length > self.source.size() {
                return Err(bad("stored DEFLATE block reaches past the member"));
            }
            blocks.push((data, length));
            if self.recent.len() == RECENT {
                self.recent.remove(0);
            }
            self.recent.push(length + HEADER as u64);
            self.next = data + length;
            self.finished = raw[0] & 1 == 1;
        }
        Ok(())
    }
}

/// The length a stored block's header gives, if these five bytes are one.
fn stored_header(raw: &[u8]) -> Option<u16> {
    let length = u16::from_le_bytes([raw[1], raw[2]]);
    (raw[0] & 6 == 0 && length == !u16::from_le_bytes([raw[3], raw[4]])).then_some(length)
}

/// The first place at or after `from` that looks like a stored block's
/// header followed by another one: where a walk can start in the middle of
/// the member. Whether it really is a header shows when the walk before it
/// arrives there.
fn find_header<S: Source + ?Sized>(source: &mut S, from: u64, stride: u64) -> Result<u64> {
    let len = (3 * stride + 64).min(source.size() - from) as usize;
    let raw = source.read_at(from, len)?;
    (0..len.saturating_sub(2 * HEADER))
        .find(|&i| {
            raw[i] == 0
                && stored_header(&raw[i..i + HEADER]).is_some_and(|length| {
                    let next = i + HEADER + usize::from(length);
                    length != 0
                        && raw
                            .get(next..next + HEADER)
                            .is_some_and(|h| stored_header(h).is_some())
                })
        })
        .map(|i| from + i as u64)
        .ok_or_else(|| bad("no stored DEFLATE block where one was expected"))
}

/// Where a member's decoded bytes are in its compressed ones. Finding this
/// out is what takes time, so it is kept for the next reader of the member.
#[derive(Debug)]
pub struct Index {
    /// What the compressed start decodes to.
    prefix: Vec<u8>,
    /// Decoded offset of each stored block, and where its bytes are in the
    /// source.
    starts: Vec<u64>,
    blocks: Vec<(u64, u64)>,
}

/// A deflated member read as the bytes it decodes to.
pub struct StoredDeflate<S> {
    source: S,
    size: u64,
    index: Arc<Index>,
}

/// How a member's block headers are followed.
#[derive(Clone, Copy)]
pub struct Plan {
    /// Parts followed side by side, where the source can be read by
    /// several threads.
    pub parts: usize,
    /// No part is shorter than this many compressed bytes.
    pub part_bytes: u64,
}

impl Default for Plan {
    fn default() -> Plan {
        Plan {
            parts: 16,
            part_bytes: 16 << 20,
        }
    }
}

impl<S: Source> StoredDeflate<S> {
    /// `source` is the member's compressed bytes, `size` what they decode
    /// to. Finds every block: a disk image's map is at its end.
    pub fn open(source: S, size: u64) -> Result<StoredDeflate<S>> {
        StoredDeflate::open_with(source, size, Plan::default())
    }

    pub fn open_with(mut source: S, size: u64, plan: Plan) -> Result<StoredDeflate<S>> {
        let (at, last) = first_stored(&mut source)?;
        // The first stored header's type bits can share a byte with the end
        // of the block before; `first_stored` read them. The lengths follow
        // on the next byte boundary.
        let lengths = source.read_at(at + 1, 4)?;
        let length = u16::from_le_bytes([lengths[0], lengths[1]]);
        if length != !u16::from_le_bytes([lengths[2], lengths[3]]) {
            return Err(bad("invalid first stored DEFLATE block"));
        }
        let compressed = source.read_at(0, at as usize + HEADER)?;
        let mut prefix = Vec::with_capacity(MAX_PREFIX_DECODED + 1);
        flate2::Decompress::new(false)
            .decompress_vec(&compressed, &mut prefix, flate2::FlushDecompress::Sync)
            .map_err(|_| bad("compressed start of the member is damaged"))?;
        if prefix.len() > MAX_PREFIX_DECODED {
            return Err(bad("compressed start of the member decodes to over 16 MiB"));
        }
        let first = (at + HEADER as u64, u64::from(length));
        if first.0 + first.1 > source.size() {
            return Err(bad("stored DEFLATE block reaches past the member"));
        }
        let found = match side_by_side(&mut source, first, last, plan) {
            Err(e) if e.code == Code::Format => in_order(&mut source, first, last)?,
            other => other?,
        };
        let mut end = prefix.len() as u64;
        let (mut starts, mut blocks) = (Vec::new(), Vec::new());
        for (data, length) in found {
            if length != 0 {
                starts.push(end);
                blocks.push((data, length));
            }
            end += length;
        }
        if end != size {
            return Err(bad("member does not decode to its recorded size"));
        }
        Ok(StoredDeflate {
            source,
            size,
            index: Arc::new(Index {
                prefix,
                starts,
                blocks,
            }),
        })
    }

    /// The member again, with what an earlier reader of it found.
    pub fn reopen(source: S, size: u64, index: Arc<Index>) -> StoredDeflate<S> {
        StoredDeflate {
            source,
            size,
            index,
        }
    }

    pub fn index(&self) -> Arc<Index> {
        self.index.clone()
    }
}

fn walker<S: Source + ?Sized>(source: &mut S, first: (u64, u64), last: bool) -> Walker<'_, S> {
    Walker {
        source,
        next: first.0 + first.1,
        recent: vec![first.1 + HEADER as u64],
        windows: Vec::new(),
        finished: last,
    }
}

/// Every block after `first`, which the caller read: one walk to the end.
fn in_order<S: Source + ?Sized>(
    source: &mut S,
    first: (u64, u64),
    last: bool,
) -> Result<Vec<(u64, u64)>> {
    let size = source.size();
    let mut blocks = vec![first];
    let mut walker = walker(source, first, last);
    walker.walk(u64::MAX, usize::MAX, &mut blocks)?;
    if walker.next != size {
        return Err(bad("member does not decode to its recorded size"));
    }
    Ok(blocks)
}

/// The same, in parts followed at the same time. Each later part starts at
/// what looks like a header; it counts only once the part before it has
/// walked exactly to it, so the result is the one walk's. A layout this
/// can't follow is a format error, and the caller walks in order.
fn side_by_side<S: Source + ?Sized>(
    source: &mut S,
    first: (u64, u64),
    last: bool,
    plan: Plan,
) -> Result<Vec<(u64, u64)>> {
    let size = source.size();
    let mut blocks = vec![first];
    let mut walker = walker(source, first, last);
    // Enough blocks to know their usual length.
    walker.walk(u64::MAX, 32, &mut blocks)?;
    let begin = walker.next;
    let parts = (plan.parts as u64).min((size - begin) / plan.part_bytes.max(1));
    let forks: Vec<_> = (1..parts).map_while(|_| walker.source.fork()).collect();
    if walker.finished || forks.is_empty() {
        return Err(bad("member is read in order"));
    }
    let mut strides = walker.recent.clone();
    strides.sort_unstable();
    let stride = strides[strides.len() / 2];
    let parts = forks.len() as u64 + 1;
    let edge = |i: u64| begin + (size - begin) / parts * i;
    type Part = Result<(u64, Vec<(u64, u64)>, u64, bool)>;
    let (head, tails): (Result<()>, Vec<Part>) = std::thread::scope(|scope| {
        let handles: Vec<_> = forks
            .into_iter()
            .zip(1u64..)
            .map(|(mut fork, i)| {
                let until = if i + 1 == parts {
                    u64::MAX
                } else {
                    edge(i + 1)
                };
                scope.spawn(move || -> Part {
                    let start = find_header(&mut fork, edge(i), stride)?;
                    let mut walker = Walker {
                        source: &mut *fork,
                        next: start,
                        recent: vec![stride],
                        windows: Vec::new(),
                        finished: false,
                    };
                    let mut blocks = Vec::new();
                    walker.walk(until, usize::MAX, &mut blocks)?;
                    Ok((start, blocks, walker.next, walker.finished))
                })
            })
            .collect();
        let head = walker.walk(edge(1), usize::MAX, &mut blocks);
        let tails = handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(bad("reading the member stopped")))
            })
            .collect();
        (head, tails)
    });
    head?;
    let (mut next, mut finished) = (walker.next, walker.finished);
    for part in tails {
        let (start, more, end, last) = part?;
        if finished || start != next {
            return Err(bad("parts of the member do not meet"));
        }
        blocks.extend(more);
        (next, finished) = (end, last);
    }
    if !finished || next != size {
        return Err(bad("member does not decode to its recorded size"));
    }
    Ok(blocks)
}

impl<S: Source> Source for StoredDeflate<S> {
    fn size(&self) -> u64 {
        self.size
    }

    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let Index {
            prefix,
            starts,
            blocks,
        } = &*self.index;
        let stop = offset + len as u64;
        let mut out = Vec::with_capacity(len);
        let mut at = offset;
        if at < prefix.len() as u64 {
            let end = stop.min(prefix.len() as u64);
            out.extend_from_slice(&prefix[at as usize..end as usize]);
            at = end;
        }
        if at == stop {
            return Ok(out);
        }
        // One read from the first byte wanted to the last, block headers in
        // between included: they are five bytes in tens of thousands.
        let first = starts.partition_point(|&s| s <= at) - 1;
        let last = starts.partition_point(|&s| s < stop) - 1;
        let from = blocks[first].0 + (at - starts[first]);
        let to = blocks[last].0 + (stop - starts[last]);
        let raw = self.source.read_at(from, (to - from) as usize)?;
        for &(data, length) in &blocks[first..=last] {
            let begin = data.max(from);
            let end = (data + length).min(to);
            out.extend_from_slice(&raw[(begin - from) as usize..(end - from) as usize]);
        }
        Ok(out)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A raw DEFLATE stream as a ZIP encoder writes an image that starts
    /// compressible and goes on incompressible: `start` compressed, then
    /// `rest` in stored blocks of the given lengths.
    pub(crate) fn deflate(start: &[u8], rest: &[u8], lengths: &[usize]) -> Vec<u8> {
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(start).unwrap();
        // A sync flush ends the compressed block and adds an empty stored one.
        encoder.flush().unwrap();
        let mut out = encoder.get_ref().clone();
        let mut at = 0;
        for (i, &length) in lengths.iter().enumerate() {
            out.push(u8::from(i == lengths.len() - 1));
            out.extend((length as u16).to_le_bytes());
            out.extend((!(length as u16)).to_le_bytes());
            out.extend(&rest[at..at + length]);
            at += length;
        }
        assert_eq!(at, rest.len());
        out
    }

    /// Bytes that don't repeat, standing in for encrypted data.
    pub(crate) fn noise(len: usize) -> Vec<u8> {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 32) as u8
            })
            .collect()
    }

    /// Counts requests and the bytes they fetch, over all its forks.
    #[derive(Clone)]
    struct Counted {
        data: Arc<Vec<u8>>,
        requests: Arc<AtomicUsize>,
        bytes: Arc<AtomicUsize>,
        forks: bool,
    }

    impl Counted {
        fn new(data: Vec<u8>, forks: bool) -> Counted {
            Counted {
                data: Arc::new(data),
                requests: Arc::default(),
                bytes: Arc::default(),
                forks,
            }
        }
    }

    impl Source for Counted {
        fn size(&self) -> u64 {
            self.data.len() as u64
        }
        fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
            self.requests.fetch_add(1, Ordering::Relaxed);
            self.bytes.fetch_add(len, Ordering::Relaxed);
            Ok(self.data[offset as usize..offset as usize + len].to_vec())
        }
        fn read_ranges(&mut self, ranges: &[(u64, usize)]) -> Result<Vec<Vec<u8>>> {
            self.requests.fetch_add(1, Ordering::Relaxed);
            Ok(ranges
                .iter()
                .map(|&(offset, len)| {
                    self.bytes.fetch_add(len, Ordering::Relaxed);
                    self.data[offset as usize..offset as usize + len].to_vec()
                })
                .collect())
        }
        fn fork(&self) -> Option<Box<dyn Source + Send>> {
            self.forks
                .then(|| Box::new(self.clone()) as Box<dyn Source + Send>)
        }
    }

    fn sample() -> (Vec<u8>, Vec<u8>) {
        let start: Vec<u8> = b"encrcdsa header "
            .iter()
            .cycle()
            .take(5000)
            .copied()
            .collect();
        let rest = noise(3_000_000);
        // Mostly one length, with a short and a long block among them, as
        // real members have.
        let mut lengths = vec![16383; 100];
        lengths[40] = 9;
        lengths[70] = 40000;
        let used: usize = lengths.iter().sum();
        lengths.extend(vec![16383; (rest.len() - used) / 16383]);
        let used: usize = lengths.iter().sum();
        lengths.push(rest.len() - used);
        let packed = deflate(&start, &rest, &lengths);
        let mut plain = start;
        plain.extend(rest);
        (packed, plain)
    }

    #[test]
    fn reads_anywhere_without_inflating() {
        let (packed, plain) = sample();
        let mut member = StoredDeflate::open(packed, plain.len() as u64).unwrap();
        for (offset, len) in [
            (0, 16),
            (4990, 20),
            (5000, 1),
            (700_000, 100_000),
            (2_999_990, 10),
        ] {
            assert_eq!(
                member.read_at(offset, len).unwrap(),
                plain[offset as usize..offset as usize + len]
            );
        }
        assert!(member.read_at(plain.len() as u64 - 1, 2).is_err());
    }

    #[test]
    fn fetches_headers_in_batches_and_data_in_one_read() {
        let (packed, plain) = sample();
        let total = packed.len();
        let source = Counted::new(packed, false);
        let mut member = StoredDeflate::open(source.clone(), plain.len() as u64).unwrap();
        // About 180 headers: a few batches, not a request each.
        let opening = source.requests.load(Ordering::Relaxed);
        assert!(opening <= 12, "{opening} requests");
        assert_eq!(
            member.read_at(2_900_000, 50_000).unwrap(),
            plain[2_900_000..2_950_000]
        );
        assert_eq!(source.requests.load(Ordering::Relaxed), opening + 1);
        // A second reader of the member starts from what the first found.
        let again = Counted::new(source.data.to_vec(), false);
        let mut member = StoredDeflate::reopen(again.clone(), plain.len() as u64, member.index());
        assert_eq!(
            member.read_at(100_000, 10).unwrap(),
            plain[100_000..100_010]
        );
        assert_eq!(again.requests.load(Ordering::Relaxed), 1);
        let bytes = source.bytes.load(Ordering::Relaxed);
        assert!(bytes < total / 10, "{bytes} bytes");
    }

    #[test]
    fn parts_followed_side_by_side_give_the_same_blocks() {
        let (packed, plain) = sample();
        let plan = Plan {
            parts: 5,
            part_bytes: 300_000,
        };
        let in_order = StoredDeflate::open(packed.clone(), plain.len() as u64).unwrap();
        let source = Counted::new(packed.clone(), true);
        let mut member = StoredDeflate::open_with(source, plain.len() as u64, plan).unwrap();
        assert_eq!(member.index.blocks, in_order.index.blocks);
        assert_eq!(member.index.starts, in_order.index.starts);
        assert_eq!(member.read_at(0, plain.len()).unwrap(), plain);
        // The parts themselves, without the walk in order to fall back on.
        let mut source = Counted::new(packed, true);
        let (at, last) = first_stored(&mut source).unwrap();
        // The encoder's flush left an empty stored block first.
        let first = (at + HEADER as u64, 0);
        let mut blocks = side_by_side(&mut source, first, last, plan).unwrap();
        blocks.retain(|b| b.1 != 0);
        assert_eq!(blocks, in_order.index.blocks);
    }

    #[test]
    fn bytes_that_look_like_a_header_do_not_mislead_a_part() {
        // A stored block whose own bytes hold what looks like two headers
        // in a row, right where a part starts looking.
        let start = vec![b'a'; 5000];
        let mut rest = noise(2_000_000);
        let mut lengths = vec![16383; rest.len() / 16383];
        lengths.push(rest.len() - 16383 * lengths.len());
        for at in (100..rest.len() - 200).step_by(1000) {
            rest[at..at + 5].copy_from_slice(&[0, 20, 0, !20, 0xff]);
            rest[at + 25..at + 30].copy_from_slice(&[0, 20, 0, !20, 0xff]);
        }
        let packed = deflate(&start, &rest, &lengths);
        let size = (start.len() + rest.len()) as u64;
        let plan = Plan {
            parts: 4,
            part_bytes: 300_000,
        };
        let mut member = StoredDeflate::open_with(Counted::new(packed, true), size, plan).unwrap();
        assert_eq!(member.read_at(5000, rest.len()).unwrap(), rest);
    }

    #[test]
    fn refuses_other_layouts_and_wrong_sizes() {
        let (packed, plain) = sample();
        // Compressed throughout.
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&plain[..5000]).unwrap();
        assert!(StoredDeflate::open(encoder.finish().unwrap(), 5000).is_err());
        // A header whose length and complement disagree.
        let mut damaged = packed.clone();
        let at = damaged.len() - 11051 - 1;
        damaged[at] ^= 1;
        assert!(StoredDeflate::open(damaged, plain.len() as u64).is_err());
        // The directory records another size.
        assert!(StoredDeflate::open(packed, plain.len() as u64 + 1).is_err());
    }
}
