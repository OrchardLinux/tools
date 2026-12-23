//! MediaTek's SEJ, the SoC's crypto engine with its hardware key, as
//! commands for a register window (orchard's `orchard-emmc mmio`: `w ADDR
//! VALUE`, `r ADDR`, `p ADDR MASK MS`).
//!
//! The sequence is what Amazon's preloader for the Fire TV Stick (2nd
//! generation) runs (Fire OS 5.2.9.5, preloader_prod.img, loaded at
//! 0x200d00): set-up at 0x2155e0 (the key registers cleared, 0x04 = 2,
//! 0x0c = 0x110, 0x08 = 2, the four words at 0x40, then three blocks of the
//! table at 0x21aaf0 each through the engine, again 0x08 = 2 and the words
//! at 0x40, then the mode in 0x04 and 0x0c = 0), the run at 0x2156f8 (each
//! 16 bytes into 0x10..0x1c as little-endian words, 0x08 = 1, wait for bit
//! 15 of 0x08, the result from 0x50..0x5c), and the end at 0x215778
//! (0x08 = 2, the key registers cleared).
//!
//! Provenance: this sequence and its table are written from Amazon's own
//! 5.2.9.5 preloader (the code at 0x2155e0, 0x2156f8 and 0x215778, the
//! table at 0x21aaf0). amonet's brom-payload (GPLv2) only pointed to the
//! method of the RPMB key ([`crate::rpmb::key_input`]: the CID twice,
//! encrypted, byte order reversed); none of its code is used.
const INIT_WORDS: [u32; 4] = [0x9ed4_0400, 0x00e8_84a1, 0xe3f0_83bd, 0x2f4e_6d8a];
/// The preloader's table at 0x21aaf0 (file offset 0x1a5f0).
const TABLE: [u32; 12] = [
    0x2d44_bb70,
    0xa744_d227,
    0xd0a9_864b,
    0x83ff_c244,
    0x7ec8_266b,
    0x43e8_0fb2,
    0x01a6_348a,
    0x2067_f9a0,
    0x5453_6405,
    0xd546_a6b1,
    0x1cc3_ec3a,
    0xde37_7a83,
];
/// The mode the preloader's set-up takes for a non-zero argument (3), the
/// one amonet's RPMB key uses.
pub const ENCRYPT: u32 = 3;
/// How long one block may take.
const POLL_MS: u32 = 100;

fn write(out: &mut String, base: u32, register: u32, value: u32) {
    out.push_str(&format!("w {:#x} {value:#x}\n", base + register));
}

fn block(out: &mut String, base: u32, words: &[u32]) {
    for (i, word) in words.iter().enumerate() {
        write(out, base, 0x10 + 4 * i as u32, *word);
    }
    write(out, base, 0x08, 1);
    out.push_str(&format!("p {:#x} 0x8000 {POLL_MS}\n", base + 0x08));
}

fn clear_key(out: &mut String, base: u32) {
    for register in (0x20..0x40).step_by(4) {
        write(out, base, register, 0);
    }
}

/// The commands that run `input` (a multiple of 16 bytes) through the
/// engine at `base` in `mode`, reading each result block (4 `r` lines per
/// 16 bytes, in order).
pub fn script(base: u32, mode: u32, input: &[u8]) -> crate::Result<String> {
    if input.is_empty() || !input.len().is_multiple_of(16) {
        return Err(crate::Error("the SEJ engine takes whole 16-byte blocks"));
    }
    let mut out = String::new();
    clear_key(&mut out, base);
    write(&mut out, base, 0x04, 2);
    write(&mut out, base, 0x0c, 0x110);
    write(&mut out, base, 0x08, 2);
    for (i, word) in INIT_WORDS.iter().enumerate() {
        write(&mut out, base, 0x40 + 4 * i as u32, *word);
    }
    for words in TABLE.chunks(4) {
        block(&mut out, base, words);
    }
    write(&mut out, base, 0x08, 2);
    for (i, word) in INIT_WORDS.iter().enumerate() {
        write(&mut out, base, 0x40 + 4 * i as u32, *word);
    }
    write(&mut out, base, 0x04, mode);
    write(&mut out, base, 0x0c, 0);
    for chunk in input.chunks(16) {
        let words: Vec<u32> = chunk.chunks(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect();
        block(&mut out, base, &words);
        for register in [0x50, 0x54, 0x58, 0x5c] {
            out.push_str(&format!("r {:#x}\n", base + register));
        }
    }
    write(&mut out, base, 0x08, 2);
    clear_key(&mut out, base);
    Ok(out)
}

/// The engine's result from what the script printed: one `0x%08x` word a
/// line, stored little-endian as the preloader stores them.
pub fn result(printed: &str, bytes: usize) -> crate::Result<Vec<u8>> {
    let words: Vec<u32> = printed
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.trim().strip_prefix("0x").and_then(|h| u32::from_str_radix(h, 16).ok()))
        .collect::<Option<_>>()
        .ok_or(crate::Error("the register window printed something that is no word"))?;
    if words.len() * 4 != bytes {
        return Err(crate::Error("the register window printed another number of words than the script reads"));
    }
    Ok(words.iter().flat_map(|w| w.to_le_bytes()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_is_the_preloaders_sequence() {
        let script = script(0x1000_a000, ENCRYPT, &[0x11; 32]).unwrap();
        let lines: Vec<&str> = script.lines().collect();
        // Key registers cleared, then the set-up words.
        assert_eq!(lines[0], "w 0x1000a020 0x0");
        assert_eq!(lines[8..11], ["w 0x1000a004 0x2", "w 0x1000a00c 0x110", "w 0x1000a008 0x2"]);
        assert_eq!(lines[11], "w 0x1000a040 0x9ed40400");
        // Three table blocks through the engine.
        assert_eq!(lines[15], "w 0x1000a010 0x2d44bb70");
        assert_eq!(lines[19..21], ["w 0x1000a008 0x1", "p 0x1000a008 0x8000 100"]);
        assert_eq!(script.matches("p 0x1000a008").count(), 3 + 2);
        assert!(script.contains("w 0x1000a004 0x3\nw 0x1000a00c 0x0\n"));
        // The input as little-endian words, each block read back from 0x50..0x5c.
        assert!(script.contains("w 0x1000a010 0x11111111"));
        assert_eq!(script.matches("r 0x1000a050").count(), 2);
        assert!(script.ends_with("w 0x1000a008 0x2\nw 0x1000a020 0x0\nw 0x1000a024 0x0\nw 0x1000a028 0x0\nw 0x1000a02c 0x0\nw 0x1000a030 0x0\nw 0x1000a034 0x0\nw 0x1000a038 0x0\nw 0x1000a03c 0x0\n"));
        assert!(super::script(0x1000_a000, ENCRYPT, &[0; 20]).is_err());
    }

    #[test]
    fn the_result_is_the_words_little_endian() {
        assert_eq!(result("0x04030201\n0x08070605\n", 8).unwrap(), [1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(result("0x04030201\n", 8).is_err());
        assert!(result("nonsense\n", 4).is_err());
    }
}
