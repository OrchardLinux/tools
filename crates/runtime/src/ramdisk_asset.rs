//! The ramdisk route's two programs as a tool of their own: one published
//! file per state of their sources (ramdisk/), in the `ramdisk` release,
//! which only ever gains files, fetched into orchard's cache only when that
//! route runs and checked against the checksum this build pins. The same
//! arrangement as the iPad companion's ([`crate::companion_asset`]), and
//! apart from it: a change to one never builds the other.
//!
//! The file is a zstd-compressed tar archive of ramdisk/out
//! (packaging/ramdisk.sh). The programs carry a fixed slot after a marker,
//! empty when built; packaging writes the pin into it
//! (packaging/set-ramdisk.sh). A build without a pin (cargo build, the
//! tests) takes the programs built in its checkout (ramdisk/out), or a
//! folder given (`--ramdisk-files DIR`).
use crate::release::Receipt;
use orchard_cache::{Code, Error, Result};
use std::path::{Path, PathBuf};

/// Where the programs are published.
pub const RELEASE: &str = "https://github.com/OrchardLinux/tools/releases/download/ramdisk";
/// What packaging/set-ramdisk.sh looks for: unique in each binary.
pub const MARKER: &[u8; 24] = b"@@ORCHARD-RAMDISK-SLOT@@";
/// The pin's room after the marker, padded with NUL bytes.
pub const SLOT: usize = 160;
/// The starter that goes into Apple's restore ramdisk, and the full program
/// put there once it runs: their names in the archive and in a folder.
pub const STARTER: &str = "orchard-ramdisk-starter";
pub const FULL: &str = "orchard-ramdisk";
/// The one program of the 32-bit chips (ramdisk/arm32/resize.c), which
/// takes the place of Apple's restore program in the ramdisk.
pub const ARM32: &str = "orchard-resize32";

#[used]
static STAMP: [u8; 24 + SLOT] = {
    let mut stamp = [0u8; 24 + SLOT];
    let mut i = 0;
    while i < MARKER.len() {
        stamp[i] = MARKER[i];
        i += 1;
    }
    stamp
};

/// The published programs a build takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    /// The file's name in the `ramdisk` release.
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}

impl Pin {
    /// `NAME BYTES SHA256`, as packaging writes it.
    pub fn parse(text: &str) -> Option<Pin> {
        let mut parts = text.split_whitespace();
        let (name, bytes, sha256) = (parts.next()?, parts.next()?, parts.next()?);
        let plain = name.starts_with("orchard-ramdisk-") && name.ends_with(".tar.zst") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b));
        let hash = sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit());
        let bytes = bytes.parse().ok()?;
        (parts.next().is_none() && plain && hash).then(|| Pin { name: name.to_owned(), bytes, sha256: sha256.to_ascii_lowercase() })
    }

    pub fn receipt(&self) -> Receipt {
        Receipt { url: format!("{RELEASE}/{}", self.name), bytes: self.bytes, sha256: self.sha256.clone(), expanded_bytes: None }
    }
}

/// The programs this program was packaged with, if it was.
pub fn pinned() -> Option<Pin> {
    // Read at run time, from the file as packaging left it: never the empty
    // slot the compiler saw.
    let stamp = unsafe { std::ptr::read_volatile(&STAMP) };
    let slot = &stamp[MARKER.len()..];
    let end = slot.iter().position(|&b| b == 0).unwrap_or(SLOT);
    Pin::parse(std::str::from_utf8(&slot[..end]).ok()?)
}

/// Without a pin: the programs built in this program's checkout, if they are.
pub fn checkout() -> Option<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ramdisk/out");
    (pinned().is_none() && dir.join(STARTER).is_file() && dir.join(FULL).is_file()).then_some(dir)
}

/// The same for the 32-bit chips' program.
pub fn checkout_arm32() -> Option<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ramdisk/out");
    (pinned().is_none() && dir.join(ARM32).is_file()).then_some(dir)
}

/// Why there are no programs to take.
pub fn missing() -> Error {
    Error::new(Code::NotFound, "this build of Orchard pins no programs for the ramdisk route (a development build)")
        .hint("build them with ramdisk/build.sh (--ramdisk-files DIR takes them built elsewhere)")
}

/// The starter and the full program in a folder.
pub fn from_dir(dir: &Path) -> Result<(Vec<u8>, Vec<u8>)> {
    let read = |name: &str| std::fs::read(dir.join(name)).map_err(|e| Error::new(Code::NotFound, format!("{}: {e}", dir.join(name).display())));
    Ok((read(STARTER)?, read(FULL)?))
}

/// The 32-bit chips' program in a folder.
pub fn arm32_from_dir(dir: &Path) -> Result<Vec<u8>> {
    std::fs::read(dir.join(ARM32)).map_err(|e| Error::new(Code::NotFound, format!("{}: {e}", dir.join(ARM32).display())))
}

/// The 32-bit chips' program in the published archive (its tar).
pub fn arm32_from_archive(tar: &[u8]) -> Result<Vec<u8>> {
    let archive = orchard_formats::tar::read(tar)?;
    archive.files.iter().find(|f| f.path == ARM32).map(|f| f.data.to_vec()).ok_or_else(|| Error::new(Code::Format, format!("the ramdisk route's programs: no {ARM32}")))
}

/// The starter and the full program in the published archive (its tar).
pub fn from_archive(tar: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let archive = orchard_formats::tar::read(tar)?;
    let file = |name: &str| {
        archive.files.iter().find(|f| f.path == name).map(|f| f.data.to_vec()).ok_or_else(|| Error::new(Code::Format, format!("the ramdisk route's programs: no {name}")))
    };
    Ok((file(STARTER)?, file(FULL)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn a_pin_names_a_published_file() {
        let pin = Pin::parse(&format!("orchard-ramdisk-0123456789abcdef.tar.zst 40000 {SHA}\n")).unwrap();
        assert_eq!(pin.receipt().url, format!("{RELEASE}/orchard-ramdisk-0123456789abcdef.tar.zst"));
        // The companion's pin is not one, nor a path.
        for bad in ["", &format!("orchard-companion-a.tar.zst 1 {SHA}"), &format!("../orchard-ramdisk-a.tar.zst 1 {SHA}"), "orchard-ramdisk-a.tar.zst 1"] {
            assert_eq!(Pin::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_unpackaged_build_pins_nothing() {
        assert_eq!(pinned(), None);
    }

    #[test]
    fn the_archive_holds_both_programs() {
        let entries = [orchard_formats::tar::Entry { path: FULL, mode: 0o755, data: b"full" }, orchard_formats::tar::Entry { path: STARTER, mode: 0o755, data: b"starter" }];
        let tar = orchard_formats::tar::write(&entries).unwrap();
        assert_eq!(from_archive(&tar).unwrap(), (b"starter".to_vec(), b"full".to_vec()));
        assert!(from_archive(&orchard_formats::tar::write(&entries[..1]).unwrap()).is_err());
    }

    /// The 32-bit chips' program comes out of the same archive; one packed
    /// before it was added has none, and says so.
    #[test]
    fn the_archive_holds_the_32_bit_program() {
        let entry = |path, data| orchard_formats::tar::Entry { path, mode: 0o755, data };
        let entries = [entry(FULL, b"full"), entry(STARTER, b"starter"), entry(ARM32, b"resize32")];
        let tar = orchard_formats::tar::write(&entries).unwrap();
        assert_eq!(arm32_from_archive(&tar).unwrap(), b"resize32".to_vec());
        assert_eq!(from_archive(&tar).unwrap(), (b"starter".to_vec(), b"full".to_vec()));
        let before = arm32_from_archive(&orchard_formats::tar::write(&entries[..2]).unwrap()).unwrap_err();
        assert!(before.message.contains("no orchard-resize32"), "{}", before.message);
    }
}
