//! The iPad companion as a tool: its own published file, fetched into
//! orchard's cache only when the storage split needs it (the palera1n
//! overlay, the Dopamine or Amethyst helper app, checkra1n's helper), and
//! checked against the checksum this build pins, like palera1n.
//!
//! The file is a zstd-compressed tar archive of companion/out
//! (packaging/companion-pack.sh), published once per state of its sources in
//! the `companion` release, which only ever gains files: its name carries
//! the companion's source key (packaging/build-key.sh companion), so a name
//! is never published twice with other contents.
//!
//! Which one a build takes is not compiled in: the programs carry a fixed
//! slot after a marker, empty when built, and packaging writes the pin into
//! it (packaging/set-companion.sh) as it writes the version. The build key
//! covers the companion's sources, so a build key names exactly one
//! companion. A build without a pin (cargo build, the tests) takes the
//! companion built in its checkout (companion/out), or `orchard app --companion DIR`.
use crate::release::Receipt;
use orchard_cache::{Code, Error, Result};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Where the companions are published.
pub const RELEASE: &str = "https://github.com/OrchardLinux/tools/releases/download/companion";
/// What packaging/set-companion.sh looks for: unique in each binary.
pub const MARKER: &[u8; 26] = b"@@ORCHARD-COMPANION-SLOT@@";
/// The pin's room after the marker, padded with NUL bytes.
pub const SLOT: usize = 160;

#[used]
static STAMP: [u8; 26 + SLOT] = {
    let mut stamp = [0u8; 26 + SLOT];
    let mut i = 0;
    while i < MARKER.len() {
        stamp[i] = MARKER[i];
        i += 1;
    }
    stamp
};

/// The published companion a build takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    /// The file's name in the `companion` release.
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}

impl Pin {
    /// `NAME BYTES SHA256`, as packaging writes it.
    pub fn parse(text: &str) -> Option<Pin> {
        let mut parts = text.split_whitespace();
        let (name, bytes, sha256) = (parts.next()?, parts.next()?, parts.next()?);
        let plain = name.starts_with("orchard-companion-") && name.ends_with(".tar.zst") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b));
        let hash = sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit());
        let bytes = bytes.parse().ok()?;
        (parts.next().is_none() && plain && hash).then(|| Pin { name: name.to_owned(), bytes, sha256: sha256.to_ascii_lowercase() })
    }

    pub fn receipt(&self) -> Receipt {
        Receipt { url: format!("{RELEASE}/{}", self.name), bytes: self.bytes, sha256: self.sha256.clone(), expanded_bytes: None }
    }
}

/// The companion this program was packaged with, if it was.
pub fn pinned() -> Option<Pin> {
    // Read at run time, from the file as packaging left it: never the empty
    // slot the compiler saw.
    let stamp = unsafe { std::ptr::read_volatile(&STAMP) };
    let slot = &stamp[MARKER.len()..];
    let end = slot.iter().position(|&b| b == 0).unwrap_or(SLOT);
    Pin::parse(std::str::from_utf8(&slot[..end]).ok()?)
}

/// Without a pin: the companion built in this program's checkout, if there is one.
pub fn checkout() -> Option<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../companion/out");
    (pinned().is_none() && dir.join("orchard-companion").is_file()).then_some(dir)
}

/// Why there is no companion to take.
pub fn missing() -> Error {
    Error::new(Code::NotFound, "this build of Orchard pins no iPad companion (a development build)")
        .hint("build it with companion/build.sh (orchard app --companion DIR takes one built elsewhere)")
}

/// A companion built into a directory as the archive packaging publishes:
/// every file, sorted by path.
pub fn archive_of_dir(dir: &Path) -> Result<Vec<u8>> {
    fn files(dir: &Path, root: &Path, out: &mut Vec<(String, Vec<u8>)>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                files(&path, root, out)?;
            } else {
                out.push((path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), std::fs::read(&path)?));
            }
        }
        Ok(())
    }
    let mut list = Vec::new();
    files(dir, dir, &mut list)?;
    list.sort();
    let entries: Vec<orchard_formats::tar::Entry> = list.iter().map(|(p, d)| orchard_formats::tar::Entry { path: p, mode: 0o644, data: d }).collect();
    Ok(orchard_formats::tar::write(&entries)?)
}

/// The tar archive inside the published, zstd-compressed file.
pub fn unpack(packed: &[u8]) -> Result<Vec<u8>> {
    let fail = |e: &dyn std::fmt::Display| Error::new(Code::Format, format!("the iPad companion: {e}"));
    let mut archive = Vec::new();
    ruzstd::decoding::StreamingDecoder::new(packed).map_err(|e| fail(&e))?.read_to_end(&mut archive).map_err(|e| fail(&e))?;
    Ok(archive)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn a_pin_names_a_published_file() {
        let pin = Pin::parse(&format!("orchard-companion-0123456789abcdef.tar.zst 4475893 {SHA}\n")).unwrap();
        assert_eq!(pin.bytes, 4475893);
        assert_eq!(pin.receipt().url, format!("{RELEASE}/orchard-companion-0123456789abcdef.tar.zst"));
        assert_eq!(pin.receipt().sha256, SHA);
        for bad in ["", "orchard-companion-a.tar.zst 1", &format!("../x.tar.zst 1 {SHA}"), &format!("orchard-companion-a.tar.zst x {SHA}"), &format!("orchard-companion-a.tar.zst 1 {SHA} more"), "orchard-companion-a.tar.zst 1 abc"] {
            assert_eq!(Pin::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_unpackaged_build_pins_nothing() {
        assert_eq!(pinned(), None);
    }

    #[test]
    fn the_published_archive_unpacks() {
        let tar = orchard_formats::tar::write(&[orchard_formats::tar::Entry { path: "orchard-companion", mode: 0o644, data: b"helper" }]).unwrap();
        let mut packed = Vec::new();
        ruzstd::encoding::compress(tar.as_slice(), &mut packed, ruzstd::encoding::CompressionLevel::Fastest);
        assert_eq!(unpack(&packed).unwrap(), tar);
        assert!(unpack(b"not zstd").is_err());
    }

    #[test]
    fn a_directory_is_archived_like_the_published_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("OrchardCompanion.app")).unwrap();
        std::fs::write(dir.path().join("orchard-companion"), b"helper").unwrap();
        std::fs::write(dir.path().join("OrchardCompanion.app/Info.plist"), b"plist").unwrap();
        let tar = archive_of_dir(dir.path()).unwrap();
        let archive = orchard_formats::tar::read(&tar).unwrap();
        let paths: Vec<&str> = archive.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["OrchardCompanion.app/Info.plist", "orchard-companion"]);
    }

    /// Run by `packaging_sets_the_pin` in a patched copy of this test
    /// program: prints what that copy pins.
    #[test]
    fn print_pin() {
        if std::env::var_os("ORCHARD_COMPANION_PRINT").is_some() {
            println!("pin={:?}", pinned().map(|p| (p.name, p.bytes, p.sha256)));
        }
    }

    /// packaging/set-companion.sh on a built program, as packaging runs it.
    #[test]
    fn packaging_sets_the_pin() {
        use std::process::Command;
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/set-companion.sh");
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("program");
        std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
        let pin = format!("orchard-companion-0123456789abcdef.tar.zst 42 {SHA}");
        assert!(Command::new("bash").arg(&script).arg(&pin).arg(&copy).status().unwrap().success());
        // macOS runs only validly signed arm64 code: packaging signs after.
        if cfg!(target_os = "macos") {
            assert!(Command::new("codesign").args(["--force", "--sign", "-"]).arg(&copy).status().unwrap().success());
        }
        let out = Command::new(&copy)
            .args(["--exact", "companion_asset::tests::print_pin", "--nocapture", "--test-threads=1"])
            .env("ORCHARD_COMPANION_PRINT", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains(&format!("pin=Some((\"orchard-companion-0123456789abcdef.tar.zst\", 42, \"{SHA}\"))")), "{stdout}");
        // Not a pin: refused, nothing written.
        assert!(!Command::new("bash").arg(&script).arg("not a pin").arg(&copy).status().unwrap().success());
    }
}
