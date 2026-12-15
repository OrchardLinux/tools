//! The code directory of a signed 64-bit Mach-O, whose hash (CDHash) a trust
//! cache lists. The signature is the blob `LC_CODE_SIGNATURE` points at, a
//! big-endian super blob whose code directories each hash the code; the
//! CDHash is the SHA-256 of the SHA-256 code directory, cut to 20 bytes.
use crate::{Error, Result};

const MAGIC_64: u32 = 0xfeed_facf;
const LC_CODE_SIGNATURE: u32 = 0x1d;
const SUPER_BLOB: u32 = 0xfade_0cc0;
const CODE_DIRECTORY: u32 = 0xfade_0c02;
/// Slot 0 is the first code directory, 0x1000 and up the alternates.
const SLOT_CODE_DIRECTORY: u32 = 0;
const SLOT_ALTERNATES: u32 = 0x1000;
const HASH_SHA256: u8 = 2;

/// The SHA-256 code directory of `macho`, a thin 64-bit Mach-O with an
/// embedded signature: its SHA-256, cut to 20 bytes, is the CDHash.
pub fn code_directory(macho: &[u8]) -> Result<&[u8]> {
    if le32(macho, 0)? != MAGIC_64 {
        return Err(Error("not a thin 64-bit Mach-O"));
    }
    let commands = le32(macho, 16)? as usize;
    let mut at = 32;
    let mut signature = None;
    for _ in 0..commands {
        let (cmd, size) = (le32(macho, at)?, le32(macho, at + 4)? as usize);
        if size < 8 {
            return Err(Error("bad Mach-O load command"));
        }
        if cmd == LC_CODE_SIGNATURE {
            signature = Some((le32(macho, at + 8)? as usize, le32(macho, at + 12)? as usize));
        }
        at += size;
    }
    let (offset, size) = signature.ok_or(Error("Mach-O is not signed"))?;
    let blob = macho
        .get(offset..offset.checked_add(size).ok_or(Error("signature overflows"))?)
        .ok_or(Error("signature lies outside the file"))?;
    if be32(blob, 0)? != SUPER_BLOB {
        return Err(Error("signature is not a super blob"));
    }
    let count = be32(blob, 8)? as usize;
    for i in 0..count {
        let slot = be32(blob, 12 + 8 * i)?;
        if slot != SLOT_CODE_DIRECTORY && !(SLOT_ALTERNATES..SLOT_ALTERNATES + 5).contains(&slot) {
            continue;
        }
        let start = be32(blob, 16 + 8 * i)? as usize;
        if be32(blob, start)? != CODE_DIRECTORY {
            return Err(Error("signature slot is not a code directory"));
        }
        let length = be32(blob, start + 4)? as usize;
        let directory = blob
            .get(start..start + length)
            .ok_or(Error("code directory lies outside the signature"))?;
        // hashSize at 36, hashType at 37.
        if directory.get(37) == Some(&HASH_SHA256) {
            return Ok(directory);
        }
    }
    Err(Error("signature has no SHA-256 code directory"))
}

fn le32(data: &[u8], at: usize) -> Result<u32> {
    data.get(at..at + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .ok_or(Error("truncated Mach-O"))
}

fn be32(data: &[u8], at: usize) -> Result<u32> {
    data.get(at..at + 4)
        .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
        .ok_or(Error("truncated signature"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Mach-O header with one LC_CODE_SIGNATURE and a super blob holding
    /// one code directory of hash type `kind`.
    fn signed(kind: u8) -> (Vec<u8>, Vec<u8>) {
        let mut directory = CODE_DIRECTORY.to_be_bytes().to_vec();
        directory.extend(48u32.to_be_bytes());
        directory.resize(48, 0);
        directory[36] = 32;
        directory[37] = kind;
        let mut blob = SUPER_BLOB.to_be_bytes().to_vec();
        blob.extend((20 + directory.len() as u32).to_be_bytes());
        blob.extend(1u32.to_be_bytes());
        blob.extend(SLOT_CODE_DIRECTORY.to_be_bytes());
        blob.extend(20u32.to_be_bytes());
        blob.extend(&directory);
        let mut macho = MAGIC_64.to_le_bytes().to_vec();
        macho.extend([0; 12]);
        macho.extend(1u32.to_le_bytes());
        macho.extend(16u32.to_le_bytes());
        macho.extend([0; 8]);
        macho.extend(LC_CODE_SIGNATURE.to_le_bytes());
        macho.extend(16u32.to_le_bytes());
        macho.extend(48u32.to_le_bytes());
        macho.extend((blob.len() as u32).to_le_bytes());
        macho.extend(blob);
        (macho, directory)
    }

    #[test]
    fn finds_the_sha256_code_directory() {
        let (macho, directory) = signed(HASH_SHA256);
        assert_eq!(code_directory(&macho).unwrap(), &directory[..]);
    }

    #[test]
    fn refuses_unsigned_or_sha1_only() {
        assert!(code_directory(&signed(1).0).is_err());
        assert!(code_directory(b"not a mach-o").is_err());
    }
}
