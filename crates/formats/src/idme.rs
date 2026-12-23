//! Amazon's IDME: a device's own data (serial number, Wi-Fi and Bluetooth
//! addresses, …) at the start of its eMMC's boot1.
//!
//! The layout, as the Fire TV Stick (2nd generation, tank) has it (our
//! unit's backup, 2026-12-20; R0rt1z2's idmelib, BSD-3-Clause, for the
//! names): `beefdeed`, a 4-byte version (`2.1`), a little-endian item count,
//! then the items, each a 16-byte NUL-padded name, its data's size, an
//! exportable flag and a permission word (little-endian u32 each), then the
//! data, the next item at a 4-byte boundary. On tank `mac_addr` and
//! `bt_mac_addr` are 12 hexadecimal digits in a 16-byte field, in the order
//! the address is written (Fire OS's btmac.sh adds the colons in that order).
use crate::{Error, Result};

pub const MAGIC: &[u8; 8] = b"beefdeed";
/// What Amazon reserves for it: 30 blocks of 512 bytes (idmelib).
pub const SIZE: usize = 30 * 512;
const DESCRIPTOR: usize = 28;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub name: String,
    pub exportable: u32,
    pub permission: u32,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Idme {
    pub version: String,
    pub items: Vec<Item>,
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The IDME at the start of `data` (boot1's first [`SIZE`] bytes).
pub fn parse(data: &[u8]) -> Result<Idme> {
    if data.len() < 16 || &data[..8] != MAGIC {
        return Err(Error("no IDME (beefdeed) at the start of boot1"));
    }
    let version = &data[8..12];
    let version = String::from_utf8_lossy(&version[..version.iter().position(|&b| b == 0).unwrap_or(4)]).into_owned();
    let count = le32(data, 12).unwrap() as usize;
    if count > 256 {
        return Err(Error("the IDME claims more items than it can hold"));
    }
    let mut items = Vec::with_capacity(count);
    let mut at = 16usize;
    for _ in 0..count {
        let descriptor = data.get(at..at + DESCRIPTOR).ok_or(Error("an IDME item runs past its data"))?;
        let name = &descriptor[..16];
        let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(16)];
        if name.is_empty() || !name.iter().all(|b| b.is_ascii_graphic()) {
            return Err(Error("an IDME item has no plain name"));
        }
        let size = le32(descriptor, 16).unwrap() as usize;
        let start = at + DESCRIPTOR;
        let body = start
            .checked_add(size)
            .and_then(|end| data.get(start..end))
            .ok_or(Error("an IDME item runs past its data"))?;
        items.push(Item {
            name: String::from_utf8_lossy(name).into_owned(),
            exportable: le32(descriptor, 20).unwrap(),
            permission: le32(descriptor, 24).unwrap(),
            data: body.to_vec(),
        });
        at = (start + size).next_multiple_of(4);
    }
    Ok(Idme { version, items })
}

impl Idme {
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.items.iter().find(|i| i.name == name).map(|i| i.data.as_slice())
    }

    /// The address in item `name` (12 hexadecimal digits, then NULs), in
    /// its written order; None when the item is missing, empty or no
    /// usable address (all zero, all ones, or a multicast one).
    pub fn address(&self, name: &str) -> Option<[u8; 6]> {
        address(self.get(name)?)
    }
}

fn address(field: &[u8]) -> Option<[u8; 6]> {
    let text = &field[..field.iter().position(|&b| b == 0).unwrap_or(field.len())];
    if text.len() != 12 {
        return None;
    }
    let mut out = [0u8; 6];
    for (i, pair) in text.chunks(2).enumerate() {
        out[i] = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    let usable = out != [0; 6] && out != [0xff; 6] && out[0] & 1 == 0;
    usable.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An IDME the shape of tank's, with made-up values.
    pub(crate) fn sample(items: &[(&str, &[u8], usize)]) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(b"2.1\0");
        out.extend_from_slice(&(items.len() as u32).to_le_bytes());
        for (name, data, size) in items {
            let mut descriptor = name.as_bytes().to_vec();
            descriptor.resize(16, 0);
            out.extend_from_slice(&descriptor);
            for word in [*size as u32, 1, 0x124] {
                out.extend_from_slice(&word.to_le_bytes());
            }
            let mut body = data.to_vec();
            body.resize(*size, 0);
            out.extend_from_slice(&body);
            out.resize(out.len().next_multiple_of(4), 0);
        }
        out.resize(SIZE, 0xff);
        out
    }

    #[test]
    fn items_and_addresses_as_tank_keeps_them() {
        let data = sample(&[
            ("board_id", b"0123456789abcdef", 16),
            ("mac_addr", b"a0b1c2d3e4f5", 16),
            ("bt_mac_addr", b"A0B1C2D3E4F6", 16),
            ("bootmode", b"1", 4),
            ("odd", b"xyz", 3),
            ("after_odd", b"ok", 2),
        ]);
        let idme = parse(&data).unwrap();
        assert_eq!(idme.version, "2.1");
        assert_eq!(idme.items.len(), 6);
        assert_eq!(idme.items[0].permission, 0x124);
        assert_eq!(idme.address("mac_addr"), Some([0xa0, 0xb1, 0xc2, 0xd3, 0xe4, 0xf5]));
        assert_eq!(idme.address("bt_mac_addr"), Some([0xa0, 0xb1, 0xc2, 0xd3, 0xe4, 0xf6]));
        assert_eq!(idme.get("after_odd"), Some(&b"ok"[..]), "items after an odd size start at 4 bytes");
        assert_eq!(idme.address("serial"), None);
    }

    #[test]
    fn unusable_addresses_are_none() {
        for text in [&b"000000000000"[..], b"ffffffffffff", b"010203040506", b"a0b1c2d3e4", b"a0b1c2d3e4fg"] {
            let idme = parse(&sample(&[("mac_addr", text, 16)])).unwrap();
            assert_eq!(idme.address("mac_addr"), None, "{}", String::from_utf8_lossy(text));
        }
    }

    #[test]
    fn anything_else_is_refused() {
        assert!(parse(b"EMMC_BOOT\0\0\0\0\0\0\0").is_err());
        let mut short = sample(&[("mac_addr", b"a0b1c2d3e4f5", 16)]);
        short.truncate(16 + 20);
        assert!(parse(&short).is_err());
        let mut lying = sample(&[]);
        lying[12..16].copy_from_slice(&5000u32.to_le_bytes());
        assert!(parse(&lying).is_err());
    }
}
