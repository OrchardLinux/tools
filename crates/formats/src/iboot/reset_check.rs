//! The A11's check for an abnormal reset.
//!
//! Its iBoot reads bit 0 of the chip register 0x2352B8020 once, early,
//! clears it and keeps the answer. When the bit was set it saves the panic
//! log and restarts the device before it gets to USB. The bit can be set
//! after a start through DFU mode, so an iBSS sent there can end in iOS
//! again. The routine is made to answer 0; the register is still read and
//! cleared. No other chip's iBoot has the routine.
use crate::{Error, Result};

/// The register's address into x8, in the two orders the versions have it.
const ADDRESS: [[u32; 3]; 2] = [
    [0xd290_0408, 0xf2a6_a568, 0xf2c0_0048],
    [0xd2c0_0048, 0xf2a6_a568, 0xf290_0408],
];
/// `ldr w9, [x8]; and w0, w9, #1; ldr w9, [x8]; and w9, w9, #~1; str w9, [x8]; ret`
const REST: [u32; 6] = [
    0xb940_0109,
    0x1200_0120,
    0xb940_0109,
    0x121f_7929,
    0xb900_0109,
    0xd65f_03c0,
];
/// Where in the routine the answer is formed, and `mov w0, #0`.
const ANSWER: usize = 4 * 4;
const MOV_W0_ZERO: u32 = 0x5280_0000;

/// The image with the check answering "no"; unchanged where it has none.
pub fn patch(data: &[u8]) -> Result<Vec<u8>> {
    let words: Vec<u32> = data
        .chunks_exact(4)
        .map(|w| u32::from_le_bytes(w.try_into().expect("four bytes")))
        .collect();
    let mut found = words
        .windows(ADDRESS[0].len() + REST.len())
        .enumerate()
        .filter(|(_, w)| ADDRESS.iter().any(|a| w.starts_with(a)) && w.ends_with(&REST))
        .map(|(at, _)| at * 4);
    let mut out = data.to_vec();
    if let Some(at) = found.next() {
        if found.next().is_some() {
            return Err(Error("the check for an abnormal reset is in this iBoot more than once"));
        }
        out[at + ANSWER..at + ANSWER + 4].copy_from_slice(&MOV_W0_ZERO.to_le_bytes());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(routines: &[[u32; 3]]) -> Vec<u8> {
        let mut words = vec![0xd503_201f; 8];
        for address in routines {
            words.extend(address);
            words.extend(REST);
            words.extend([0xd503_201f; 3]);
        }
        words.iter().flat_map(|w: &u32| w.to_le_bytes()).collect()
    }

    #[test]
    fn only_the_answer_changes_in_both_forms() {
        for address in ADDRESS {
            let before = image(&[address]);
            let after = patch(&before).unwrap();
            let changed: Vec<usize> = (0..before.len()).step_by(4).filter(|&i| before[i..i + 4] != after[i..i + 4]).collect();
            assert_eq!(changed, [(8 + 4) * 4]);
            assert_eq!(after[changed[0]..changed[0] + 4], MOV_W0_ZERO.to_le_bytes());
            assert_eq!(patch(&after).unwrap(), after, "a second time changes nothing");
        }
    }

    #[test]
    fn an_image_without_it_stays_and_two_are_refused() {
        let none = image(&[]);
        assert_eq!(patch(&none).unwrap(), none);
        assert_eq!(patch(&[1, 2, 3]).unwrap(), [1, 2, 3]);
        assert!(patch(&image(&ADDRESS)).is_err());
    }
}
