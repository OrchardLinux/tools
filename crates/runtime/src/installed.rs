//! The m1n1 that starts a 32-bit board's installed system, kept on this
//! computer per device.
//!
//! A 32-bit board starts tethered: every start sends m1n1 from this computer,
//! and only a build that reads the system's boot entries (`architecture arm`)
//! can start it. The release a system came from carries that build; the
//! device can't tell which release it was before an m1n1 runs on it. So each
//! install or launch that takes a release's m1n1 for a device keeps a copy of
//! it here, under the device's ECID, and a later plain `orchard launch`
//! sends that one.
//!
//! `<cache>/private/installed/<ecid>/m1n1-armv7-<board>.macho`, beside an
//! `index` file naming the release index it came from. Private: the folder
//! names the device.
use orchard_cache::{Error, Result};
use std::path::{Path, PathBuf};

fn folder(cache: &Path, ecid: &str) -> PathBuf {
    cache.join("private/installed").join(crate::ecid_key(ecid))
}

fn file_name(board: &str) -> String {
    format!("m1n1-armv7-{board}.macho")
}

/// Whether a 32-bit m1n1 starts the boot entries of a 32-bit system. Builds
/// before m1n1's "bls: accept the 32-bit build's own architecture" list them
/// with the problem "architecture is not aa64" and start none; later builds
/// say "architecture is not " followed by the one they take.
pub fn starts_arm_entries(m1n1: &[u8]) -> bool {
    let has = |needle: &[u8]| m1n1.windows(needle.len()).any(|w| w == needle);
    has(b"architecture is not ") && !has(b"architecture is not aa64")
}

/// Keeps `m1n1` as the one that starts this device's system (`index`: the
/// release it came from, for the record). Only a build that starts 32-bit
/// entries is kept.
pub fn remember(cache: &Path, ecid: &str, board: &str, m1n1: &[u8], index: &str) -> Result<()> {
    if !starts_arm_entries(m1n1) {
        return Ok(());
    }
    let dir = folder(cache, ecid);
    std::fs::create_dir_all(&dir).map_err(|e| Error::from(e).context(dir.display()))?;
    let path = dir.join(file_name(board));
    if std::fs::read(&path).is_ok_and(|kept| kept == m1n1) {
        return Ok(());
    }
    let new = dir.join(format!(".{}.new", file_name(board)));
    std::fs::write(&new, m1n1)?;
    std::fs::rename(&new, &path)?;
    std::fs::write(dir.join("index"), format!("{index}\n"))?;
    Ok(())
}

/// The m1n1 kept for this device's system, and the release index it came from.
pub fn remembered(cache: &Path, ecid: &str, board: &str) -> Option<(Vec<u8>, String)> {
    let dir = folder(cache, ecid);
    let m1n1 = std::fs::read(dir.join(file_name(board))).ok().filter(|m| starts_arm_entries(m))?;
    let index = std::fs::read_to_string(dir.join("index")).map(|s| s.trim().to_owned()).unwrap_or_default();
    Some((m1n1, index))
}

/// Systems installed before this record was kept: the newest build for the
/// board among the releases' m1n1 this computer downloaded
/// (`<cache>/components/m1n1/<digest>/`) that starts 32-bit entries.
pub fn downloaded(cache: &Path, board: &str) -> Option<(Vec<u8>, PathBuf)> {
    let name = file_name(board);
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(cache.join("components/m1n1"))
        .ok()?
        .flatten()
        .map(|entry| entry.path().join(&name))
        .filter_map(|path| Some((std::fs::metadata(&path).ok()?.modified().ok()?, path)))
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().find_map(|(_, path)| std::fs::read(&path).ok().filter(|m| starts_arm_entries(m)).map(|m| (m, path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(text: &[u8]) -> Vec<u8> {
        let mut m1n1 = vec![0u8; 64];
        m1n1.extend_from_slice(text);
        m1n1.extend_from_slice(&[0; 64]);
        m1n1
    }

    #[test]
    fn only_a_build_that_takes_arm_entries_starts_them() {
        assert!(starts_arm_entries(&build(b"architecture is not : not a zImage")));
        assert!(!starts_arm_entries(&build(b"architecture is not aa64: no")), "before 32-bit entries");
        assert!(!starts_arm_entries(&build(b"no boot entries here")), "no BLS at all");
    }

    #[test]
    fn a_device_keeps_the_m1n1_of_its_release() {
        let cache = std::env::temp_dir().join(format!("orchard-installed-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        let good = build(b"architecture is not ");
        let old = build(b"architecture is not aa64");
        // Kept under the ECID in any spelling.
        remember(&cache, "00000a1b2c3d4e5f", "n42", &good, "file:///r/index.toml").unwrap();
        assert_eq!(remembered(&cache, "0xA1B2C3D4E5F", "n42"), Some((good.clone(), "file:///r/index.toml".into())));
        assert_eq!(remembered(&cache, "a1b2c3d4e5f", "n41"), None, "another board");
        assert_eq!(remembered(&cache, "1", "n42"), None, "another device");
        // A build that can't start the entries is never kept.
        remember(&cache, "a1b2c3d4e5f", "n42", &old, "x").unwrap();
        assert_eq!(remembered(&cache, "a1b2c3d4e5f", "n42").map(|r| r.0), Some(good.clone()));

        // Downloaded releases: the newest that starts the entries.
        let components = cache.join("components/m1n1");
        for (digest, m1n1) in [("aaaa", &old), ("bbbb", &good)] {
            std::fs::create_dir_all(components.join(digest)).unwrap();
            std::fs::write(components.join(digest).join("m1n1-armv7-n42.macho"), m1n1).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(downloaded(&cache, "n42").map(|d| d.0), Some(good.clone()));
        std::fs::write(components.join("bbbb/m1n1-armv7-n42.macho"), &old).unwrap();
        assert_eq!(downloaded(&cache, "n42"), None, "none that starts them");
        let _ = std::fs::remove_dir_all(&cache);
    }
}
