//! Samsung's partition information table (PIT), as a phone in download mode
//! sends it: a 28-byte header, then one 132-byte entry per partition that
//! names it, says where it lives and how download mode writes to it. The
//! layout follows Heimdall's libpit (`libpit/source/libpit.cpp`,
//! `PitData::Unpack`; MIT licence, Benjamin Dobell and Henrik Grimler),
//! read here from its description, not copied.
use crate::{Error, Result};

/// The first word of every PIT.
pub const MAGIC: u32 = 0x1234_9876;
pub const HEADER: usize = 28;
pub const ENTRY: usize = 132;
const NAME: usize = 32;

/// A partition download mode writes through the application processor
/// (everything but the modem's own images).
pub const BINARY_APPLICATION: u32 = 0;
/// The storage a partition is on: eMMC (512-byte blocks) or UFS (4096).
pub const DEVICE_MMC: u32 = 2;
pub const DEVICE_UFS: u32 = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pit {
    /// The header's two names (`com_tar2`, `cpu_bl_id`), as written.
    pub com_tar2: String,
    pub cpu_bl_id: String,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// [`BINARY_APPLICATION`], or 1 for the modem.
    pub binary_type: u32,
    /// [`DEVICE_MMC`], [`DEVICE_UFS`], or older kinds of storage.
    pub device_type: u32,
    /// The number download mode knows the partition by.
    pub identifier: u32,
    pub attributes: u32,
    pub update_attributes: u32,
    /// The first block on eMMC and UFS.
    pub block_size_or_offset: u32,
    pub block_count: u32,
    pub file_offset: u32,
    pub file_size: u32,
    /// The partition's name in download mode (`BOOT`, `RECOVERY`, …).
    pub name: String,
    /// The file in a firmware package that goes into it (`boot.img`).
    pub flash_filename: String,
    pub fota_filename: String,
}

impl Entry {
    /// The partition's size in bytes, where its storage says it (eMMC, UFS).
    pub fn bytes(&self) -> Option<u64> {
        let block = match self.device_type {
            DEVICE_MMC => 512,
            DEVICE_UFS => 4096,
            _ => return None,
        };
        Some(u64::from(self.block_count) * block)
    }
}

impl Pit {
    pub fn parse(bytes: &[u8]) -> Result<Pit> {
        if bytes.len() < HEADER || u32_at(bytes, 0) != MAGIC {
            return Err(Error("not a Samsung PIT"));
        }
        let count = u32_at(bytes, 4) as usize;
        if count > (bytes.len() - HEADER) / ENTRY {
            return Err(Error("the PIT is shorter than its entries"));
        }
        let entries = (0..count)
            .map(|i| {
                let e = &bytes[HEADER + i * ENTRY..][..ENTRY];
                Entry {
                    binary_type: u32_at(e, 0),
                    device_type: u32_at(e, 4),
                    identifier: u32_at(e, 8),
                    attributes: u32_at(e, 12),
                    update_attributes: u32_at(e, 16),
                    block_size_or_offset: u32_at(e, 20),
                    block_count: u32_at(e, 24),
                    file_offset: u32_at(e, 28),
                    file_size: u32_at(e, 32),
                    name: text(&e[36..36 + NAME]),
                    flash_filename: text(&e[36 + NAME..36 + 2 * NAME]),
                    fota_filename: text(&e[36 + 2 * NAME..36 + 3 * NAME]),
                }
            })
            .collect();
        Ok(Pit {
            com_tar2: text(&bytes[8..16]),
            cpu_bl_id: text(&bytes[16..24]),
            entries,
        })
    }

    /// The entry download mode names `name`.
    pub fn find(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

/// A NUL-terminated name in a fixed field.
fn text(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A PIT with `entries` of (identifier, name, file, blocks), all on
    /// eMMC and written by the application processor.
    pub fn synthetic(entries: &[(u32, &str, &str, u32)]) -> Vec<u8> {
        let mut pit = vec![0u8; HEADER + entries.len() * ENTRY];
        pit[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        pit[4..8].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        pit[8..16].copy_from_slice(b"COM_TAR2");
        pit[16..23].copy_from_slice(b"MSM8974");
        for (i, (id, name, file, blocks)) in entries.iter().enumerate() {
            let e = &mut pit[HEADER + i * ENTRY..][..ENTRY];
            e[4..8].copy_from_slice(&DEVICE_MMC.to_le_bytes());
            e[8..12].copy_from_slice(&id.to_le_bytes());
            e[12..16].copy_from_slice(&5u32.to_le_bytes());
            e[24..28].copy_from_slice(&blocks.to_le_bytes());
            e[36..36 + name.len()].copy_from_slice(name.as_bytes());
            e[68..68 + file.len()].copy_from_slice(file.as_bytes());
        }
        pit
    }

    #[test]
    fn entries_carry_names_identifiers_and_sizes() {
        let bytes = synthetic(&[
            (1, "APNHLOS", "NON-HLOS.bin", 0x20000),
            (20, "BOOT", "boot.img", 0x5000),
        ]);
        let pit = Pit::parse(&bytes).unwrap();
        assert_eq!(pit.cpu_bl_id, "MSM8974");
        assert_eq!(pit.com_tar2, "COM_TAR2");
        let boot = pit.find("BOOT").unwrap();
        assert_eq!(boot.identifier, 20);
        assert_eq!(boot.flash_filename, "boot.img");
        assert_eq!(boot.binary_type, BINARY_APPLICATION);
        assert_eq!(boot.bytes(), Some(0x5000 * 512));
        assert!(pit.find("boot").is_none());
    }

    #[test]
    fn a_short_or_foreign_table_is_refused() {
        let mut bytes = synthetic(&[(20, "BOOT", "boot.img", 1)]);
        assert!(Pit::parse(&bytes[..HEADER + ENTRY - 1]).is_err());
        bytes[0] = 0;
        assert!(Pit::parse(&bytes).is_err());
        assert!(Pit::parse(b"short").is_err());
    }

    #[test]
    fn padding_after_the_entries_is_ignored() {
        // Download mode sends the table in 500-byte parts: what follows the
        // last entry is not read.
        let mut bytes = synthetic(&[(20, "BOOT", "boot.img", 1)]);
        bytes.resize(1000, 0xff);
        assert_eq!(Pit::parse(&bytes).unwrap().entries.len(), 1);
    }
}
