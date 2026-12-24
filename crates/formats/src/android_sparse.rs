//! Android sparse images (`system.img` in a firmware package): a header,
//! then chunks that each stand for a run of the filesystem's blocks, as raw
//! bytes, one repeated 4-byte value, or nothing.
use crate::{Error, Result};

pub const MAGIC: u32 = 0xed26_ff3a;
pub const HEADER: usize = 28;
pub const CHUNK_HEADER: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// Bytes of the header itself and of each chunk header.
    pub header_size: u16,
    pub chunk_header_size: u16,
    pub block_size: u32,
    /// Blocks of the image it stands for.
    pub blocks: u32,
    pub chunks: u32,
}

/// Whether `bytes` start like a sparse image.
pub fn is_sparse(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && u32::from_le_bytes(bytes[..4].try_into().expect("4 bytes")) == MAGIC
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().expect("2 bytes"))
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

pub fn header(bytes: &[u8]) -> Result<Header> {
    if bytes.len() < HEADER || !is_sparse(bytes) {
        return Err(Error("not an Android sparse image"));
    }
    if u16_at(bytes, 4) != 1 {
        return Err(Error("unknown Android sparse image version"));
    }
    let header = Header {
        header_size: u16_at(bytes, 8),
        chunk_header_size: u16_at(bytes, 10),
        block_size: u32_at(bytes, 12),
        blocks: u32_at(bytes, 16),
        chunks: u32_at(bytes, 20),
    };
    if usize::from(header.header_size) < HEADER
        || usize::from(header.chunk_header_size) < CHUNK_HEADER
        || header.block_size == 0
        || header.block_size % 4 != 0
    {
        return Err(Error("bad Android sparse image header"));
    }
    Ok(header)
}

/// What a chunk stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Its data follows: the blocks' bytes.
    Raw,
    /// Every 4 bytes of its blocks are this value.
    Fill(u32),
    /// The blocks are not written.
    DontCare,
    /// A CRC-32 of the image so far; stands for no blocks.
    Crc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    pub kind: Kind,
    /// Blocks it stands for.
    pub blocks: u32,
    /// Bytes after its header.
    pub data: u64,
}

/// The chunk whose header (and, for fill and CRC chunks, its 4 data bytes)
/// starts `bytes`.
pub fn chunk(header: &Header, bytes: &[u8]) -> Result<Chunk> {
    let size = usize::from(header.chunk_header_size);
    if bytes.len() < size {
        return Err(Error("truncated sparse chunk header"));
    }
    let blocks = u32_at(bytes, 4);
    let total = u64::from(u32_at(bytes, 8));
    let data = total
        .checked_sub(size as u64)
        .ok_or(Error("sparse chunk shorter than its header"))?;
    let value = |what| {
        if data != 4 {
            return Err(Error(what));
        }
        bytes
            .get(size..size + 4)
            .map(|v| u32::from_le_bytes(v.try_into().expect("4 bytes")))
            .ok_or(Error("truncated sparse chunk"))
    };
    let kind = match u16_at(bytes, 0) {
        0xcac1 => {
            if data != u64::from(blocks) * u64::from(header.block_size) {
                return Err(Error("raw sparse chunk's size does not match its blocks"));
            }
            Kind::Raw
        }
        0xcac2 => Kind::Fill(value("fill chunk without its value")?),
        0xcac3 => {
            if data != 0 {
                return Err(Error("don't-care chunk with data"));
            }
            Kind::DontCare
        }
        0xcac4 => {
            value("CRC chunk without its value")?;
            Kind::Crc
        }
        _ => return Err(Error("unknown sparse chunk type")),
    };
    Ok(Chunk { kind, blocks, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&MAGIC.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&28u16.to_le_bytes());
        out.extend_from_slice(&12u16.to_le_bytes());
        out.extend_from_slice(&4096u32.to_le_bytes());
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    #[test]
    fn header_and_chunks() {
        let bytes = image();
        let h = header(&bytes).unwrap();
        assert_eq!((h.block_size, h.blocks, h.chunks), (4096, 3, 2));
        let mut raw = vec![0xc1, 0xca, 0, 0];
        raw.extend_from_slice(&1u32.to_le_bytes());
        raw.extend_from_slice(&(12u32 + 4096).to_le_bytes());
        assert_eq!(
            chunk(&h, &raw).unwrap(),
            Chunk {
                kind: Kind::Raw,
                blocks: 1,
                data: 4096
            }
        );
        let mut fill = vec![0xc2, 0xca, 0, 0];
        fill.extend_from_slice(&2u32.to_le_bytes());
        fill.extend_from_slice(&16u32.to_le_bytes());
        fill.extend_from_slice(&0xdeadbeefu32.to_le_bytes());
        assert_eq!(chunk(&h, &fill).unwrap().kind, Kind::Fill(0xdeadbeef));
        let mut bad = raw.clone();
        bad[8] = 0;
        assert!(chunk(&h, &bad).is_err());
        assert!(header(&bytes[..20]).is_err());
        assert!(!is_sparse(b"\x53\xef"));
    }
}
