//! Files inside a deflated member of a Samsung firmware archive (the AP
//! package: a tar holding an Android sparse image of the system's ext4).
//!
//! A recipe pins such a file by where it is in the member's decompressed
//! bytes and by the DEFLATE block shortly before it: decoding starts at that
//! block's first bit without the output before it, which only the bytes
//! the file doesn't need depend on. So a few megabytes of the member are
//! read, not the whole of it (2 GB for the Galaxy S5's AP), and the result
//! is checked against the recipe's hash.
//!
//! Finding those places once (`measure`) takes one pass over the member.
use orchard_cache::source::Source;
use orchard_cache::store::sha256;
use orchard_cache::{Code, Context, Error, Result};
use orchard_formats::android_sparse::{self, Kind};
use orchard_formats::ext4::{self, Filesystem};
use orchard_formats::inflate::{self, Block, Sink, Window};
use orchard_formats::tar;
use std::collections::BTreeMap;
use std::io::Read;

/// Compressed bytes per range request while decoding from a pinned block.
const STEP: u64 = 1 << 20;
/// Output between the measuring pass's checkpoints.
const CHECKPOINT: u64 = 16 << 20;
/// How far before a file decoding from a block may start: blocks further
/// back are not tried.
const REACH: u64 = 64 << 20;

/// Where a file is in a deflated member.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    /// The block decoding starts at: its first bit in the member's
    /// compressed bytes, and the decompressed bytes before it.
    pub bit: u64,
    pub out: u64,
    /// The file's bytes: ranges of the member's decompressed bytes
    /// (offset, length), in order.
    pub ranges: Vec<(u64, u64)>,
}

fn format(e: orchard_formats::Error) -> Error {
    Error::new(Code::Format, e.to_string())
}

/// A source's bytes from `at` to `end`, read in ranges as they are needed.
pub struct Ranges<'a, S: Source> {
    source: &'a mut S,
    /// Why the last read failed: the decoder only says that it did.
    pub failure: Option<Error>,
    at: u64,
    end: u64,
    step: u64,
    buffer: Vec<u8>,
    used: usize,
}

impl<'a, S: Source> Ranges<'a, S> {
    pub fn new(source: &'a mut S, at: u64, end: u64, step: u64) -> Ranges<'a, S> {
        Ranges {
            source,
            failure: None,
            at,
            end,
            step,
            buffer: Vec::new(),
            used: 0,
        }
    }
}

impl<S: Source> Read for Ranges<'_, S> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.used == self.buffer.len() {
            if self.at >= self.end {
                return Ok(0);
            }
            let len = self.step.min(self.end - self.at) as usize;
            self.buffer = self.source.read_at(self.at, len).map_err(|e| {
                orchard_cache::note!("reading {len} bytes at {}: {e:?}", self.at);
                std::io::Error::other(e.to_string())
            })?;
            self.at += len as u64;
            self.used = 0;
        }
        let n = buf.len().min(self.buffer.len() - self.used);
        buf[..n].copy_from_slice(&self.buffer[self.used..self.used + n]);
        self.used += n;
        Ok(n)
    }
}

/// Collects the bytes of `ranges` from decoded output, then stops.
struct Pick<'a> {
    ranges: &'a [(u64, u64)],
    out: u64,
    bytes: Vec<u8>,
    unknown: u64,
}

impl Sink for Pick<'_> {
    fn data(&mut self, bytes: &[u8], known: Option<&[bool]>) -> orchard_formats::Result<bool> {
        let start = self.out;
        self.out += bytes.len() as u64;
        for &(at, len) in self.ranges {
            let from = at.max(start);
            let to = (at + len).min(self.out);
            if from < to {
                let (a, b) = ((from - start) as usize, (to - start) as usize);
                self.bytes.extend_from_slice(&bytes[a..b]);
                if let Some(known) = known {
                    self.unknown += known[a..b].iter().filter(|&&k| !k).count() as u64;
                }
            }
        }
        let last = self.ranges.last().map_or(0, |&(at, len)| at + len);
        Ok(self.out < last)
    }
}

/// Decodes a place's file from a member whose compressed bytes are
/// `member` (a slice of the archive): only from its block on, as far as the
/// file reaches. Fails when the file depends on output before the block.
pub fn read(member: &mut impl Source, place: &Place) -> Result<Vec<u8>> {
    let wanted: u64 = place.ranges.iter().map(|r| r.1).sum();
    let sorted = place.ranges.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0);
    if place.ranges.is_empty() || !sorted || place.ranges[0].0 < place.out {
        return Err(Error::new(
            Code::Format,
            "a pinned place's ranges are out of order",
        ));
    }
    let size = member.size();
    let mut input = Ranges::new(member, place.bit / 8, size, STEP);
    let mut pick = Pick {
        ranges: &place.ranges,
        out: place.out,
        bytes: Vec::new(),
        unknown: 0,
    };
    if let Err(e) = inflate::inflate(&mut input, place.bit, place.out, Window::Unknown, &mut pick) {
        return Err(input.failure.take().unwrap_or_else(|| format(e)));
    }
    if pick.bytes.len() as u64 != wanted {
        return Err(Error::new(Code::Format, "the member ends before the file"));
    }
    if pick.unknown != 0 {
        return Err(Error::new(
            Code::Format,
            "the file depends on bytes before its pinned block",
        ));
    }
    Ok(pick.bytes)
}

/// One member of the tar in the deflated member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TarMember {
    pub path: String,
    /// Where its data starts in the decompressed bytes.
    pub offset: u64,
    pub size: u64,
}

/// A run of a sparse image's blocks and where it is.
#[derive(Debug, Clone, Copy)]
struct Run {
    block: u64,
    blocks: u64,
    /// Decompressed offset of a raw run's data; the value of a fill run.
    data: Data,
}

#[derive(Debug, Clone, Copy)]
enum Data {
    At(u64),
    Fill(u32),
    Nothing,
}

/// What one pass over a deflated member learns.
pub struct Pass {
    pub members: Vec<TarMember>,
    /// Every block's start.
    pub blocks: Vec<Block>,
    /// Blocks with the 32 KiB before them, about every [`CHECKPOINT`].
    checkpoints: Vec<(Block, Vec<u8>)>,
    /// The sparse system image's runs.
    runs: Vec<Run>,
    block_size: u64,
    /// The member's decompressed size.
    pub out: u64,
}

impl Pass {
    /// The pass as bytes, to measure again without another pass. It holds
    /// the member's own bytes (its checkpoints' windows): keep it local.
    pub fn save(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut put = |v: u64| out.extend_from_slice(&v.to_le_bytes());
        put(self.out);
        put(self.block_size);
        put(self.members.len() as u64);
        put(self.blocks.len() as u64);
        put(self.checkpoints.len() as u64);
        put(self.runs.len() as u64);
        for m in &self.members {
            put(m.offset);
            put(m.size);
            put(m.path.len() as u64);
        }
        for b in &self.blocks {
            put(b.bit);
            put(b.out);
        }
        for (b, w) in &self.checkpoints {
            put(b.bit);
            put(b.out);
            put(w.len() as u64);
        }
        for r in &self.runs {
            put(r.block);
            put(r.blocks);
            let (kind, v) = match r.data {
                Data::At(at) => (0, at),
                Data::Fill(v) => (1, u64::from(v)),
                Data::Nothing => (2, 0),
            };
            put(kind);
            put(v);
        }
        for m in &self.members {
            out.extend_from_slice(m.path.as_bytes());
        }
        for (_, w) in &self.checkpoints {
            out.extend_from_slice(w);
        }
        out
    }

    pub fn load(bytes: &[u8]) -> Result<Pass> {
        struct Cursor<'b>(&'b [u8], usize);
        impl<'b> Cursor<'b> {
            fn get(&mut self, n: usize) -> Result<&'b [u8]> {
                let b = self
                    .0
                    .get(self.1..self.1 + n)
                    .ok_or_else(|| Error::new(Code::Format, "not a saved pass"))?;
                self.1 += n;
                Ok(b)
            }
            fn word(&mut self) -> Result<u64> {
                Ok(u64::from_le_bytes(
                    self.get(8)?.try_into().expect("8 bytes"),
                ))
            }
        }
        let mut c = Cursor(bytes, 0);
        let out = c.word()?;
        let block_size = c.word()?;
        let counts: Vec<u64> = (0..4).map(|_| c.word()).collect::<Result<_>>()?;
        let mut members = Vec::new();
        let mut name_lens = Vec::new();
        for _ in 0..counts[0] {
            let offset = c.word()?;
            let size = c.word()?;
            name_lens.push(c.word()? as usize);
            members.push(TarMember {
                path: String::new(),
                offset,
                size,
            });
        }
        let mut blocks = Vec::new();
        for _ in 0..counts[1] {
            blocks.push(Block {
                bit: c.word()?,
                out: c.word()?,
            });
        }
        let mut checkpoints = Vec::new();
        let mut window_lens = Vec::new();
        for _ in 0..counts[2] {
            checkpoints.push((
                Block {
                    bit: c.word()?,
                    out: c.word()?,
                },
                Vec::new(),
            ));
            window_lens.push(c.word()? as usize);
        }
        let mut runs = Vec::new();
        for _ in 0..counts[3] {
            let block = c.word()?;
            let blocks = c.word()?;
            let kind = c.word()?;
            let v = c.word()?;
            let data = match kind {
                0 => Data::At(v),
                1 => Data::Fill(v as u32),
                _ => Data::Nothing,
            };
            runs.push(Run {
                block,
                blocks,
                data,
            });
        }
        for (m, n) in members.iter_mut().zip(name_lens) {
            m.path = String::from_utf8_lossy(c.get(n)?).into_owned();
        }
        for ((_, w), n) in checkpoints.iter_mut().zip(window_lens) {
            *w = c.get(n)?.to_vec();
        }
        Ok(Pass {
            members,
            blocks,
            checkpoints,
            runs,
            block_size,
            out,
        })
    }
}

/// Records blocks and checkpoints and hands the output to the parser.
struct Feed<'a> {
    blocks: Vec<Block>,
    checkpoints: Vec<(Block, Vec<u8>)>,
    send: std::sync::mpsc::SyncSender<Vec<u8>>,
    out: u64,
    progress: &'a mut dyn FnMut(u64),
}

impl Sink for Feed<'_> {
    fn data(&mut self, bytes: &[u8], _: Option<&[bool]>) -> orchard_formats::Result<bool> {
        self.out += bytes.len() as u64;
        (self.progress)(self.out);
        // A parser that stopped early (an error) stops the pass.
        Ok(self.send.send(bytes.to_vec()).is_ok())
    }

    fn block(&mut self, block: Block, window: &[u8]) -> orchard_formats::Result<()> {
        let due = self
            .checkpoints
            .last()
            .is_none_or(|(b, _)| block.out >= b.out + CHECKPOINT);
        if due {
            self.checkpoints.push((block, window.to_vec()));
        }
        self.blocks.push(block);
        Ok(())
    }
}

/// The decompressed bytes as they arrive from the decoding thread.
struct Arrivals {
    receive: std::sync::mpsc::Receiver<Vec<u8>>,
    chunk: Vec<u8>,
    used: usize,
    at: u64,
}

impl Read for Arrivals {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.used == self.chunk.len() {
            match self.receive.recv() {
                Ok(chunk) => {
                    self.chunk = chunk;
                    self.used = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let n = buf.len().min(self.chunk.len() - self.used);
        buf[..n].copy_from_slice(&self.chunk[self.used..self.used + n]);
        self.used += n;
        self.at += n as u64;
        Ok(n)
    }
}

impl Arrivals {
    fn exact(&mut self, len: usize) -> Result<Vec<u8>> {
        let mut out = vec![0; len];
        self.read_exact(&mut out)
            .map_err(|_| Error::new(Code::Format, "the member ends early"))?;
        Ok(out)
    }

    fn skip(&mut self, len: u64) -> Result<()> {
        let copied = std::io::copy(&mut self.by_ref().take(len), &mut std::io::sink())?;
        if copied != len {
            return Err(Error::new(Code::Format, "the member ends early"));
        }
        Ok(())
    }
}

/// The tar's members, and the runs of the sparse image named `image`.
fn parse(input: &mut Arrivals, image: &str) -> Result<(Vec<TarMember>, Vec<Run>, u64)> {
    let mut members = Vec::new();
    let mut runs = Vec::new();
    let mut block_size = 0;
    loop {
        let block = input.exact(512)?;
        let Some(header) = tar::header(&block).map_err(format)? else {
            break;
        };
        let offset = input.at;
        members.push(TarMember {
            path: header.path.clone(),
            offset,
            size: header.size,
        });
        // Newer packages leave the filesystem out of the name (the Galaxy S6's).
        if header.path == image || Some(header.path.as_str()) == image.strip_suffix(".ext4") {
            let head = input.exact(android_sparse::HEADER)?;
            let sparse = android_sparse::header(&head).map_err(format)?;
            input.skip(u64::from(sparse.header_size) - android_sparse::HEADER as u64)?;
            block_size = u64::from(sparse.block_size);
            let mut block = 0u64;
            for _ in 0..sparse.chunks {
                let mut head = input.exact(usize::from(sparse.chunk_header_size))?;
                if matches!(u16::from_le_bytes([head[0], head[1]]), 0xcac2 | 0xcac4) {
                    head.extend(input.exact(4)?);
                }
                let chunk = android_sparse::chunk(&sparse, &head).map_err(format)?;
                let data = match chunk.kind {
                    Kind::Raw => Data::At(input.at),
                    Kind::Fill(v) => Data::Fill(v),
                    Kind::DontCare | Kind::Crc => Data::Nothing,
                };
                if chunk.kind != Kind::Crc {
                    runs.push(Run {
                        block,
                        blocks: u64::from(chunk.blocks),
                        data,
                    });
                }
                if chunk.kind == Kind::Raw {
                    input.skip(chunk.data)?;
                }
                block += u64::from(chunk.blocks);
            }
        }
        let end = offset + header.padded();
        input.skip(end - input.at)?;
    }
    // The rest goes by; the decoding thread records its blocks.
    input
        .skip(u64::MAX - input.at)
        .or_else(|_| Ok::<(), Error>(()))?;
    Ok((members, runs, block_size))
}

/// One pass over the deflated member whose compressed bytes `input` gives
/// (from its first byte on): its tar members, every DEFLATE block's start,
/// checkpoints to read it at random, and where the blocks of the sparse
/// image `image` are.
pub fn pass(input: impl Read + Send, image: &str, progress: &mut dyn FnMut(u64)) -> Result<Pass> {
    let (send, receive) = std::sync::mpsc::sync_channel::<Vec<u8>>(16);
    std::thread::scope(|scope| {
        let parser = scope.spawn(move || {
            let mut arrivals = Arrivals {
                receive,
                chunk: Vec::new(),
                used: 0,
                at: 0,
            };
            parse(&mut arrivals, image)
        });
        let mut feed = Feed {
            blocks: Vec::new(),
            checkpoints: Vec::new(),
            send,
            out: 0,
            progress,
        };
        let end = inflate::inflate(input, 0, 0, Window::Empty, &mut feed);
        let Feed {
            blocks,
            checkpoints,
            out,
            send,
            ..
        } = feed;
        drop(send);
        let parsed = parser.join().expect("parser thread");
        let end = end.map_err(format)?;
        let (members, runs, block_size) = parsed?;
        if !end.finished {
            return Err(Error::new(
                Code::Format,
                "the pass stopped before the member's end",
            ));
        }
        Ok(Pass {
            members,
            blocks,
            checkpoints,
            runs,
            block_size,
            out,
        })
    })
}

/// The member's decompressed bytes at random, decoded from the pass's
/// checkpoints.
pub struct Decompressed<'a, S: Source> {
    member: &'a mut S,
    pass: &'a Pass,
    /// The last stretch decoded: its start and bytes.
    cache: Option<(u64, Vec<u8>)>,
}

impl<'a, S: Source> Decompressed<'a, S> {
    pub fn new(member: &'a mut S, pass: &'a Pass) -> Decompressed<'a, S> {
        Decompressed {
            member,
            pass,
            cache: None,
        }
    }

    pub fn read(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        if let Some((start, bytes)) = &self.cache {
            if offset >= *start && offset + len as u64 <= start + bytes.len() as u64 {
                let from = (offset - start) as usize;
                return Ok(bytes[from..from + len].to_vec());
            }
        }
        let i = self
            .pass
            .checkpoints
            .partition_point(|(b, _)| b.out <= offset)
            .checked_sub(1)
            .ok_or_else(|| Error::new(Code::Format, "no checkpoint before the offset"))?;
        let (block, window) = &self.pass.checkpoints[i];
        // Decode the whole stretch to the next checkpoint (or as far as the
        // read reaches), so nearby reads hit the cache.
        let next = self
            .pass
            .checkpoints
            .get(i + 1)
            .map_or(self.pass.out, |(b, _)| b.out);
        let until = next.max(offset + len as u64);
        let ranges = [(block.out, until - block.out)];
        let size = self.member.size();
        let mut input = Ranges::new(self.member, block.bit / 8, size, 4 * STEP);
        let mut pick = Pick {
            ranges: &ranges,
            out: block.out,
            bytes: Vec::new(),
            unknown: 0,
        };
        if let Err(e) = inflate::inflate(
            &mut input,
            block.bit,
            block.out,
            Window::Known(window.clone()),
            &mut pick,
        ) {
            return Err(input.failure.take().unwrap_or_else(|| format(e)));
        }
        if (pick.bytes.len() as u64) < offset + len as u64 - block.out {
            return Err(Error::new(Code::Format, "the member ends early"));
        }
        let from = (offset - block.out) as usize;
        let out = pick.bytes[from..from + len].to_vec();
        self.cache = Some((block.out, pick.bytes));
        Ok(out)
    }
}

/// The sparse image's filesystem bytes, through the decompressed member.
struct Image<'a, 'b, S: Source> {
    member: &'b mut Decompressed<'a, S>,
    /// Why the last read of the member failed.
    failure: Option<Error>,
    runs: &'a [Run],
    block_size: u64,
}

impl<S: Source> ext4::Disk for Image<'_, '_, S> {
    fn read(&mut self, offset: u64, len: usize) -> orchard_formats::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len);
        let mut at = offset;
        let end = offset + len as u64;
        while at < end {
            let block = at / self.block_size;
            let i = self.runs.partition_point(|r| r.block <= block);
            let run = i
                .checked_sub(1)
                .map(|i| self.runs[i])
                .filter(|r| block < r.block + r.blocks)
                .ok_or(orchard_formats::Error("read beyond the sparse image"))?;
            let run_end = (run.block + run.blocks) * self.block_size;
            let n = (run_end.min(end) - at) as usize;
            match run.data {
                Data::At(data) => {
                    let from = data + (at - run.block * self.block_size);
                    out.extend(self.member.read(from, n).map_err(|e| {
                        orchard_cache::note!("reading the member at {from}: {e}");
                        orchard_formats::Error("the member could not be read")
                    })?);
                }
                Data::Fill(v) => {
                    let bytes = v.to_le_bytes();
                    out.extend((0..n).map(|i| bytes[((at as usize) + i) % 4]));
                }
                Data::Nothing => out.extend(std::iter::repeat_n(0, n)),
            }
            at += n as u64;
        }
        Ok(out)
    }
}

/// The names in a directory of the measured member's system image.
pub fn list_dir<S: Source>(member: &mut S, pass: &Pass, path: &str) -> Result<Vec<(String, u64)>> {
    let mut decompressed = Decompressed::new(member, pass);
    let mut image = Image {
        member: &mut decompressed,
        failure: None,
        runs: &pass.runs,
        block_size: pass.block_size,
    };
    let result = (|| {
        let mut fs = Filesystem::open(&mut image)?;
        let (_, dir) = fs.lookup(path)?;
        let mut out = Vec::new();
        for (name, number) in fs.list(&dir)? {
            out.push((name, fs.inode(number)?.size));
        }
        Ok(out)
    })();
    result
        .map_err(|e| image.failure.take().unwrap_or_else(|| format(e)))
        .context(path)
}

/// What measuring found for one file.
#[derive(Debug, Clone)]
pub struct Measured {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub place: Place,
    /// Compressed bytes reading it from its place takes.
    pub compressed: u64,
}

/// A file's place in the system image of a measured member: where its
/// bytes are, and the nearest block before them that decoding without the
/// output before it gets them all right from.
pub fn measure<S: Source>(member: &mut S, pass: &Pass, path: &str) -> Result<Measured> {
    if pass.runs.is_empty() {
        return Err(Error::new(
            Code::NotFound,
            "the member holds no sparse system image",
        ));
    }
    let mut decompressed = Decompressed::new(member, pass);
    let (inode, bytes, ranges) = {
        let mut image = Image {
            member: &mut decompressed,
            failure: None,
            runs: &pass.runs,
            block_size: pass.block_size,
        };
        let result = (|| {
            let mut fs = Filesystem::open(&mut image)?;
            let (_, inode) = fs.lookup(path)?;
            if !inode.is_file() {
                return Err(orchard_formats::Error("not a regular file"));
            }
            let bytes = fs.read(&inode)?;
            let ranges = inode.ranges(fs.superblock.block_size)?;
            Ok((inode, bytes, ranges))
        })();
        result
            .map_err(|e| image.failure.take().unwrap_or_else(|| format(e)))
            .context(path)?
    };
    // Filesystem ranges to the member's decompressed ranges.
    let mut place_ranges: Vec<(u64, u64)> = Vec::new();
    for (mut at, len) in ranges {
        let end = at + len;
        while at < end {
            let block = at / pass.block_size;
            let i = pass.runs.partition_point(|r| r.block <= block) - 1;
            let run = pass.runs[i];
            let Data::At(data) = run.data else {
                return Err(Error::new(Code::Format, "the file is in a fill run").context(path));
            };
            let run_end = (run.block + run.blocks) * pass.block_size;
            let n = run_end.min(end) - at;
            let from = data + (at - run.block * pass.block_size);
            match place_ranges.last_mut() {
                Some(last) if last.0 + last.1 == from => last.1 += n,
                _ => place_ranges.push((from, n)),
            }
            at += n;
        }
    }
    let first = place_ranges[0].0;
    let candidates = &pass.blocks[..pass.blocks.partition_point(|b| b.out <= first)];
    let reach = candidates.partition_point(|b| first - b.out > REACH);
    let candidates = &candidates[reach..];
    let try_block = |member: &mut S, block: &Block| -> Result<(Place, u64)> {
        let place = Place {
            bit: block.bit,
            out: block.out,
            ranges: place_ranges.clone(),
        };
        let mut counting = Counting {
            source: member,
            read: 0,
        };
        let got = read(&mut counting, &place)?;
        if got != bytes {
            return Err(Error::new(
                Code::Format,
                "decoding from a block gave other bytes than the filesystem",
            ));
        }
        Ok((place, counting.read))
    };
    // Starting earlier only makes more of the output known, so the latest
    // block that still gets every byte of the file is found by halving.
    let member = &mut *decompressed.member;
    let (mut lo, mut hi) = (0usize, candidates.len());
    let mut best = None;
    while lo < hi {
        let mid = (lo + hi) / 2;
        match try_block(member, &candidates[mid]) {
            Ok(found) => {
                best = Some(found);
                lo = mid + 1;
            }
            Err(_) => hi = mid,
        }
    }
    let (place, compressed) = best.ok_or_else(|| {
        Error::new(
            Code::NotFound,
            "no block before the file decodes it without the output before it",
        )
        .context(path)
    })?;
    Ok(Measured {
        path: path.to_owned(),
        size: inode.size,
        sha256: sha256(&bytes),
        place,
        compressed,
    })
}

/// A source whose reads are kept in pages, so decoding the same stretch
/// again reads nothing.
pub struct Cached<S: Source> {
    source: S,
    pages: BTreeMap<u64, Vec<u8>>,
    limit: usize,
}

const PAGE: u64 = 1 << 20;

impl<S: Source> Cached<S> {
    /// Keeps at most `limit` pages of 1 MiB.
    pub fn new(source: S, limit: usize) -> Cached<S> {
        Cached {
            source,
            pages: BTreeMap::new(),
            limit,
        }
    }
}

impl<S: Source> Source for Cached<S> {
    fn size(&self) -> u64 {
        self.source.size()
    }

    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let end = offset + len as u64;
        let mut out = Vec::with_capacity(len);
        let mut page = offset / PAGE * PAGE;
        while page < end {
            if !self.pages.contains_key(&page) {
                let n = PAGE.min(self.source.size() - page) as usize;
                let bytes = self.source.read_at(page, n)?;
                if self.pages.len() >= self.limit {
                    // Drop the page furthest from this one.
                    let far = *self
                        .pages
                        .keys()
                        .max_by_key(|&&k| k.abs_diff(page))
                        .expect("pages");
                    self.pages.remove(&far);
                }
                self.pages.insert(page, bytes);
            }
            let bytes = &self.pages[&page];
            let from = offset.max(page) - page;
            let to = end.min(page + bytes.len() as u64) - page;
            out.extend_from_slice(&bytes[from as usize..to as usize]);
            page += PAGE;
        }
        Ok(out)
    }
}

/// A source that counts the bytes read from it.
struct Counting<'a, S: Source> {
    source: &'a mut S,
    read: u64,
}

impl<S: Source> Source for Counting<'_, S> {
    fn size(&self) -> u64 {
        self.source.size()
    }

    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.read += len as u64;
        self.source.read_at(offset, len)
    }
}

/// The members of a tar inside a deflated member, by streaming it: for a
/// small member such as the modem package (CP), which is read whole.
pub fn list(input: impl Read) -> Result<BTreeMap<String, u64>> {
    let mut input = flate2::read::DeflateDecoder::new(input);
    let mut out = BTreeMap::new();
    let mut block = vec![0u8; 512];
    loop {
        input
            .read_exact(&mut block)
            .map_err(|_| Error::new(Code::Format, "the tar ends early"))?;
        let Some(header) = tar::header(&block).map_err(format)? else {
            return Ok(out);
        };
        out.insert(header.path.clone(), header.size);
        std::io::copy(
            &mut (&mut input).take(header.padded()),
            &mut std::io::sink(),
        )?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const BS: usize = 4096;
    const FILE: usize = 5000;

    fn put16(b: &mut [u8], at: usize, v: u16) {
        b[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn put32(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn inode(img: &mut [u8], number: usize, mode: u16, size: u32, block: u32, blocks: u16) {
        let at = 2 * BS + (number - 1) * 128;
        let b = &mut img[at..at + 128];
        put16(b, 0, mode);
        put32(b, 4, size);
        put32(b, 32, 0x80000);
        put16(b, 40, 0xf30a);
        put16(b, 42, 1);
        put16(b, 44, 4);
        put16(b, 56, blocks);
        put32(b, 60, block);
    }

    fn dirent(block: &mut [u8], at: usize, inode: u32, name: &str, len: usize) -> usize {
        put32(block, at, inode);
        put16(block, at + 4, len as u16);
        block[at + 6] = name.len() as u8;
        block[at + 8..at + 8 + name.len()].copy_from_slice(name.as_bytes());
        at + len
    }

    fn file_bytes() -> Vec<u8> {
        (0..FILE)
            .map(|i| format!("key{}=value{}\n", i % 97, i % 13).into_bytes())
            .flatten()
            .take(FILE)
            .collect()
    }

    /// 4 KiB blocks: / holds etc/, etc/ holds nvram.txt over blocks 6 and 7.
    fn ext4() -> Vec<u8> {
        let mut img = vec![0u8; 8 * BS];
        let sb = &mut img[1024..2048];
        put32(sb, 4, 14);
        put32(sb, 20, 0);
        put32(sb, 24, 2);
        put32(sb, 40, 16);
        put16(sb, 56, 0xef53);
        put32(sb, 76, 1);
        put16(sb, 88, 128);
        put32(&mut img[BS..], 8, 2);
        inode(&mut img, 2, 0x41ed, BS as u32, 4, 1);
        inode(&mut img, 11, 0x41ed, BS as u32, 5, 1);
        inode(&mut img, 12, 0x81a4, FILE as u32, 6, 2);
        let root = &mut img[4 * BS..5 * BS];
        let at = dirent(root, 0, 2, ".", 12);
        let at = dirent(root, at, 2, "..", 12);
        dirent(root, at, 11, "etc", BS - at);
        let etc = &mut img[5 * BS..6 * BS];
        let at = dirent(etc, 0, 11, ".", 12);
        let at = dirent(etc, at, 2, "..", 12);
        dirent(etc, at, 12, "nvram.txt", BS - at);
        img[6 * BS..6 * BS + FILE].copy_from_slice(&file_bytes());
        img
    }

    /// The filesystem as a sparse image: its 8 blocks raw, 4 not written,
    /// 2 filled, and a CRC chunk.
    fn sparse(fs: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for v in [android_sparse::MAGIC, 1] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.truncate(6);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&28u16.to_le_bytes());
        out.extend_from_slice(&12u16.to_le_bytes());
        for v in [BS as u32, 14, 4, 0] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        let chunk = |out: &mut Vec<u8>, kind: u16, blocks: u32, data: &[u8]| {
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&blocks.to_le_bytes());
            out.extend_from_slice(&(12 + data.len() as u32).to_le_bytes());
            out.extend_from_slice(data);
        };
        chunk(&mut out, 0xcac1, 8, fs);
        chunk(&mut out, 0xcac3, 4, &[]);
        chunk(&mut out, 0xcac2, 2, &7u32.to_le_bytes());
        chunk(&mut out, 0xcac4, 0, &0u32.to_le_bytes());
        out
    }

    /// A deflated tar: noise, then the system image.
    fn member() -> Vec<u8> {
        let mut x = 7u32;
        let noise: Vec<u8> = (0..300_000)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                if x % 3 == 0 {
                    (x >> 16) as u8
                } else {
                    b"key=value\n"[(x % 10) as usize]
                }
            })
            .collect();
        let image = sparse(&ext4());
        let tar = tar::write(&[
            tar::Entry {
                path: "boot.img",
                mode: 0o644,
                data: &noise,
            },
            tar::Entry {
                path: "system.img.ext4",
                mode: 0o644,
                data: &image,
            },
            tar::Entry {
                path: "persist.img.ext4",
                mode: 0o644,
                data: b"x",
            },
        ])
        .unwrap();
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(6));
        e.write_all(&tar).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn a_file_is_measured_and_read_from_its_place() {
        let mut member = member();
        let pass = pass(&member[..], "system.img.ext4", &mut |_| {}).unwrap();
        let names: Vec<_> = pass.members.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(names, ["boot.img", "system.img.ext4", "persist.img.ext4"]);
        assert!(pass.blocks.len() > 2);

        let listed = list_dir(&mut member, &pass, "etc").unwrap();
        assert_eq!(listed, vec![("nvram.txt".to_string(), FILE as u64)]);

        let measured = measure(&mut member, &pass, "etc/nvram.txt").unwrap();
        assert_eq!(measured.size, FILE as u64);
        assert_eq!(measured.sha256, sha256(&file_bytes()));
        assert!(measured.place.out <= measured.place.ranges[0].0);
        // Not decoded from the stream's start: the noise before it is skipped.
        assert!(measured.place.bit > 0);
        assert_eq!(read(&mut member, &measured.place).unwrap(), file_bytes());

        // A wrong start is refused, not read as other bytes.
        let wrong = Place {
            bit: measured.place.bit + 1,
            ..measured.place.clone()
        };
        assert!(read(&mut member, &wrong)
            .ok()
            .is_none_or(|b| b != file_bytes()));
        assert!(measure(&mut member, &pass, "etc/missing").is_err());

        // A saved pass measures the same.
        let again = Pass::load(&pass.save()).unwrap();
        assert_eq!(again.members, pass.members);
        assert_eq!(
            measure(&mut member, &again, "etc/nvram.txt").unwrap().place,
            measured.place
        );
    }

    #[test]
    fn a_member_without_the_image_has_nothing_to_measure() {
        let tar = tar::write(&[tar::Entry {
            path: "a",
            mode: 0o644,
            data: b"hello",
        }])
        .unwrap();
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(6));
        e.write_all(&tar).unwrap();
        let mut member = e.finish().unwrap();
        let pass = pass(&member[..], "system.img.ext4", &mut |_| {}).unwrap();
        assert_eq!(pass.members.len(), 1);
        assert!(measure(&mut member, &pass, "etc/nvram.txt").is_err());
        assert_eq!(list(&member[..]).unwrap().get("a"), Some(&5));
    }

    #[test]
    fn ranges_out_of_order_are_refused() {
        let mut member = member();
        let place = Place {
            bit: 0,
            out: 0,
            ranges: vec![(10, 5), (0, 5)],
        };
        assert!(read(&mut member, &place).is_err());
        let empty = Place {
            bit: 0,
            out: 0,
            ranges: vec![],
        };
        assert!(read(&mut member, &empty).is_err());
    }
}
