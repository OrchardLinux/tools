//! The A9 camera ISP's set-files (sensor tuning), which iOS keeps as arrays
//! in H6ISP.mediacapture in the dyld shared cache.
//!
//! The image's set-file selector is one switch over the sensor. Each case
//! stores the array's address and size, then the name it would load the
//! set-file from instead:
//!
//! ```text
//! adrp xP, array@PAGE ; add xP, xP, array@PAGEOFF ; str xP, [x0]
//! movz wS, #size      ; str wS, [x0, #8]
//! adrp xN, name@PAGE  ; add xN, xN, name@PAGEOFF
//! ```
//!
//! with the name `/usr/local/share/firmware/isp/<module>.dat`, such as
//! `9611_01XX`. A set-file is found by that name, so no address is needed.
use crate::dyld_cache::{Cache, Reader};
use crate::{Error, Result};

/// The image holding the selector and the arrays.
pub const IMAGE: &str = "/System/Library/MediaCapture/H6ISP.mediacapture";
/// The smallest and largest set-file the kernel's driver loads.
pub const MIN_SIZE: u64 = 0x14;
pub const MAX_SIZE: u64 = 0x20000;
/// How many instructions before the name's the array's address and size are
/// looked for.
const WINDOW: usize = 8;

/// The set-file of `module` (`9611_01XX`): the one array the selector
/// pairs with that module's name, inside the image's data, starting with
/// the module's id and version in BCD. Callers check its hash.
///
/// Only the image's header, code and own strings and the array itself are
/// read, so a cache that is read lazily costs little more than those.
pub fn from_dyld_cache<R: Reader>(
    cache: &mut Cache<R>,
    module: &str,
) -> std::result::Result<Vec<u8>, R::Error> {
    let magic = magic(module)?;
    let name = format!("/usr/local/share/firmware/isp/{module}.dat");
    let image = cache.image(IMAGE)?;
    let header = cache.macho(image)?;
    let text = header
        .sections
        .iter()
        .find(|s| s.segment == "__TEXT" && s.name == "__text")
        .ok_or(Error("H6ISP has no __TEXT,__text"))?;
    let words: Vec<u32> = cache
        .bytes(text.addr, text.size)?
        .as_chunks::<4>()
        .0
        .iter()
        .map(|w| u32::from_le_bytes(*w))
        .collect();
    let pc = |i: usize| text.addr + 4 * i as u64;
    // The name is one of the image's own strings: addresses elsewhere are
    // not read at all.
    let own = |target: u64| {
        header
            .sections
            .iter()
            .any(|s| s.addr <= target && target < s.addr.saturating_add(s.size))
    };
    let mut found = Vec::new();
    for i in 0..words.len().saturating_sub(1) {
        let Some(target) = address(words[i], words[i + 1], pc(i)) else {
            continue;
        };
        if !own(target.1) || !cache.c_string_is(target.1, &name) {
            continue;
        }
        let start = i.saturating_sub(WINDOW);
        if let Some(entry) = entry(&words[start..i], pc(start)) {
            found.push(entry);
        }
    }
    let [(pointer, size)] = found.as_slice() else {
        return Err(match found.len() {
            0 => Error("H6ISP's set-file selector has no case for this module"),
            _ => Error("H6ISP's set-file selector has several cases for this module"),
        }
        .into());
    };
    let (pointer, size) = (*pointer, u64::from(*size));
    if !(MIN_SIZE..=MAX_SIZE).contains(&size) {
        return Err(Error("set-file size is out of range").into());
    }
    let end = pointer
        .checked_add(size)
        .ok_or(Error("set-file wraps around"))?;
    if !header.sections.iter().any(|s| {
        s.segment.starts_with("__DATA") && s.addr <= pointer && end <= s.addr.saturating_add(s.size)
    }) {
        return Err(Error("set-file is not inside one of H6ISP's data sections").into());
    }
    let bytes = cache.bytes(pointer, size)?;
    if bytes[..3] != magic {
        return Err(Error("set-file does not start with its module's id and version").into());
    }
    Ok(bytes)
}

/// The first three bytes of a module's set-file: its four-digit id and
/// two-digit version in BCD. `module` is as in the name, `9611_01XX`.
pub fn magic(module: &str) -> Result<[u8; 3]> {
    let b = module.as_bytes();
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    if b.len() != 9 || !digits(0..4) || b[4] != b'_' || !digits(5..7) || &b[7..] != b"XX" {
        return Err(Error("a set-file module is named like 9611_01XX"));
    }
    let bcd = |hi: u8, lo: u8| (hi - b'0') << 4 | (lo - b'0');
    Ok([bcd(b[0], b[1]), bcd(b[2], b[3]), bcd(b[5], b[6])])
}

/// The array's address and size a case stores, from the instructions
/// before its name: `str xP, [x0]` after an ADRP+ADD into xP, and
/// `str wS, [x0, #8]` after a MOVZ into wS.
fn entry(window: &[u32], base: u64) -> Option<(u64, u32)> {
    let (mut pointer, mut size) = (None, None);
    for (j, &w) in window.iter().enumerate() {
        if let Some(p) = store(w, 0xf900_0000) {
            pointer = (0..j.saturating_sub(1)).rev().find_map(|k| {
                address(window[k], window[k + 1], base + 4 * k as u64).filter(|(r, _)| *r == p)
            });
        } else if let Some(s) = store(w, 0xb900_0800) {
            size = window[..j]
                .iter()
                .rev()
                .find_map(|&k| movz(k).filter(|(r, _)| *r == s));
        }
    }
    Some((pointer?.1, size?.1))
}

/// The address an ADRP and the ADD after it form, with their register.
fn address(first: u32, second: u32, pc: u64) -> Option<(u32, u64)> {
    let (rd, page) = adrp(first, pc)?;
    let (d, n, imm) = add(second)?;
    (d == rd && n == rd).then(|| (rd, page.wrapping_add(imm)))
}

/// `adrp xd, label`: the register and the page it addresses.
fn adrp(w: u32, pc: u64) -> Option<(u32, u64)> {
    if w & 0x9f00_0000 != 0x9000_0000 {
        return None;
    }
    let imm = ((w >> 5) & 0x7ffff) << 2 | (w >> 29) & 3;
    // 21 bits, signed, in pages.
    let pages = i64::from((imm << 11) as i32 >> 11);
    Some((w & 31, (pc & !0xfff).wrapping_add_signed(pages << 12)))
}

/// `add xd, xn, #imm` (64-bit, unshifted): destination, source, immediate.
fn add(w: u32) -> Option<(u32, u32, u64)> {
    let imm = u64::from((w >> 10) & 0xfff);
    (w & 0xffc0_0000 == 0x9100_0000).then_some((w & 31, (w >> 5) & 31, imm))
}

/// `movz wd, #imm` (unshifted): the register and the value.
fn movz(w: u32) -> Option<(u32, u32)> {
    (w & 0xffe0_0000 == 0x5280_0000).then_some((w & 31, (w >> 5) & 0xffff))
}

/// The source register of a store to `[x0]` at the offset `base` encodes.
fn store(w: u32, base: u32) -> Option<u32> {
    (w & !31 == base).then_some(w & 31)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dyld_cache::build;

    fn adrp_to(rd: u32, pc: u64, target: u64) -> u32 {
        let pages = ((target & !0xfff) as i64 - (pc & !0xfff) as i64) >> 12;
        let imm = (pages as u32) & 0x1f_ffff;
        0x9000_0000 | (imm & 3) << 29 | (imm >> 2) << 5 | rd
    }
    fn add_imm(rd: u32, rn: u32, imm: u32) -> u32 {
        0x9100_0000 | imm << 10 | rn << 5 | rd
    }
    fn movz_w(rd: u32, imm: u32) -> u32 {
        0x5280_0000 | imm << 5 | rd
    }
    const STR_X: u32 = 0xf900_0000;
    const STR_W8: u32 = 0xb900_0800;
    const NOP: u32 = 0xd503_201f;

    #[test]
    fn decodes_the_instructions() {
        // adrp x8, 0x1f7b98000 at 0x1c26d7544; and a page backwards.
        let w = adrp_to(8, 0x1c26d7544, 0x1f7b98123);
        assert_eq!(adrp(w, 0x1c26d7544), Some((8, 0x1f7b98000)));
        assert_eq!(adrp(adrp_to(3, 0x5000, 0x2fff), 0x5000), Some((3, 0x2000)));
        // adr (bit 31 clear) is not adrp.
        assert_eq!(adrp(w & 0x7fff_ffff, 0x1000), None);
        assert_eq!(add(add_imm(8, 8, 0x123)), Some((8, 8, 0x123)));
        // Shifted (lsl #12) and 32-bit adds are not taken.
        assert_eq!(add(add_imm(8, 8, 1) | 1 << 22), None);
        assert_eq!(add(add_imm(8, 8, 1) & 0x7fff_ffff), None);
        assert_eq!(movz(movz_w(9, 0x9f3c)), Some((9, 0x9f3c)));
        assert_eq!(movz(movz_w(9, 1) | 1 << 21), None, "shifted");
        assert_eq!(movz(movz_w(9, 1) | 1 << 31), None, "64-bit");
        assert_eq!(store(STR_X | 8, STR_X), Some(8));
        assert_eq!(store(STR_W8 | 9, STR_W8), Some(9));
        // str x8, [x1] and str w9, [x0, #4] are other stores.
        assert_eq!(store(STR_X | 1 << 5 | 8, STR_X), None);
        assert_eq!(store(0xb900_0400 | 9, STR_W8), None);
        let pc = 0x4000;
        assert_eq!(
            address(adrp_to(2, pc, 0x9abc), add_imm(2, 2, 0xabc), pc),
            Some((2, 0x9abc))
        );
        assert_eq!(
            address(adrp_to(2, pc, 0x9abc), add_imm(3, 2, 0xabc), pc),
            None
        );
    }

    #[test]
    fn module_magic_is_bcd() {
        assert_eq!(magic("9611_01XX").unwrap(), [0x96, 0x11, 0x01]);
        assert_eq!(magic("1422_01XX").unwrap(), [0x14, 0x22, 0x01]);
        assert_eq!(magic("4413_02XX").unwrap(), [0x44, 0x13, 0x02]);
        for bad in [
            "9611_01",
            "9611-01XX",
            "961a_01XX",
            "9611_01xx",
            "/9611_01XX",
            "",
        ] {
            assert!(magic(bad).is_err(), "{bad}");
        }
    }

    const TEXT: u64 = 0x1_0000_1000;
    const STRINGS: u64 = 0x1_0000_2000;
    const DATA: u64 = 0x1_8000_0000;

    /// An H6ISP whose header and code are in one file and its data in
    /// another, with a case per (module, size, array offset, magic).
    fn cache(cases: &[(&str, u32, u64, [u8; 4])], extra: &[u32]) -> (Vec<u8>, Vec<u8>) {
        let mut strings = Vec::new();
        let mut code = vec![NOP];
        for (module, size, offset, _) in cases {
            let name_at = STRINGS + strings.len() as u64;
            strings.extend(format!("/usr/local/share/firmware/isp/{module}.dat\0").bytes());
            let pc = |code: &Vec<u32>| TEXT + 4 * code.len() as u64;
            let array = DATA + offset;
            code.push(adrp_to(8, pc(&code), array));
            code.push(add_imm(8, 8, (array & 0xfff) as u32));
            code.push(STR_X | 8);
            code.push(movz_w(9, *size));
            code.push(STR_W8 | 9);
            code.push(adrp_to(1, pc(&code), name_at));
            code.push(add_imm(1, 1, (name_at & 0xfff) as u32));
            code.push(NOP);
        }
        code.extend(extra);
        let mut data = vec![0u8; 0x4000];
        for (_, _, offset, magic) in cases {
            data[*offset as usize..][..4].copy_from_slice(magic);
        }
        let code: Vec<u8> = code.iter().flat_map(|w| w.to_le_bytes()).collect();
        let header = macho(code.len() as u64, strings.len() as u64, data.len() as u64);
        let base = TEXT - 0x1000;
        let mut text = header;
        text.resize(0x1000, 0);
        text.extend(&code);
        text.resize(0x2000, 0);
        text.extend(&strings);
        let one = build::file(&[(base, 0x1000, &text)], &[(IMAGE, base)]);
        let two = build::file(&[(DATA, 0x1000, &data)], &[(IMAGE, base)]);
        (one, two)
    }

    /// A Mach-O header with __TEXT (__text, __cstring) and __DATA (__data).
    fn macho(text: u64, strings: u64, data: u64) -> Vec<u8> {
        let segment = |name: &str, addr: u64, sections: &[(&str, u64, u64)]| {
            let mut c = Vec::new();
            c.extend(0x19u32.to_le_bytes());
            c.extend((72 + 80 * sections.len() as u32).to_le_bytes());
            let mut n = [0u8; 16];
            n[..name.len()].copy_from_slice(name.as_bytes());
            c.extend(n);
            c.extend(addr.to_le_bytes());
            c.extend([0u8; 32]);
            c.extend((sections.len() as u32).to_le_bytes());
            c.extend(0u32.to_le_bytes());
            for (section, addr, size) in sections {
                let mut s = [0u8; 80];
                s[..section.len()].copy_from_slice(section.as_bytes());
                s[16..16 + name.len()].copy_from_slice(name.as_bytes());
                s[32..40].copy_from_slice(&addr.to_le_bytes());
                s[40..48].copy_from_slice(&size.to_le_bytes());
                c.extend(s);
            }
            c
        };
        let commands = [
            segment(
                "__TEXT",
                TEXT - 0x1000,
                &[("__text", TEXT, text), ("__cstring", STRINGS, strings)],
            ),
            segment("__DATA", DATA, &[("__data", DATA, data)]),
        ]
        .concat();
        let mut h = Vec::new();
        for w in [
            0xfeed_facfu32,
            0x0100_000c,
            0,
            6,
            2,
            commands.len() as u32,
            0,
            0,
        ] {
            h.extend(w.to_le_bytes());
        }
        h.extend(commands);
        h
    }

    #[test]
    fn finds_each_set_file_by_its_name() {
        let cases = [
            ("9611_01XX", 0x100, 0x1000, [0x96, 0x11, 0x01, 0x11]),
            ("1422_01XX", 0x80, 0x2000, [0x14, 0x22, 0x01, 0x10]),
        ];
        let (one, two) = cache(&cases, &[]);
        let mut both = Cache::new(vec![&one[..], &two[..]]).unwrap();
        let rear = from_dyld_cache(&mut both, "9611_01XX").unwrap();
        assert_eq!(rear.len(), 0x100);
        assert_eq!(rear[..4], [0x96, 0x11, 0x01, 0x11]);
        let front = from_dyld_cache(&mut both, "1422_01XX").unwrap();
        assert_eq!((front.len(), front[0]), (0x80, 0x14));
        assert!(from_dyld_cache(&mut both, "9613_03XX").is_err());
        // Without the file holding the data, the array can't be read.
        let mut text_only = Cache::new(vec![&one[..]]).unwrap();
        assert!(from_dyld_cache(&mut text_only, "9611_01XX").is_err());
    }

    #[test]
    fn checks_size_place_and_magic() {
        let fails = |case: (&str, u32, u64, [u8; 4]), module: &str| {
            let (one, two) = cache(&[case], &[]);
            from_dyld_cache(&mut Cache::new(vec![&one[..], &two[..]]).unwrap(), module)
                .unwrap_err()
                .0
        };
        let good = [0x96, 0x11, 0x01, 0x11];
        assert_eq!(
            fails(("9611_01XX", 0x10, 0x1000, good), "9611_01XX"),
            "set-file size is out of range"
        );
        // Past the end of __data.
        assert_eq!(
            fails(("9611_01XX", 0x2000, 0x3000, good), "9611_01XX"),
            "set-file is not inside one of H6ISP's data sections"
        );
        assert_eq!(
            fails(
                ("9611_01XX", 0x100, 0x1000, [0x96, 0x11, 0x03, 0x09]),
                "9611_01XX"
            ),
            "set-file does not start with its module's id and version"
        );
        assert_eq!(
            fails(("9611_01XX", 0x100, 0x1000, good), "9611"),
            "a set-file module is named like 9611_01XX"
        );
    }

    #[test]
    fn reads_an_ios_12_cache_of_one_file() {
        // iOS 12 keeps code, strings and data in one file, with the older
        // header.
        let cases = [("5690_01XX", 0x100, 0x1000, [0x56, 0x90, 0x01, 0x11])];
        let (one, two) = cache(&cases, &[]);
        let (text, data) = (&one[0x1000..], &two[0x1000..]);
        let single = build::old_file(
            &[(TEXT - 0x1000, 0x1000, text), (DATA, 0x4000, data)],
            &[(IMAGE, TEXT - 0x1000)],
        );
        let mut cache = Cache::new(vec![&single[..]]).unwrap();
        let setfile = from_dyld_cache(&mut cache, "5690_01XX").unwrap();
        assert_eq!(
            (setfile.len(), &setfile[..4]),
            (0x100, &[0x56, 0x90, 0x01, 0x11][..])
        );
    }

    #[test]
    fn a_name_needs_exactly_one_case() {
        let good = [0x96, 0x11, 0x01, 0x11];
        let (one, two) = cache(
            &[
                ("9611_01XX", 0x100, 0x1000, good),
                ("9611_01XX", 0x100, 0x1000, good),
            ],
            &[],
        );
        let e = from_dyld_cache(
            &mut Cache::new(vec![&one[..], &two[..]]).unwrap(),
            "9611_01XX",
        )
        .unwrap_err();
        assert_eq!(
            e.0,
            "H6ISP's set-file selector has several cases for this module"
        );
    }
}
