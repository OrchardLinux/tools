//! Taking a tool's executable out of its release package, in-process: a
//! UDIF disk image with an HFS+ volume (macOS) or a gzipped tarball (Linux).
use orchard_boards::data::disk_image::DiskImage;
use orchard_cache::source::{FileSource, Source};
use orchard_cache::{Code, Error, Result};
use orchard_flow::assets::{Package, Pin};
use orchard_formats::hfs::{Disk, Volume};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

/// The largest executable accepted out of a package.
const MAX_EXECUTABLE: u64 = 256 << 20;

struct Adapter<S>(S);

impl<S: Source> Disk for Adapter<S> {
    fn size(&self) -> u64 {
        self.0.size()
    }
    fn read(&mut self, offset: u64, len: usize) -> orchard_formats::Result<Vec<u8>> {
        self.0.read_at(offset, len).map_err(|_| orchard_formats::Error("disk image read failed"))
    }
}

/// The bytes of `member` in a verified package file (a DMG or a tarball).
fn read_member(package: &Path, pin: &Pin, member: &str) -> Result<Vec<u8>> {
    let bytes = match pin.package {
        Package::Bare => return Err(Error::new(Code::NotFound, "a bare release file holds nothing else")),
        Package::Dmg => {
            let image = DiskImage::open(FileSource::open(package)?)?;
            // The HFS+ partition; in an image of one volume and no partition
            // map (checkra1n 0.12.4's "whole disk (unknown partition : 0)"),
            // the one there is: the volume's own signature is checked next.
            let parts = image.partitions();
            let part = parts
                .iter()
                .find(|p| p.name.contains("Apple_HFS"))
                .or(match parts {
                    [only] => Some(only),
                    _ => None,
                })
                .cloned()
                .ok_or_else(|| Error::new(Code::Format, "the disk image has no HFS+ volume"))?;
            let mut volume = Volume::open(Adapter(image), part.first_sector * orchard_formats::udif::SECTOR)?;
            volume.read(member)?
        }
        Package::TarGz => {
            let file = std::fs::File::open(package)?;
            let mut tar = Vec::new();
            flate2::read::GzDecoder::new(file).take(MAX_EXECUTABLE * 2).read_to_end(&mut tar)?;
            let archive = orchard_formats::tar::read(&tar)?;
            archive
                .files
                .iter()
                .find(|f| f.path.trim_start_matches("./") == member)
                .map(|f| f.data.to_vec())
                .ok_or_else(|| Error::new(Code::Format, format!("{member} is not in the package")))?
        }
        Package::Deb => {
            let bytes = std::fs::read(package)?;
            let data = ar_member(&bytes, "data.tar.").ok_or_else(|| Error::new(Code::Format, "the .deb has no data archive"))?;
            // dpkg compresses data.tar with xz, gzip or zstd; palera1n uses xz.
            const XZ: &[u8] = &[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00];
            const GZIP: &[u8] = &[0x1f, 0x8b];
            const ZSTD: &[u8] = &[0x28, 0xb5, 0x2f, 0xfd];
            let tar = if data.starts_with(XZ) {
                let mut out = Vec::new();
                lzma_rs::xz_decompress(&mut std::io::Cursor::new(data), &mut out)
                    .map_err(|e| Error::new(Code::Format, format!("the .deb's xz data could not be read: {e}")))?;
                out
            } else if data.starts_with(GZIP) {
                let mut out = Vec::new();
                flate2::read::GzDecoder::new(data).take(MAX_EXECUTABLE * 2).read_to_end(&mut out)?;
                out
            } else if data.starts_with(ZSTD) {
                let mut decoder = ruzstd::decoding::StreamingDecoder::new(data)
                    .map_err(|e| Error::new(Code::Format, format!("the .deb's zstd data could not be read: {e}")))?;
                let mut out = Vec::new();
                std::io::Read::take(&mut decoder, MAX_EXECUTABLE * 2).read_to_end(&mut out)?;
                out
            } else {
                return Err(Error::new(Code::Format, "the .deb's data archive is compressed in a way orchard does not read"));
            };
            let archive = orchard_formats::tar::read(&tar)?;
            archive
                .files
                .iter()
                .find(|f| f.path.trim_start_matches("./") == member)
                .map(|f| f.data.to_vec())
                .ok_or_else(|| Error::new(Code::Format, format!("{member} is not in the package")))?
        }
    };
    if bytes.len() as u64 > MAX_EXECUTABLE {
        return Err(Error::new(Code::Format, "the executable is implausibly large"));
    }
    Ok(bytes)
}

/// The executable's bytes from a verified package file.
pub fn executable(package: &Path, pin: &Pin) -> Result<Vec<u8>> {
    if pin.package == Package::Bare {
        // The release file is the executable; its download was checked.
        return Ok(std::fs::read(package)?);
    }
    let member = pin.member.ok_or_else(|| Error::new(Code::NotFound, "the pin names no executable"))?;
    let bytes = read_member(package, pin, member)?;
    if let Some(expected) = pin.executable_sha256 {
        let actual: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        if actual != expected {
            return Err(Error::new(Code::Format, format!("executable SHA-256 is {actual}, expected {expected}")));
        }
    }
    Ok(bytes)
}

/// The bytes of the first `ar` member whose name starts with `prefix`
/// (a .deb is an ar archive of debian-binary, control.tar.*, data.tar.*).
fn ar_member<'a>(bytes: &'a [u8], prefix: &str) -> Option<&'a [u8]> {
    if !bytes.starts_with(b"!<arch>\n") {
        return None;
    }
    let mut at = 8;
    while at + 60 <= bytes.len() {
        let header = &bytes[at..at + 60];
        if &header[58..60] != b"\x60\x0a" {
            return None;
        }
        let field = |r: std::ops::Range<usize>| std::str::from_utf8(&header[r]).ok().map(str::trim);
        let name = field(0..16)?;
        let size: usize = field(48..58)?.parse().ok()?;
        let start = at + 60;
        let end = start.checked_add(size)?;
        if end > bytes.len() {
            return None;
        }
        if name.trim_end_matches('/').starts_with(prefix) || name.starts_with(prefix) {
            return Some(&bytes[start..end]);
        }
        // Members are padded to an even offset.
        at = end + (end & 1);
    }
    None
}

/// The tool's name: the release file's name up to its first character that
/// is not a letter or digit ("palera1n-linux-arm64.tar.gz", "checkra1n%20beta…").
fn tool_name(pin: &Pin) -> &str {
    let file = pin.asset.rsplit('/').next().unwrap_or(pin.asset);
    match file.split(|c: char| !c.is_ascii_alphanumeric()).next() {
        Some(name) if !name.is_empty() => name,
        _ => "tool",
    }
}

fn write_file(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

/// Unpacks the executable next to the cached package, marked executable,
/// and returns its path. An executable already unpacked is reused. One that
/// loads files from beside it gets a folder of its own, with those files.
/// None of these tools is notarized: what this returns carries no quarantine
/// flag (orchard_cache::quarantine), unpacked now or earlier.
pub fn install(package: &Path, pin: &Pin, dir: &Path) -> Result<PathBuf> {
    let (unpacked, path) = unpack(package, pin, dir)?;
    orchard_cache::quarantine::clear(&unpacked)?;
    Ok(path)
}

/// What [`install`] unpacked (the file or its folder), and the executable.
fn unpack(package: &Path, pin: &Pin, dir: &Path) -> Result<(PathBuf, PathBuf)> {
    std::fs::create_dir_all(dir)?;
    let tool = tool_name(pin);
    let key = format!("{tool}-{}", &pin.sha256[..16]);
    if pin.beside.is_empty() {
        let path = dir.join(&key);
        if !path.is_file() {
            let partial = path.with_extension("partial");
            write_file(&partial, &executable(package, pin)?, 0o755)?;
            std::fs::rename(&partial, &path)?;
        }
        return Ok((path.clone(), path));
    }
    let folder = dir.join(&key);
    if folder.join(tool).is_file() && pin.beside.iter().all(|f| folder.join(f).is_file()) {
        return Ok((folder.clone(), folder.join(tool)));
    }
    let member = pin.member.ok_or_else(|| Error::new(Code::NotFound, "the pin names no executable"))?;
    let partial = dir.join(format!("{key}.partial"));
    let _ = std::fs::remove_dir_all(&partial);
    std::fs::create_dir_all(&partial)?;
    write_file(&partial.join(tool), &executable(package, pin)?, 0o755)?;
    let parent = member.rsplit_once('/').map(|(p, _)| p);
    for file in pin.beside {
        let inside = parent.map_or_else(|| (*file).to_owned(), |p| format!("{p}/{file}"));
        write_file(&partial.join(file), &read_member(package, pin, &inside)?, 0o644)?;
    }
    let _ = std::fs::remove_dir_all(&folder);
    let _ = std::fs::remove_file(&folder);
    std::fs::rename(&partial, &folder)?;
    let path = folder.join(tool);
    Ok((folder, path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_flow::assets::palera1n_pin;

    /// Runs against the release files when they are next to the workspace
    /// (installer-app/), which is how they were checked by hand.
    fn local(name: &str) -> Option<PathBuf> {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../installer-app").join(name);
        p.is_file().then_some(p)
    }

    #[test]
    fn a_bare_tool_is_installed_under_its_own_name() {
        let dir = std::env::temp_dir().join(format!("orchard-tools-install-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let package = dir.join("download");
        std::fs::write(&package, b"#!/bin/sh\n").unwrap();
        for host in [("macos", "aarch64"), ("macos", "x86_64"), ("linux", "aarch64"), ("linux", "x86_64")] {
            let pin = orchard_flow::assets::checkra1n_pin(host.0, host.1).unwrap();
            let path = install(&package, pin, &dir.join("tools")).unwrap();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            assert_eq!(name, format!("checkra1n-{}", &pin.sha256[..16]));
        }
        let pin = palera1n_pin("linux", "x86_64").unwrap();
        assert_eq!(tool_name(pin), "palera1n");
        for host in [("linux", "aarch64"), ("linux", "x86_64")] {
            let pin = orchard_flow::assets::checkra1n_jailbreak_pin(host.0, host.1).unwrap();
            let path = install(&package, pin, &dir.join("tools")).unwrap();
            assert_eq!(path, dir.join("tools").join(format!("checkra1n-{}", &pin.sha256[..16])));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn checkra1n_0_12_4_for_macos_is_named_after_itself() {
        let pin = orchard_flow::assets::checkra1n_jailbreak_pin("macos", "aarch64").unwrap();
        assert_eq!(tool_name(pin), "checkra1n");
    }

    /// The release file, when it is next to the workspace: the executable and
    /// the library it loads from beside it, in a folder of their own.
    #[test]
    fn checkra1n_0_12_4_dmg_yields_the_app_and_its_library() {
        let Some(dmg) = local("checkra1n beta 0.12.4.dmg") else { return };
        let pin = orchard_flow::assets::checkra1n_jailbreak_pin("macos", "aarch64").unwrap();
        let dir = std::env::temp_dir().join(format!("orchard-tools-dmg-{}", std::process::id()));
        let path = install(&dmg, pin, &dir).unwrap();
        assert_eq!(path.file_name().unwrap(), "checkra1n");
        assert_eq!(&std::fs::read(&path).unwrap()[..4], &[0xcf, 0xfa, 0xed, 0xfe]);
        assert!(path.with_file_name("libfatman.dylib").is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn macos_dmg_yields_the_pinned_executable() {
        let Some(dmg) = local("palera1n-macos-universal.dmg") else { return };
        let bytes = executable(&dmg, palera1n_pin("macos", "aarch64").unwrap()).unwrap();
        assert_eq!(&bytes[..4], &[0xca, 0xfe, 0xba, 0xbe]);
    }

    #[test]
    fn linux_tarball_yields_the_pinned_executable() {
        let Some(tgz) = local("palera1n-linux-arm64.tar.gz") else { return };
        let bytes = executable(&tgz, palera1n_pin("linux", "aarch64").unwrap()).unwrap();
        assert_eq!(&bytes[..4], b"\x7fELF");
    }

    #[test]
    fn linux_x86_64_tarball_yields_the_pinned_executable() {
        let Some(tgz) = local("palera1n-linux-x86_64.tar.gz") else { return };
        let bytes = executable(&tgz, palera1n_pin("linux", "x86_64").unwrap()).unwrap();
        assert_eq!(&bytes[..4], b"\x7fELF");
    }

    /// Builds a tiny `ar` archive like a .deb's (debian-binary, control,
    /// data) and checks the data member is found by its prefix, whatever
    /// its neighbours.
    #[test]
    fn ar_member_finds_the_data_archive() {
        fn member(name: &str, data: &[u8]) -> Vec<u8> {
            let mut h = format!("{name:<16}0           0     0     100644  {:<10}", data.len()).into_bytes();
            h.extend_from_slice(b"\x60\x0a");
            assert_eq!(h.len(), 60);
            h.extend_from_slice(data);
            if data.len() % 2 == 1 {
                h.push(b'\n');
            }
            h
        }
        let mut archive = b"!<arch>\n".to_vec();
        archive.extend(member("debian-binary", b"2.0\n")); // odd length, padded
        archive.extend(member("control.tar.xz", b"ctrl"));
        archive.extend(member("data.tar.xz", b"THE DATA"));
        assert_eq!(ar_member(&archive, "data.tar."), Some(&b"THE DATA"[..]));
        assert_eq!(ar_member(&archive, "control.tar."), Some(&b"ctrl"[..]));
        assert_eq!(ar_member(&archive, "nothing."), None);
        assert_eq!(ar_member(b"not an ar archive", "data.tar."), None);
    }

    /// A whole .deb (ar + gzip data.tar) built in process yields the pinned
    /// executable: the Deb path end to end, without needing a real package.
    #[test]
    fn a_deb_with_gzip_data_yields_its_executable() {
        use std::io::Write;
        let exe = b"#!/bin/sh\necho palera1n\n";
        let tar = orchard_formats::tar::write(&[orchard_formats::tar::Entry {
            path: "./var/jb/usr/bin/palera1n",
            mode: 0o755,
            data: exe,
        }])
        .unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&tar).unwrap();
        let data = gz.finish().unwrap();
        let mut member = format!("data.tar.gz     0           0     0     100644  {:<10}", data.len()).into_bytes();
        member.extend_from_slice(b"\x60\x0a");
        let mut archive = b"!<arch>\n".to_vec();
        archive.extend(member);
        archive.extend(&data);
        if data.len() % 2 == 1 {
            archive.push(b'\n');
        }
        let dir = std::env::temp_dir().join(format!("orchard-deb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let deb = dir.join("fake.deb");
        std::fs::write(&deb, &archive).unwrap();
        let pin = Pin {
            os: "ios",
            arch: "aarch64",
            asset: "fake.deb",
            size: archive.len() as u64,
            sha256: "",
            package: Package::Deb,
            member: Some("var/jb/usr/bin/palera1n"),
            executable_sha256: None,
            beside: &[],
        };
        assert_eq!(executable(&deb, &pin).unwrap(), exe);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The real palera1n iOS package, when its path is given: the pinned
    /// executable comes out (the xz path), and its hash matches the pin.
    /// Set ORCHARD_TEST_PALERA1N_DEB to the downloaded .deb to run it.
    #[test]
    fn palera1n_ios_deb_yields_the_pinned_executable() {
        let Some(path) = std::env::var_os("ORCHARD_TEST_PALERA1N_DEB") else { return };
        let pin = palera1n_pin("ios", "aarch64").unwrap();
        let bytes = executable(std::path::Path::new(&path), pin).unwrap();
        // A Mach-O arm64 executable.
        assert_eq!(&bytes[..4], &[0xcf, 0xfa, 0xed, 0xfe]);
    }
}
