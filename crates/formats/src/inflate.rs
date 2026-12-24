//! Raw DEFLATE (RFC 1951) that can start in the middle of a stream: at any
//! block's first bit, with the 32 KiB of output before it known, or not
//! known at all. In the second case every byte a match copies from before
//! the start is marked unknown, and so is every byte copied from those; what
//! literals and matches within known output make is exact. A firmware
//! archive's small file can so be decoded from a block shortly before it,
//! without inflating everything before it.
//!
//! The decoder also reports where each block starts (its first bit and how
//! much output came before it), which is what such a start is pinned by.
use crate::{Error, Result};
use std::io::Read;

/// Output a match may reach back to.
pub const WINDOW: usize = 32 << 10;
/// Output kept before it goes to the sink, besides the window.
const FLUSH: usize = 256 << 10;
/// Codes this long or shorter are found with one table lookup.
const FAST: u32 = 10;

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CODE_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// What the output before the start is.
pub enum Window {
    /// The stream's own start: nothing came before.
    Empty,
    /// The (up to) 32 KiB of output before the start.
    Known(Vec<u8>),
    /// Not known: what copies from it is marked unknown.
    Unknown,
}

/// Where a block starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    /// Its first bit, counted from the stream's first byte.
    pub bit: u64,
    /// The output before it.
    pub out: u64,
}

/// Takes the decoded output in order.
pub trait Sink {
    /// `known`, where given, marks which of `bytes` are known (only when
    /// the window is [`Window::Unknown`]). Returns false to stop.
    fn data(&mut self, bytes: &[u8], known: Option<&[bool]>) -> Result<bool>;

    /// A block starts; `window` is the output before it, as far as kept
    /// (up to [`WINDOW`] bytes), exact only when nothing is unknown.
    fn block(&mut self, _block: Block, _window: &[u8]) -> Result<()> {
        Ok(())
    }
}

/// How a decode ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct End {
    /// The bit after the last one read (the final block's end when the
    /// stream ended).
    pub bit: u64,
    pub out: u64,
    /// Whether the final block was decoded (rather than the sink stopping).
    pub finished: bool,
}

struct Bits<R> {
    input: R,
    buffer: Vec<u8>,
    at: usize,
    len: usize,
    acc: u64,
    count: u32,
    /// Bits taken so far, from the stream's first byte.
    bit: u64,
    eof: bool,
}

impl<R: Read> Bits<R> {
    fn refill(&mut self) -> Result<()> {
        while self.count <= 56 {
            if self.at == self.len {
                if self.eof {
                    return Ok(());
                }
                self.len = loop {
                    match self.input.read(&mut self.buffer) {
                        Ok(n) => break n,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(_) => return Err(Error("the compressed input could not be read")),
                    }
                };
                self.at = 0;
                if self.len == 0 {
                    self.eof = true;
                    return Ok(());
                }
            }
            self.acc |= u64::from(self.buffer[self.at]) << self.count;
            self.at += 1;
            self.count += 8;
        }
        Ok(())
    }

    fn need(&mut self, n: u32) -> Result<()> {
        if self.count < n {
            self.refill()?;
            if self.count < n {
                return Err(Error("the compressed stream ends early"));
            }
        }
        Ok(())
    }

    fn peek(&mut self, n: u32) -> Result<u32> {
        if self.count < n {
            self.refill()?;
        }
        Ok((self.acc & ((1u64 << n) - 1)) as u32)
    }

    fn drop_bits(&mut self, n: u32) {
        self.acc >>= n;
        self.count -= n;
        self.bit += u64::from(n);
    }

    fn get(&mut self, n: u32) -> Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        self.need(n)?;
        let v = (self.acc & ((1u64 << n) - 1)) as u32;
        self.drop_bits(n);
        Ok(v)
    }
}

/// A canonical Huffman code.
struct Huffman {
    /// By the next `FAST` bits: symbol << 4 | length, or 0 when the code is
    /// longer (or the bits are no code).
    fast: Vec<u16>,
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Huffman> {
        let mut counts = [0u16; 16];
        for &n in lengths {
            counts[usize::from(n)] += 1;
        }
        counts[0] = 0;
        let mut left: i32 = 1;
        for &c in &counts[1..] {
            left = (left << 1) - i32::from(c);
            if left < 0 {
                return Err(Error("over-subscribed Huffman code"));
            }
        }
        let mut offsets = [0u16; 16];
        for n in 1..15 {
            offsets[n + 1] = offsets[n] + counts[n];
        }
        let mut symbols = vec![0u16; lengths.len()];
        for (symbol, &n) in lengths.iter().enumerate() {
            if n != 0 {
                symbols[usize::from(offsets[usize::from(n)])] = symbol as u16;
                offsets[usize::from(n)] += 1;
            }
        }
        let mut fast = vec![0u16; 1 << FAST];
        let mut code = 0u32;
        let mut index = 0usize;
        for len in 1..=FAST {
            for _ in 0..counts[len as usize] {
                let symbol = symbols[index];
                index += 1;
                // The stream holds a code's first bit lowest.
                let reversed = code.reverse_bits() >> (32 - len);
                let mut i = reversed as usize;
                while i < fast.len() {
                    fast[i] = symbol << 4 | len as u16;
                    i += 1 << len;
                }
                code += 1;
            }
            code <<= 1;
        }
        Ok(Huffman {
            fast,
            counts,
            symbols,
        })
    }

    fn decode<R: Read>(&self, bits: &mut Bits<R>) -> Result<u16> {
        let peek = bits.peek(FAST)?;
        let entry = self.fast[peek as usize];
        if entry != 0 {
            let len = u32::from(entry & 15);
            bits.need(len)?;
            bits.drop_bits(len);
            return Ok(entry >> 4);
        }
        // A longer code: bit by bit.
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= bits.get(1)? as i32;
            let count = i32::from(self.counts[len]);
            if code - count < first {
                return Ok(self.symbols[(index + (code - first)) as usize]);
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err(Error("invalid Huffman code"))
    }
}

/// The output so far: the window and what is not yet flushed, and which of
/// it is known when that is tracked.
struct Out {
    bytes: Vec<u8>,
    known: Option<Vec<bool>>,
    /// Output given to the sink before `bytes[0]`.
    base: u64,
    /// Bytes at the front that the sink has had (the window part).
    flushed: usize,
    stopped: bool,
}

impl Out {
    fn total(&self) -> u64 {
        self.base + self.bytes.len() as u64
    }

    fn flush(&mut self, sink: &mut dyn Sink, all: bool) -> Result<()> {
        if self.stopped {
            return Ok(());
        }
        let go = sink.data(
            &self.bytes[self.flushed..],
            self.known.as_ref().map(|k| &k[self.flushed..]),
        )?;
        self.flushed = self.bytes.len();
        if !go {
            self.stopped = true;
        }
        if !all && self.bytes.len() > WINDOW {
            let cut = self.bytes.len() - WINDOW;
            self.bytes.drain(..cut);
            if let Some(known) = &mut self.known {
                known.drain(..cut);
            }
            self.base += cut as u64;
            self.flushed -= cut;
        }
        Ok(())
    }

    fn copy(&mut self, distance: usize, length: usize) -> Result<()> {
        let have = self.bytes.len();
        if distance > have {
            // Reaches before the start: only possible with an unknown window.
            if self.known.is_none() {
                return Err(Error("a match reaches before the stream's start"));
            }
        }
        for _ in 0..length {
            let len = self.bytes.len();
            if distance > len {
                self.bytes.push(0);
                self.known.as_mut().expect("checked").push(false);
            } else {
                let b = self.bytes[len - distance];
                self.bytes.push(b);
                if let Some(known) = &mut self.known {
                    let k = known[len - distance];
                    known.push(k);
                }
            }
        }
        Ok(())
    }
}

/// Decodes `input`, whose first byte holds the stream's bit `start / 8 * 8`,
/// from bit `start` (a block's first bit) on, giving the output to `sink`.
/// `start` and the bits and output a [`Block`] reports count from the
/// stream's first bit and from where `window` ends (0 at the stream's start).
pub fn inflate(
    input: impl Read,
    start: u64,
    out_start: u64,
    window: Window,
    sink: &mut dyn Sink,
) -> Result<End> {
    let mut bits = Bits {
        input,
        buffer: vec![0; 64 << 10],
        at: 0,
        len: 0,
        acc: 0,
        count: 0,
        bit: start / 8 * 8,
        eof: false,
    };
    bits.get((start % 8) as u32)?;
    let (bytes, known) = match window {
        Window::Empty => (Vec::new(), None),
        Window::Known(mut w) => {
            let cut = w.len().saturating_sub(WINDOW);
            w.drain(..cut);
            (w, None)
        }
        Window::Unknown => (Vec::new(), Some(Vec::new())),
    };
    let flushed = bytes.len();
    let mut out = Out {
        base: out_start - flushed as u64,
        bytes,
        known,
        flushed,
        stopped: false,
    };
    let fixed = {
        let mut lengths = [0u8; 288];
        lengths[..144].fill(8);
        lengths[144..256].fill(9);
        lengths[256..280].fill(7);
        lengths[280..].fill(8);
        (Huffman::new(&lengths)?, Huffman::new(&[5u8; 30])?)
    };
    loop {
        let block = Block {
            bit: bits.bit,
            out: out.total(),
        };
        sink.block(block, &out.bytes[out.bytes.len().saturating_sub(WINDOW)..])?;
        let last = bits.get(1)? == 1;
        match bits.get(2)? {
            0 => {
                let skip = bits.count % 8;
                bits.drop_bits(skip);
                let len = bits.get(16)?;
                let nlen = bits.get(16)?;
                if len != !nlen & 0xffff {
                    return Err(Error("stored block length does not match its complement"));
                }
                for _ in 0..len {
                    let b = bits.get(8)? as u8;
                    out.bytes.push(b);
                    if let Some(k) = &mut out.known {
                        k.push(true);
                    }
                }
            }
            1 => codes(&mut bits, &mut out, &fixed.0, &fixed.1, sink)?,
            2 => {
                let (lit, dist) = dynamic(&mut bits)?;
                codes(&mut bits, &mut out, &lit, &dist, sink)?;
            }
            _ => return Err(Error("invalid DEFLATE block type")),
        }
        if out.bytes.len() - out.flushed >= FLUSH {
            out.flush(sink, false)?;
        }
        if out.stopped || last {
            out.flush(sink, true)?;
            return Ok(End {
                bit: bits.bit,
                out: out.total(),
                finished: last && !out.stopped,
            });
        }
    }
}

fn dynamic<R: Read>(bits: &mut Bits<R>) -> Result<(Huffman, Huffman)> {
    let nlen = bits.get(5)? as usize + 257;
    let ndist = bits.get(5)? as usize + 1;
    let ncode = bits.get(4)? as usize + 4;
    if nlen > 286 || ndist > 30 {
        return Err(Error("bad DEFLATE code counts"));
    }
    let mut lengths = [0u8; 19];
    for &i in &CODE_ORDER[..ncode] {
        lengths[i] = bits.get(3)? as u8;
    }
    let code = Huffman::new(&lengths)?;
    let mut lengths = vec![0u8; nlen + ndist];
    let mut i = 0;
    while i < nlen + ndist {
        let symbol = code.decode(bits)?;
        let (value, repeat) = match symbol {
            0..=15 => (symbol as u8, 1),
            16 => {
                if i == 0 {
                    return Err(Error("repeat with no previous length"));
                }
                (lengths[i - 1], 3 + bits.get(2)? as usize)
            }
            17 => (0, 3 + bits.get(3)? as usize),
            18 => (0, 11 + bits.get(7)? as usize),
            _ => return Err(Error("bad code length symbol")),
        };
        if i + repeat > nlen + ndist {
            return Err(Error("code lengths overrun"));
        }
        lengths[i..i + repeat].fill(value);
        i += repeat;
    }
    if lengths[256] == 0 {
        return Err(Error("no end-of-block code"));
    }
    Ok((
        Huffman::new(&lengths[..nlen])?,
        Huffman::new(&lengths[nlen..])?,
    ))
}

fn codes<R: Read>(
    bits: &mut Bits<R>,
    out: &mut Out,
    lit: &Huffman,
    dist: &Huffman,
    sink: &mut dyn Sink,
) -> Result<()> {
    loop {
        let symbol = lit.decode(bits)?;
        match symbol {
            0..=255 => {
                out.bytes.push(symbol as u8);
                if let Some(k) = &mut out.known {
                    k.push(true);
                }
            }
            256 => return Ok(()),
            257..=285 => {
                let i = usize::from(symbol - 257);
                let length =
                    usize::from(LENGTH_BASE[i]) + bits.get(u32::from(LENGTH_EXTRA[i]))? as usize;
                let d = usize::from(dist.decode(bits)?);
                if d >= 30 {
                    return Err(Error("bad distance symbol"));
                }
                let distance =
                    usize::from(DIST_BASE[d]) + bits.get(u32::from(DIST_EXTRA[d]))? as usize;
                if distance > WINDOW {
                    return Err(Error("distance beyond the window"));
                }
                out.copy(distance, length)?;
            }
            _ => return Err(Error("bad literal/length symbol")),
        }
        if out.bytes.len() - out.flushed >= 2 * FLUSH {
            out.flush(sink, false)?;
            if out.stopped {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct Collect {
        bytes: Vec<u8>,
        known: Vec<bool>,
        blocks: Vec<(Block, Vec<u8>)>,
    }

    impl Sink for Collect {
        fn data(&mut self, bytes: &[u8], known: Option<&[bool]>) -> Result<bool> {
            self.bytes.extend_from_slice(bytes);
            match known {
                Some(k) => self.known.extend_from_slice(k),
                None => self.known.extend(std::iter::repeat_n(true, bytes.len())),
            }
            Ok(true)
        }
        fn block(&mut self, block: Block, window: &[u8]) -> Result<()> {
            self.blocks.push((block, window.to_vec()));
            Ok(())
        }
    }

    fn collect() -> Collect {
        Collect {
            bytes: Vec::new(),
            known: Vec::new(),
            blocks: Vec::new(),
        }
    }

    /// Text that compresses into several blocks, with matches far back.
    fn sample() -> Vec<u8> {
        let mut data = Vec::new();
        let mut x = 12345u32;
        for i in 0..400_000u32 {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            match (x >> 16) % 5 {
                0 => data.extend_from_slice(format!("line {i} value={}\n", x % 97).as_bytes()),
                1 => data.push((x >> 8) as u8),
                _ => data.push(b'a' + (x % 7) as u8),
            }
        }
        data
    }

    fn deflate(data: &[u8], level: u32) -> Vec<u8> {
        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::new(level));
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn whole_stream() {
        for level in [0, 1, 6, 9] {
            let data = sample();
            let z = deflate(&data, level);
            let mut sink = collect();
            let end = inflate(&z[..], 0, 0, Window::Empty, &mut sink).unwrap();
            assert!(end.finished);
            assert_eq!(end.out, data.len() as u64);
            assert_eq!(sink.bytes, data);
            assert!(end.bit.div_ceil(8) as usize == z.len());
        }
    }

    #[test]
    fn fixed_codes_and_short_input() {
        let z = deflate(b"hello hello hello", 6);
        let mut sink = collect();
        inflate(&z[..], 0, 0, Window::Empty, &mut sink).unwrap();
        assert_eq!(sink.bytes, b"hello hello hello");
        assert!(inflate(&z[..z.len() - 2], 0, 0, Window::Empty, &mut collect()).is_err());
    }

    #[test]
    fn restart_at_a_block() {
        let data = sample();
        let z = deflate(&data, 6);
        let mut first = collect();
        inflate(&z[..], 0, 0, Window::Empty, &mut first).unwrap();
        assert!(first.blocks.len() > 3);
        let (block, window) = first.blocks[first.blocks.len() / 2].clone();
        let from = (block.bit / 8) as usize;

        // With its window: exact.
        let mut known = collect();
        let end = inflate(
            &z[from..],
            block.bit,
            block.out,
            Window::Known(window),
            &mut known,
        )
        .unwrap();
        assert!(end.finished);
        assert_eq!(known.bytes, &data[block.out as usize..]);

        // Without: every byte it marks known is right, and some are.
        let mut unknown = collect();
        inflate(
            &z[from..],
            block.bit,
            block.out,
            Window::Unknown,
            &mut unknown,
        )
        .unwrap();
        assert_eq!(unknown.bytes.len(), data.len() - block.out as usize);
        let mut right = 0;
        for (i, (&b, &k)) in unknown.bytes.iter().zip(&unknown.known).enumerate() {
            if k {
                assert_eq!(b, data[block.out as usize + i]);
                right += 1;
            }
        }
        assert!(right > 0);
        // From the stream's start, nothing is unknown.
        let mut all = collect();
        inflate(&z[..], 0, 0, Window::Unknown, &mut all).unwrap();
        assert!(all.known.iter().all(|&k| k));
        assert_eq!(all.bytes, data);
    }

    #[test]
    fn sink_stops() {
        struct Stop(usize);
        impl Sink for Stop {
            fn data(&mut self, bytes: &[u8], _: Option<&[bool]>) -> Result<bool> {
                self.0 += bytes.len();
                Ok(false)
            }
        }
        let data = sample();
        let z = deflate(&data, 6);
        let mut stop = Stop(0);
        let end = inflate(&z[..], 0, 0, Window::Empty, &mut stop).unwrap();
        assert!(!end.finished);
        assert!(stop.0 < data.len());
    }

    #[test]
    fn garbage_is_refused() {
        assert!(inflate(&[0xff; 64][..], 0, 0, Window::Empty, &mut collect()).is_err());
    }
}
