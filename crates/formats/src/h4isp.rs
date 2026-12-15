//! Camera firmware in the iOS 8 H4ISPServices image in the armv7s dyld shared cache.
use crate::{Error, Result};

const IMAGE: &[u8] = b"/System/Library/PrivateFrameworks/H4ISPServices.framework/H4ISPServices\0";
const FIRMWARE_SIZE: usize = 0x158004;
const LC_SEGMENT: u32 = 1;

// H4ISPServices' module selector supplies these offsets and lengths within H4ISPSETFILE.
// The gaps between modules are alignment padding, which the driver must not receive.
const SETFILES: &[(&str, usize, usize)] = &[
    ("8111_01XX", 0x00000, 0x831c),
    ("8112_01XX", 0x09000, 0x831c),
    ("8121_01XX", 0x12000, 0x831c),
    ("8122_01XX", 0x1b000, 0x831c),
    ("8411_01XX", 0x24000, 0x839c),
    ("8421_01XX", 0x2d000, 0x839c),
    ("8413_01XX", 0x36000, 0x839c),
    ("8423_01XX", 0x3f000, 0x839c),
    ("5213_01XX", 0x48000, 0x7690),
    ("5212_01XX", 0x50000, 0x7690),
    ("5223_01XX", 0x58000, 0x7690),
    ("5222_01XX", 0x60000, 0x7690),
    ("6921_01XX", 0x68000, 0x7764),
    ("6922_01XX", 0x70000, 0x7764),
    ("6521_01XX", 0x78000, 0x7764),
    ("6522_01XX", 0x80000, 0x7764),
    ("1011_04XX", 0x88000, 0x4efc),
    ("1032_04XX", 0x8d000, 0x4efc),
    ("1031_04XX", 0x92000, 0x4efc),
    ("0011_01XX", 0x97000, 0x4840),
    ("0022_02XX", 0x9c000, 0x4840),
    ("2111_01XX", 0xa1000, 0x4840),
    ("2122_02XX", 0xa6000, 0x4840),
    ("0211_01XX", 0xab000, 0x4840),
    ("0221_01XX", 0xb0000, 0x4840),
    ("0222_02XX", 0xb5000, 0x4840),
    ("4413_02XX", 0xba000, 0x583c),
    ("4441_02XX", 0xc0000, 0x583c),
    ("7651_01XX", 0xc6000, 0x578c),
    ("7652_01XX", 0xcc000, 0x578c),
    ("7653_01XX", 0xd2000, 0x578c),
];

fn word(data: &[u8], offset: usize) -> Result<u32> {
    let bytes = data
        .get(offset..offset + 4)
        .ok_or(Error("truncated H4ISPServices header"))?;
    Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
}

fn quad(record: &[u8], offset: usize) -> u64 {
    // All callers have a complete 32-byte dyld record.
    u64::from_le_bytes(record[offset..offset + 8].try_into().unwrap())
}

fn span(data: &[u8], start: u64, len: u64) -> Result<&[u8]> {
    let end = start
        .checked_add(len)
        .filter(|&n| n <= data.len() as u64)
        .ok_or(Error("H4ISPServices range outside its file"))?;
    Ok(&data[start as usize..end as usize])
}

/// The two sections retained from the cache, shared by every output of this input.
pub struct Services {
    firmware: Vec<u8>,
    setfiles: Vec<u8>,
}

impl Services {
    pub fn from_cache(cache: &[u8]) -> Result<Self> {
        if !cache.starts_with(b"dyld_v1  armv7s\0") {
            return Err(Error("expected an armv7s dyld shared cache"));
        }
        let records = |at| -> Result<_> {
            let start = u64::from(word(cache, at)?);
            let count = u64::from(word(cache, at + 4)?);
            Ok(span(cache, start, count * 32)?.chunks_exact(32))
        };
        let images = records(0x18)?;
        let mut header = None;
        for image in images {
            let path = word(image, 24)? as usize;
            if cache.get(path..).is_some_and(|s| s.starts_with(IMAGE))
                && header.replace(quad(image, 0)).is_some()
            {
                return Err(Error("duplicate H4ISPServices image"));
            }
        }
        let header = header.ok_or(Error("no H4ISPServices in the dyld cache"))?;
        let mappings = records(0x10)?;
        let read = |addr: u64, len: u64| {
            for mapping in mappings.clone() {
                let Some(delta) = addr.checked_sub(quad(mapping, 0)) else {
                    continue;
                };
                if delta
                    .checked_add(len)
                    .is_some_and(|end| end <= quad(mapping, 8))
                {
                    let off = quad(mapping, 16)
                        .checked_add(delta)
                        .ok_or(Error("bad dyld mapping"))?;
                    return span(cache, off, len);
                }
            }
            Err(Error("H4ISPServices address outside dyld mappings"))
        };

        let mh = read(header, 28)?;
        if word(mh, 0)? != 0xfeedface || word(mh, 4)? != 12 {
            return Err(Error("expected a 32-bit ARM H4ISPServices image"));
        }
        let size = u64::from(word(mh, 20)?);
        let mut commands = &read(header, 28 + size)?[28..];
        let (mut firmware, mut setfiles) = (None, None);
        for _ in 0..word(mh, 16)? {
            let len = word(commands, 4)? as usize;
            if len < 8 || len > commands.len() {
                return Err(Error("bad H4ISPServices load command size"));
            }
            let (cmd, rest) = commands.split_at(len);
            commands = rest;
            if word(cmd, 0)? != LC_SEGMENT {
                continue;
            }
            let count = u64::from(word(cmd, 48)?);
            let sections = span(cmd, 56, count * 68)?;
            if &cmd[8..24] != b"__DATA\0\0\0\0\0\0\0\0\0\0" {
                continue;
            }
            for section in sections.chunks_exact(68) {
                let slot = match &section[..16] {
                    b"H4ISPFIRMWARE\0\0\0" => &mut firmware,
                    b"H4ISPSETFILE\0\0\0\0" => &mut setfiles,
                    _ => continue,
                };
                let bytes = read(u64::from(word(section, 32)?), u64::from(word(section, 36)?))?;
                if slot.replace(bytes).is_some() {
                    return Err(Error("duplicate H4ISPServices section"));
                }
            }
        }
        let firmware = firmware.ok_or(Error("missing H4ISPFIRMWARE"))?;
        if firmware.len() != FIRMWARE_SIZE || &firmware[0x1040..0x1043] != b"adc" {
            return Err(Error("bad H4ISPFIRMWARE size or header"));
        }
        let setfiles = setfiles.ok_or(Error("missing H4ISPSETFILE"))?;
        if setfiles.len() != 0xd778c {
            return Err(Error("bad H4ISPSETFILE size"));
        }
        Ok(Self {
            firmware: firmware.to_vec(),
            setfiles: setfiles.to_vec(),
        })
    }

    /// The firmware when the module is omitted, otherwise the named sensor module's set-file.
    pub fn output(&self, module: Option<&str>) -> Result<&[u8]> {
        let Some(module) = module else {
            return Ok(&self.firmware);
        };
        let &(name, offset, len) = SETFILES
            .iter()
            .find(|&&(name, _, _)| name == module)
            .ok_or(Error("unknown H4ISP set-file module"))?;
        let bytes = span(&self.setfiles, offset as u64, len as u64)?;
        // The three bytes are the two sensor/module bytes and the revision in the iOS name.
        let header = [0, 2, 5].map(|i| u8::from_str_radix(&name[i..i + 2], 16).unwrap());
        if !bytes.starts_with(&header) {
            return Err(Error("H4ISP set-file header disagrees with module name"));
        }
        Ok(bytes)
    }
}
