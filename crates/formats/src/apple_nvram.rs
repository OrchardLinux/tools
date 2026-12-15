//! Apple's NVRAM store on iPhones and iPads: the settings iBoot reads at
//! every start (`auto-boot`, `boot-args` and the rest), as iBoot keeps them
//! on the device's storage and hands them to the kernel in the device tree
//! (`/chosen/nvram-proxy-data`).
//!
//! One bank is a run of CHRP NVRAM partitions, each with a 16-byte header:
//! signature, header checksum, length in 16-byte units (little-endian) and
//! a 12-byte name. The first is Apple's own header partition (signature
//! 0x5A, name `nvram`, 32 bytes): the Adler-32 of the rest of the bank at
//! 0x10 and a generation counter at 0x14, both little-endian. The settings
//! are the partition named `common`: NUL-terminated `name=value` entries,
//! zeros after the last. Read on an iPad 6 (its NVMe namespace 5) and in
//! an iPhone XR's device tree.

/// The header partition's signature.
const APPLE_SIGNATURE: u8 = 0x5a;
const HEADER: usize = 16;
const CHECKSUM_AT: usize = 0x10;
const GENERATION_AT: usize = 0x14;

/// What is wrong with a bank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Not Apple's header partition at the start.
    NotNvram,
    /// The bank's Adler-32 doesn't match its contents.
    Checksum,
    /// A partition header's own checksum doesn't match, or its length runs
    /// past the bank.
    Partition(usize),
    /// No partition named `common`.
    NoCommon,
    /// The settings would not fit in `common`.
    Full,
    /// A name or value iBoot could not read back: empty, with `=` in the
    /// name, or with a NUL.
    Invalid,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotNvram => f.write_str("not an Apple NVRAM bank"),
            Error::Checksum => f.write_str("the NVRAM bank's checksum does not match"),
            Error::Partition(at) => write!(f, "the NVRAM partition at {at:#x} is damaged"),
            Error::NoCommon => f.write_str("the NVRAM bank has no common partition"),
            Error::Full => f.write_str("the NVRAM settings would not fit"),
            Error::Invalid => f.write_str("not a setting NVRAM can hold"),
        }
    }
}

impl std::error::Error for Error {}

/// One bank, checked: its bytes and where `common` lies in them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bank {
    bytes: Vec<u8>,
    /// The `common` partition's contents, after its header.
    common: std::ops::Range<usize>,
}

/// The CHRP header checksum: the header's bytes but the checksum's own,
/// summed with the carry added back in.
fn header_checksum(header: &[u8]) -> u8 {
    let mut sum = 0u8;
    for (i, &b) in header[..HEADER].iter().enumerate() {
        if i == 1 {
            continue;
        }
        let (next, carry) = sum.overflowing_add(b);
        sum = next.wrapping_add(u8::from(carry));
    }
    sum
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &byte in chunk {
            a += u32::from(byte);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

impl Bank {
    /// Checks a whole bank: Apple's header, its Adler-32 and every
    /// partition header up to the end.
    pub fn parse(bytes: &[u8]) -> Result<Bank, Error> {
        if bytes.len() < 2 * HEADER || bytes.len() % HEADER != 0 || bytes[0] != APPLE_SIGNATURE || &bytes[4..10] != b"nvram\0" {
            return Err(Error::NotNvram);
        }
        if adler32(&bytes[GENERATION_AT..]) != le32(bytes, CHECKSUM_AT) {
            return Err(Error::Checksum);
        }
        let mut common = None;
        let mut at = 0;
        while at < bytes.len() {
            let header = &bytes[at..at + HEADER];
            let units = usize::from(u16::from_le_bytes([header[2], header[3]]));
            if header_checksum(header) != header[1] || units == 0 || at + units * HEADER > bytes.len() {
                return Err(Error::Partition(at));
            }
            let name = header[4..HEADER].split(|&b| b == 0).next().unwrap_or_default();
            if name == b"common" && common.is_none() {
                common = Some(at + HEADER..at + units * HEADER);
            }
            at += units * HEADER;
        }
        let common = common.ok_or(Error::NoCommon)?;
        Ok(Bank { bytes: bytes.to_vec(), common })
    }

    /// The bank's generation counter.
    pub fn generation(&self) -> u32 {
        le32(&self.bytes, GENERATION_AT)
    }

    /// The `common` entries, in order, as `name=value` byte strings.
    fn entries(&self) -> Vec<&[u8]> {
        self.bytes[self.common.clone()].split(|&b| b == 0).take_while(|e| !e.is_empty()).collect()
    }

    /// One setting's value.
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.entries().into_iter().find_map(|entry| entry.strip_prefix(name.as_bytes())?.strip_prefix(b"="))
    }

    /// Sets one setting, in its place if it is there, else after the last.
    /// The other entries keep their bytes and order; the generation goes up
    /// by one and the checksum is made again. Nothing changes on an error.
    pub fn set(&mut self, name: &str, value: &str) -> Result<(), Error> {
        if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') {
            return Err(Error::Invalid);
        }
        let new = format!("{name}={value}").into_bytes();
        let mut found = false;
        let mut entries: Vec<Vec<u8>> = Vec::new();
        for entry in self.entries() {
            let ours = entry.strip_prefix(name.as_bytes()).is_some_and(|rest| rest.starts_with(b"="));
            // A name set twice is iBoot's to sort out: only the first changes.
            if ours && !found {
                found = true;
                entries.push(new.clone());
            } else {
                entries.push(entry.to_vec());
            }
        }
        if !found {
            entries.push(new);
        }
        let mut common: Vec<u8> = entries
            .into_iter()
            .flat_map(|mut e| {
                e.push(0);
                e
            })
            .collect();
        // A zero byte must follow the last entry.
        if common.len() >= self.common.len() {
            return Err(Error::Full);
        }
        common.resize(self.common.len(), 0);
        self.bytes[self.common.clone()].copy_from_slice(&common);
        let generation = self.generation().wrapping_add(1);
        self.bytes[GENERATION_AT..GENERATION_AT + 4].copy_from_slice(&generation.to_le_bytes());
        let checksum = adler32(&self.bytes[GENERATION_AT..]);
        self.bytes[CHECKSUM_AT..CHECKSUM_AT + 4].copy_from_slice(&checksum.to_le_bytes());
        Ok(())
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A partition header with its checksum.
    fn partition(signature: u8, units: u16, name: &str) -> Vec<u8> {
        let mut h = vec![signature, 0];
        h.extend_from_slice(&units.to_le_bytes());
        let mut n = name.as_bytes().to_vec();
        n.resize(12, 0);
        h.extend_from_slice(&n);
        h[1] = header_checksum(&h);
        h
    }

    /// An 8 KiB bank as an iPad 6 has it: Apple's header, `common` of 2 KiB
    /// and the free rest, with made-up settings.
    fn bank(entries: &[&str]) -> Vec<u8> {
        let mut b = partition(APPLE_SIGNATURE, 2, "nvram");
        b.resize(0x20, 0);
        b[GENERATION_AT..GENERATION_AT + 4].copy_from_slice(&0x751u32.to_le_bytes());
        b.extend(partition(0x70, 0x80, "common"));
        let mut common: Vec<u8> = entries.iter().flat_map(|e| e.bytes().chain([0])).collect();
        common.resize(0x800 - HEADER, 0);
        b.extend(common);
        b.extend(partition(0x7f, (0x2000 - 0x820) / 16, "wwwwwwwwwwww"));
        b.resize(0x2000, 0);
        let sum = adler32(&b[GENERATION_AT..]);
        b[CHECKSUM_AT..CHECKSUM_AT + 4].copy_from_slice(&sum.to_le_bytes());
        b
    }

    #[test]
    fn adler32_and_the_header_checksum() {
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
        // The XR's header partition as its device tree has it: 5a 82 02 00 "nvram".
        let mut h = vec![0x5a, 0x82, 0x02, 0x00];
        h.extend_from_slice(b"nvram\0\0\0\0\0\0\0");
        assert_eq!(header_checksum(&h), 0x82);
    }

    #[test]
    fn reads_and_sets_a_setting_in_place() {
        let mut b = Bank::parse(&bank(&["boot-args=", "auto-boot=true", "backlight-level=0x5a"])).unwrap();
        assert_eq!(b.get("auto-boot"), Some(&b"true"[..]));
        b.set("auto-boot", "false").unwrap();
        assert_eq!(b.generation(), 0x752);
        let again = Bank::parse(b.bytes()).unwrap();
        assert_eq!(again.get("auto-boot"), Some(&b"false"[..]));
        assert_eq!(again.entries(), [&b"boot-args="[..], b"auto-boot=false", b"backlight-level=0x5a"]);
        // Only `common` and the header's checksum and generation changed.
        let before = bank(&["boot-args=", "auto-boot=true", "backlight-level=0x5a"]);
        let changed: Vec<usize> = (0..before.len()).filter(|&i| before[i] != b.bytes()[i]).collect();
        assert!(changed.iter().all(|&i| (0x10..0x18).contains(&i) || (0x30..0x820).contains(&i)), "{changed:x?}");
    }

    #[test]
    fn a_missing_setting_goes_after_the_last() {
        let mut b = Bank::parse(&bank(&["boot-args="])).unwrap();
        b.set("auto-boot", "false").unwrap();
        assert_eq!(Bank::parse(b.bytes()).unwrap().entries(), [&b"boot-args="[..], b"auto-boot=false"]);
    }

    #[test]
    fn a_damaged_bank_is_refused() {
        let good = bank(&["auto-boot=true"]);
        let mut flipped = good.clone();
        flipped[0x40] ^= 1;
        assert_eq!(Bank::parse(&flipped), Err(Error::Checksum));
        let mut other = good.clone();
        other[4] = b'x';
        assert_eq!(Bank::parse(&other), Err(Error::NotNvram));
        assert_eq!(Bank::parse(&[0u8; 0x2000]), Err(Error::NotNvram));
        // A partition header whose own checksum is off.
        let mut header = good.clone();
        header[0x21] ^= 1;
        let sum = adler32(&header[GENERATION_AT..]);
        header[CHECKSUM_AT..CHECKSUM_AT + 4].copy_from_slice(&sum.to_le_bytes());
        assert_eq!(Bank::parse(&header), Err(Error::Partition(0x20)));
    }

    #[test]
    fn a_full_common_or_a_bad_name_changes_nothing() {
        let long = format!("x={}", "a".repeat(0x800 - HEADER - 3));
        let mut b = Bank::parse(&bank(&[&long])).unwrap();
        let before = b.clone();
        assert_eq!(b.set("auto-boot", "false"), Err(Error::Full));
        assert_eq!(b.set("a=b", "c"), Err(Error::Invalid));
        assert_eq!(b, before);
    }
}
