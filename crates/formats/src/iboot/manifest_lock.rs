//! The boot manifest lock of a 64-bit iBEC.
//!
//! The first image that starts locks its manifest's SHA-1 in the chip. While
//! it is locked, iBoot takes no image with another manifest (its error
//! 0x40040009), whatever the manifest names. The patched answer is "the same
//! one"; the manifest's signature and the image types it names are still
//! checked. In the A7's iBEC (iBoot-4513.270.14) the branch is at
//! 0x83000e58c.
use crate::{Error, Result};

/// `mov w2, #20`: the length of the SHA-1 compared.
const LENGTH: u32 = 0x5280_0282;
/// How far after it the branch on the result is: two moves and the call lie
/// between them.
const BRANCH: usize = 4;

/// The image with the branch for "the same manifest" always taken.
pub fn patch(data: &[u8]) -> Result<Vec<u8>> {
    let words: Vec<u32> = data
        .chunks_exact(4)
        .map(|w| u32::from_le_bytes(w.try_into().expect("four bytes")))
        .collect();
    let mut found = words.windows(BRANCH + 2).enumerate().filter(|(_, w)| {
        w[0] == LENGTH
            // mov x0, xN; mov x1, xN; bl compare
            && w[1] & 0xffe0_ffff == 0xaa00_03e0
            && w[2] & 0xffe0_ffff == 0xaa00_03e1
            && w[3] >> 26 == 0x25
            // cbz w0, forward
            && w[BRANCH] & 0xff80_001f == 0x3400_0000
            // sub w0, wN, #0x1c: the error, from the last one's number
            && w[BRANCH + 1] & 0xffff_fc1f == 0x5100_7000
    });
    let (at, window) = found.next().ok_or(Error("the boot manifest lock was not found in this iBEC"))?;
    if found.next().is_some() {
        return Err(Error("the boot manifest lock is in this iBEC more than once"));
    }
    // The branch without its condition: b, to the same place.
    let always = 0x1400_0000 | (window[BRANCH] >> 5 & 0x3_ffff);
    let at = (at + BRANCH) * 4;
    let mut out = data.to_vec();
    out[at..at + 4].copy_from_slice(&always.to_le_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The comparison as the A7's iBEC has it, from 0x83000e57c.
    const CHECK: [u32; 6] = [0x5280_0282, 0xaa19_03e0, 0xaa17_03e1, 0x9400_7bb4, 0x3400_0220, 0x5100_7340];

    fn image(checks: usize) -> Vec<u8> {
        let mut words = vec![0xd503_201fu32; 8];
        for _ in 0..checks {
            words.extend(CHECK);
            words.extend([0xd503_201f; 20]);
        }
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn only_the_branch_changes_and_goes_to_the_same_place() {
        let before = image(1);
        let after = patch(&before).unwrap();
        let at = (8 + BRANCH) * 4;
        // cbz w0, +0x44 becomes b +0x44.
        assert_eq!(after[at..at + 4], 0x1400_0011u32.to_le_bytes());
        assert_eq!((&after[..at], &after[at + 4..]), (&before[..at], &before[at + 4..]));
    }

    #[test]
    fn an_ibec_without_it_or_with_two_is_refused() {
        assert!(patch(&image(0)).is_err());
        assert!(patch(&image(2)).is_err());
    }
}
