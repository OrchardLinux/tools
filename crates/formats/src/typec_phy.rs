//! The USB3 PHY SRAM patch of the A12Z's Type-C PHY, for Linux's ausb
//! driver (`apple/t8027-usb3-sram.bin`), from AppleT8027TypeCPhy's tunable
//! tables. Port of Paul Praschl's a12z-linux `firmware/usb3-sram.py`.
//!
//! The kext's `__TEXT.__const` holds the tables one after the other, each a
//! list of `{u32 offset, u32 width, u32 mask, u32 value}` closed by an entry
//! of all ones: 16 per-lane tables, one of the PHY's common block and one of
//! its last registers. They are found by that shape, not by address; which
//! SRAM window each table writes is the kext's code, so it is listed here per
//! kext. The output is records of a little-endian u16 byte offset, a u16
//! count and that many u16 values, for the 32-bit registers at offset,
//! offset + 4, ...: one record per run of consecutive registers.
use crate::kernelcache::Kernelcache;
use crate::{Error, Result};
use std::collections::BTreeMap;

/// The kexts this version knows, with the SRAM offset each of their tables
/// writes, in the tables' order.
const KEXTS: &[(&str, &[u16])] = &[(
    "com.apple.driver.AppleT8027TypeCPhy",
    &[
        0x0000, 0x0400, 0x0800, 0x0c00, 0x1000, 0x1400, 0x1800, 0x1c00, 0x2000, 0x2400, 0x2800,
        0x2c00, 0x3000, 0x3400, 0x3800, 0x3c00, 0x4000, 0x5c00,
    ],
)];

/// The bundle ids `sram` accepts.
pub fn kexts() -> impl Iterator<Item = &'static str> {
    KEXTS.iter().map(|(bundle, _)| *bundle)
}

/// A table's register writes: SRAM offset in its window, value.
type Writes = Vec<(u32, u16)>;

const ENTRY: usize = 16;
const END: [u8; ENTRY] = [0xff; ENTRY];
/// Each table writes registers inside one window of this many bytes.
const WINDOW: u32 = 0x400;

/// `typec-phy-sram-from-kernelcache@1`: the SRAM patch from the tables of
/// the kext with bundle id `bundle`.
pub fn sram(kc: &Kernelcache<'_>, bundle: &str) -> Result<Vec<u8>> {
    let bases = KEXTS
        .iter()
        .find(|(b, _)| *b == bundle)
        .map(|(_, bases)| *bases)
        .ok_or(Error("unknown Type-C PHY kext"))?;
    let sections = kc.kext(bundle)?;
    let constant = kc.section("__TEXT", "__const", &sections)?;
    from_const(kc.read(constant.addr, constant.size)?, bases)
}

/// The patch from a kext's `__TEXT.__const`, whose tables write at `bases`.
fn from_const(constant: &[u8], bases: &[u16]) -> Result<Vec<u8>> {
    let tables = tables(constant)?;
    if tables.len() != bases.len() {
        return Err(Error(
            "the kext's Type-C PHY tables are not the ones this version knows",
        ));
    }
    let mut registers = BTreeMap::new();
    for (table, &base) in tables.iter().zip(bases) {
        for &(offset, value) in table {
            if registers.insert(u32::from(base) + offset, value).is_some() {
                return Err(Error("a Type-C PHY table writes one register twice"));
            }
        }
    }
    Ok(pack(&registers))
}

/// The one chain of adjacent tables in `constant`: every run of entries
/// between two end entries whose every entry is an SRAM write (a 16-bit
/// value, all of it written, to a word in the window), as `(offset, value)`.
fn tables(constant: &[u8]) -> Result<Vec<Writes>> {
    let word = |at: usize| u32::from_le_bytes(constant[at..at + 4].try_into().unwrap());
    let ends: Vec<usize> = (0..constant.len().saturating_sub(ENTRY - 1))
        .step_by(4)
        .filter(|&at| constant[at..at + ENTRY] == END)
        .collect();
    // (start, end entry, writes) of each table found.
    let mut found: Vec<(usize, usize, Writes)> = Vec::new();
    for pair in ends.windows(2) {
        let (start, end) = (pair[0] + ENTRY, pair[1]);
        if end <= start || (end - start) % ENTRY != 0 {
            continue;
        }
        let writes: Option<Writes> = (start..end)
            .step_by(ENTRY)
            .map(|at| {
                let (offset, width, mask, value) =
                    (word(at), word(at + 4), word(at + 8), word(at + 12));
                let write = width == 4 && mask == 0xffff && offset < WINDOW && offset % 4 == 0;
                write.then_some((offset, u16::try_from(value).ok()?))
            })
            .collect();
        if let Some(writes) = writes {
            found.push((start, end, writes));
        }
    }
    if found.is_empty() {
        return Err(Error("the kext has no Type-C PHY tables"));
    }
    if found.windows(2).any(|w| w[1].0 != w[0].1 + ENTRY) {
        return Err(Error("the kext's Type-C PHY tables are not one chain"));
    }
    Ok(found.into_iter().map(|(_, _, writes)| writes).collect())
}

/// Records of runs of consecutive registers: u16 offset, u16 count, values.
fn pack(registers: &BTreeMap<u32, u16>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut run: Vec<u16> = Vec::new();
    let mut start = 0u32;
    let mut flush = |start: u32, run: &mut Vec<u16>| {
        if !run.is_empty() {
            out.extend((start as u16).to_le_bytes());
            out.extend((run.len() as u16).to_le_bytes());
            out.extend(run.drain(..).flat_map(u16::to_le_bytes));
        }
    };
    for (&offset, &value) in registers {
        if run.is_empty() || offset != start + 4 * run.len() as u32 {
            flush(start, &mut run);
            start = offset;
        }
        run.push(value);
    }
    flush(start, &mut run);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(offset: u32, width: u32, mask: u32, value: u32) -> Vec<u8> {
        [offset, width, mask, value]
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect()
    }

    /// A `__const` with something before the tables (another kind of
    /// table, closed the same way) and after them.
    fn constant(tables: &[&[(u32, u32)]]) -> Vec<u8> {
        let mut out = vec![0u8; 8];
        out.extend(entry(0x104, 4, 1, 1));
        out.extend(entry(0x148, 4, 0x7bfff, 0x40808));
        out.extend(END);
        for table in tables {
            for &(offset, value) in *table {
                out.extend(entry(offset, 4, 0xffff, value));
            }
            out.extend(END);
        }
        out.extend([0x1c, 0, 0, 0, 2, 0, 0, 0]);
        out
    }

    #[test]
    fn packs_runs_of_consecutive_registers_across_tables() {
        let c = constant(&[&[(0x3f8, 0x11), (0x3fc, 0x22)], &[(0, 0x33), (8, 0x44)]]);
        let out = from_const(&c, &[0, 0x400]).unwrap();
        assert_eq!(
            out,
            [
                0xf8, 0x03, 3, 0, 0x11, 0, 0x22, 0, 0x33, 0, // 0x3f8..0x400
                0x08, 0x04, 1, 0, 0x44, 0, // 0x408
            ]
        );
    }

    #[test]
    fn refuses_tables_it_does_not_know() {
        let two: &[&[(u32, u32)]] = &[&[(0, 1)], &[(0, 2)]];
        // Another number of tables than the kext's list.
        assert!(from_const(&constant(two), &[0]).is_err());
        // A value wider than the 16 bits written: not a table at all.
        assert!(from_const(&constant(&[&[(0, 0x1_0000)], &[(0, 2)]]), &[0, 0x400]).is_err());
        // One register twice.
        assert!(from_const(&constant(two), &[0, 0]).is_err());
        assert!(from_const(&constant(&[&[(4, 1), (4, 2)]]), &[0]).is_err());
        // Tables that are not adjacent.
        let mut gap = constant(&[&[(0, 1)]]);
        gap.extend(entry(0, 4, 0xffff, 2));
        gap.extend([0; 4]);
        gap.extend(END);
        gap.extend(entry(0, 4, 0xffff, 3));
        gap.extend(END);
        assert!(tables(&gap).is_err());
        assert!(from_const(&[0; 64], &[0]).is_err());
    }
}
