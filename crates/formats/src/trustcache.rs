//! Trust caches, version 1: the list of code directory hashes whose programs
//! the kernel runs as the system's own. A 24-byte header (version, UUID,
//! count, little-endian) and sorted 22-byte entries: the 20-byte CDHash, its
//! hash type and flags. A restore ramdisk comes with one for its programs.
use crate::{Error, Result};

const HEADER: usize = 24;
const ENTRY: usize = 22;
/// SHA-256, truncated to 20 bytes.
const HASH_SHA256: u8 = 2;

/// `cache` with `hashes` added (SHA-256 CDHashes, no flags), kept sorted as
/// the kernel searches it. Hashes already there are not repeated.
pub fn with(cache: &[u8], hashes: &[[u8; 20]]) -> Result<Vec<u8>> {
    if cache.len() < HEADER || cache[..4] != 1u32.to_le_bytes() {
        return Err(Error("not a version 1 trust cache"));
    }
    let count = u32::from_le_bytes(cache[20..24].try_into().unwrap()) as usize;
    if cache.len() != HEADER + count * ENTRY {
        return Err(Error("trust cache length does not match its count"));
    }
    let mut entries: Vec<[u8; ENTRY]> = cache[HEADER..]
        .chunks_exact(ENTRY)
        .map(|e| e.try_into().unwrap())
        .collect();
    for hash in hashes {
        if entries.iter().any(|e| e[..20] == hash[..]) {
            continue;
        }
        let mut entry = [0; ENTRY];
        entry[..20].copy_from_slice(hash);
        entry[20] = HASH_SHA256;
        entries.push(entry);
    }
    entries.sort_by(|a, b| a[..20].cmp(&b[..20]));
    let mut out = cache[..20].to_vec();
    out.extend((entries.len() as u32).to_le_bytes());
    for entry in entries {
        out.extend(entry);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache(hashes: &[[u8; 20]]) -> Vec<u8> {
        let mut out = 1u32.to_le_bytes().to_vec();
        out.extend([7; 16]);
        out.extend((hashes.len() as u32).to_le_bytes());
        for h in hashes {
            out.extend(h);
            out.extend([HASH_SHA256, 0]);
        }
        out
    }

    #[test]
    fn adds_entries_in_order_once() {
        let original = cache(&[[1; 20], [5; 20]]);
        let added = with(&original, &[[3; 20], [5; 20]]).unwrap();
        assert_eq!(added, cache(&[[1; 20], [3; 20], [5; 20]]));
    }

    #[test]
    fn refuses_what_is_not_one() {
        assert!(with(&[2, 0, 0, 0], &[]).is_err());
        let mut short = cache(&[[1; 20]]);
        short.pop();
        assert!(with(&short, &[]).is_err());
    }
}
