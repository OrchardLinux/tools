//! Encrypted disk images (`encrcdsa`, version 2), as the iOS 8 and 9
//! restore images of the 32-bit boards hold their root filesystem: the image
//! in chunks, each AES-128-CBC encrypted by itself with an IV made from the
//! chunk's number, so any chunk can be read without the ones before it.
//! After orchard's `legacy_images.py` (rzxvx / Project Cascadia).
use crate::crypto::Key;
use crate::{Error, Result};
use hmac::{Hmac, Mac};

/// The header's fixed part.
pub const HEADER: usize = 72;
/// The image's key: an AES-128 key, then the HMAC-SHA1 key of the IVs.
pub const KEY: usize = 36;

/// Where an encrypted image's chunks are and how large they are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// Bytes per chunk, a multiple of the AES block.
    pub chunk: u64,
    /// Bytes of the image inside: the last chunk is padded.
    pub size: u64,
    /// Where chunk 0 starts in the file.
    pub base: u64,
}

impl Layout {
    /// From the first [`HEADER`] bytes of a file of `file_size` bytes.
    pub fn parse(header: &[u8], file_size: u64) -> Result<Layout> {
        if header.len() < HEADER || &header[..8] != b"encrcdsa" || header[8..12] != [0, 0, 0, 2] {
            return Err(Error(
                "not an encrypted disk image this reads (encrcdsa version 2)",
            ));
        }
        let chunk = u64::from(u32::from_be_bytes(header[52..56].try_into().unwrap()));
        let size = u64::from_be_bytes(header[56..64].try_into().unwrap());
        let base = u64::from_be_bytes(header[64..72].try_into().unwrap());
        let fits = chunk != 0
            && chunk % 16 == 0
            && chunk <= 1 << 20
            && base >= HEADER as u64
            && size
                .div_ceil(chunk)
                .checked_mul(chunk)
                .and_then(|n| n.checked_add(base))
                .is_some_and(|end| end <= file_size);
        if !fits {
            return Err(Error("invalid encrypted disk image geometry"));
        }
        Ok(Layout { chunk, size, base })
    }
}

/// Whether a file starts like an encrypted disk image.
pub fn is(start: &[u8]) -> bool {
    start.starts_with(b"encrcdsa")
}

/// The cipher of chunk `number`: the image's AES key with that chunk's IV.
fn cipher(key: &[u8; KEY], number: u64) -> Result<Key> {
    let number =
        u32::try_from(number).map_err(|_| Error("encrypted disk image has too many chunks"))?;
    let mut mac =
        Hmac::<sha1::Sha1>::new_from_slice(&key[16..]).expect("HMAC takes any key length");
    mac.update(&number.to_be_bytes());
    Ok(Key {
        key: key[..16].to_vec(),
        iv: mac.finalize().into_bytes()[..16].try_into().unwrap(),
    })
}

/// Decrypts chunk `number` in place: a whole chunk as the file holds it.
pub fn decrypt(key: &[u8; KEY], number: u64, chunk: &mut [u8]) -> Result<()> {
    cipher(key, number)?.decrypt(chunk)
}

/// Encrypts chunk `number` in place, padded to a whole chunk.
pub fn encrypt(key: &[u8; KEY], number: u64, chunk: &mut [u8]) -> Result<()> {
    cipher(key, number)?.encrypt(chunk)
}

/// An encrypted image of `plain` in 4096-byte chunks, the way Apple lays
/// them out.
pub fn write(key: &[u8; KEY], plain: &[u8]) -> Result<Vec<u8>> {
    const CHUNK: usize = 4096;
    let mut file = b"encrcdsa".to_vec();
    file.extend(2u32.to_be_bytes());
    file.resize(52, 0);
    file.extend((CHUNK as u32).to_be_bytes());
    file.extend((plain.len() as u64).to_be_bytes());
    file.extend((CHUNK as u64).to_be_bytes());
    file.resize(CHUNK, 0);
    for (number, part) in plain.chunks(CHUNK).enumerate() {
        let mut chunk = part.to_vec();
        chunk.resize(CHUNK, 0);
        encrypt(key, number as u64, &mut chunk)?;
        file.extend(chunk);
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(key: &[u8; KEY], plain: &[u8]) -> Vec<u8> {
        write(key, plain).unwrap()
    }

    #[test]
    fn hmac_sha1_matches_rfc_2202() {
        // Test case 2: key "Jefe", data "what do ya want for nothing?".
        let mut mac = Hmac::<sha1::Sha1>::new_from_slice(b"Jefe").unwrap();
        mac.update(b"what do ya want for nothing?");
        assert_eq!(
            mac.finalize().into_bytes()[..],
            [
                0xef, 0xfc, 0xdf, 0x6a, 0xe5, 0xeb, 0x2f, 0xa2, 0xd2, 0x74, 0x16, 0xd5, 0xf1, 0x84,
                0xdf, 0x9c, 0x25, 0x9a, 0x7c, 0x79
            ]
        );
    }

    #[test]
    fn chunks_decrypt_by_themselves() {
        let key: [u8; KEY] = std::array::from_fn(|i| i as u8 * 7 + 1);
        let plain: Vec<u8> = (0..10_000u32).map(|i| (i * 31 % 251) as u8).collect();
        let file = image(&key, &plain);
        let layout = Layout::parse(&file[..HEADER], file.len() as u64).unwrap();
        assert_eq!(
            layout,
            Layout {
                chunk: 4096,
                size: 10_000,
                base: 0x1000
            }
        );
        // The second chunk alone.
        let mut chunk = file[0x2000..0x3000].to_vec();
        decrypt(&key, 1, &mut chunk).unwrap();
        assert_eq!(chunk, plain[4096..8192]);
        // Another chunk's number gives other bytes.
        let mut chunk = file[0x2000..0x3000].to_vec();
        decrypt(&key, 2, &mut chunk).unwrap();
        assert_ne!(chunk, plain[4096..8192]);
    }

    #[test]
    fn refuses_other_files_and_bad_geometry() {
        let key = [0u8; KEY];
        let file = image(&key, &[1; 5000]);
        assert!(Layout::parse(&file[..HEADER], file.len() as u64 - 1).is_err());
        assert!(Layout::parse(&file[..HEADER - 1], file.len() as u64).is_err());
        let mut other = file[..HEADER].to_vec();
        other[11] = 1;
        assert!(Layout::parse(&other, file.len() as u64).is_err());
        let mut odd = file[..HEADER].to_vec();
        odd[55] = 8;
        assert!(Layout::parse(&odd, file.len() as u64).is_err());
        assert!(!is(b"koly"));
    }
}
