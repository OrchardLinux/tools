//! The installed system's kernel package (orchard's `kernel_packages.py`):
//! the published `linux-orchard-PLATFORM` (the releases) or
//! `linux-orchard-dev-PLATFORM` (the dev builds) of OrchardLinux/packages,
//! so the system owns its kernel through its package manager and keeps
//! following that channel with its ordinary updates. pacman (Arch Linux ARM),
//! apk (Alpine), dpkg (Debian) and rpm (Fedora Remix, aarch64 only: Fedora
//! has no 32-bit ARM version). The newest one published is taken: it may lag the
//! layer the install tools boot by one dev build, which its next update
//! brings. One release's comes from kernels.json, where the repository keeps
//! every release kernel package. Without one (no package for the platform
//! yet) the device installs the layer's files, and its kernel stops updating.
use orchard_cache::http::Http;
use orchard_cache::source::Source;
use orchard_cache::{Code, Error, Result};
use serde_json::Value;
use std::io::Read;
use std::time::Duration;

const REPOSITORY: &str = "https://github.com/OrchardLinux/packages/releases/download";
const TIMEOUT: Duration = Duration::from_secs(60);

/// A package chosen for a layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    /// The package's name (`linux-orchard-dev-apple-16k`).
    pub name: String,
    pub base: String,
    pub file: String,
    pub version: String,
    pub sha256: String,
    pub bytes: u64,
    pub url: String,
}

fn gunzip_or_plain(data: &[u8]) -> Result<Vec<u8>> {
    if data.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(data).take(256 << 20).read_to_end(&mut out)?;
        Ok(out)
    } else {
        Ok(data.to_vec())
    }
}

/// (platform, kernel architecture) from the layer's `platform.json`.
pub fn layer_platform(layer_gz: &[u8]) -> Result<(String, String)> {
    let tar = gunzip_or_plain(layer_gz)?;
    let archive = orchard_formats::tar::read(&tar)?;
    let file = archive
        .files
        .iter()
        .find(|f| f.path.trim_start_matches("./") == "usr/lib/orchard/platform.json")
        .ok_or_else(|| Error::new(Code::NotFound, "the platform layer has no usr/lib/orchard/platform.json"))?;
    let doc: Value = serde_json::from_slice(file.data).map_err(|_| Error::new(Code::Format, "platform.json is not JSON"))?;
    let platform = doc["platform"].as_str().ok_or_else(|| Error::new(Code::Format, "platform.json names no platform"))?;
    Ok((platform.to_owned(), doc["architecture"].as_str().unwrap_or("arm64").to_owned()))
}

/// {file, version, sha256, compressed size} of `name` in a pacman database.
pub fn pacman_entry(db: &[u8], name: &str) -> Result<Option<(String, String, String, u64)>> {
    let tar = gunzip_or_plain(db)?;
    for file in orchard_formats::tar::read(&tar)?.files {
        if !file.path.ends_with("/desc") {
            continue;
        }
        let text = String::from_utf8_lossy(file.data);
        let lines: Vec<&str> = text.split('\n').collect();
        let value = |key: &str| lines.iter().position(|l| *l == key).and_then(|i| lines.get(i + 1)).map(|s| s.to_string());
        if value("%NAME%").as_deref() == Some(name) {
            let size = value("%CSIZE%").and_then(|c| c.trim().parse().ok());
            if let (Some(f), Some(v), Some(s), Some(n)) = (value("%FILENAME%"), value("%VERSION%"), value("%SHA256SUM%"), size) {
                return Ok(Some((f, v, s, n)));
            }
        }
    }
    Ok(None)
}

/// A plain file name the receiver accepts for `Put`.
fn stageable(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn get(url: &str) -> Result<Vec<u8>> {
    let mut http = Http::probe(url, TIMEOUT)?;
    let size = http.size() as usize;
    http.fetch(0, size)
}

/// A small file, or None when the server says it is not there (HTTP 404).
fn get_published(url: &str) -> Result<Option<Vec<u8>>> {
    match get(url) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.code == Code::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// {file, version, sha256, bytes} of release `release`'s `name` in a
/// repository's kernels.json, where every release kernel package stays.
pub fn kept(kernels: &[u8], name: &str, release: &str) -> Result<Option<(String, String, String, u64)>> {
    let doc: Value = serde_json::from_slice(kernels).map_err(|_| Error::new(Code::Format, "kernels.json is not JSON"))?;
    let Some(versions) = doc[name].as_object() else { return Ok(None) };
    let prefix = format!("{release}-");
    // The newest build of that release (its highest pkgrel).
    let found = versions.iter().filter(|(v, _)| v.starts_with(&prefix)).max_by_key(|(v, _)| v[prefix.len()..].split('.').next().and_then(|n| n.parse::<u32>().ok()).unwrap_or(0));
    Ok(found.and_then(|(version, row)| {
        Some((row["file"].as_str()?.to_owned(), version.clone(), row["sha256"].as_str()?.to_owned(), row["bytes"].as_u64()?))
    }))
}

fn kept_entry(tag: &str, name: &str, release: &str) -> Result<Option<(String, String, String, u64)>> {
    match get_published(&format!("{REPOSITORY}/{tag}/kernels.json"))? {
        Some(kernels) => kept(&kernels, name, release),
        None => Ok(None),
    }
}

/// The package name for a platform: the dev channel's or the releases'.
pub fn name(platform: &str, dev: bool) -> String {
    if dev { format!("linux-orchard-dev-{platform}") } else { format!("linux-orchard-{platform}") }
}

/// {file, bytes, sha256} of `name` in a repository's built.json (the publish
/// records each package file's size and SHA-256 in the apk, dpkg and rpm
/// repositories; apk's index has no SHA-256).
pub fn built_entry(built: &[u8], name: &str) -> Result<Option<(String, String, String, u64)>> {
    let doc: Value = serde_json::from_slice(built).map_err(|_| Error::new(Code::Format, "built.json is not JSON"))?;
    let entry = &doc[name];
    match (entry["file"].as_str(), entry["version"].as_str(), entry["sha256"].as_str(), entry["bytes"].as_u64()) {
        (Some(f), Some(v), Some(s), Some(n)) => Ok(Some((f.to_owned(), v.to_owned(), s.to_owned(), n))),
        _ => Ok(None),
    }
}

/// The repository's release tags for a root of `base` on a kernel
/// architecture (`arm64`, `arm`): the one with its index (built.json,
/// kernels.json) and the one with its package files, or None when there is
/// none. Fedora's dnf repository is two releases: dnf reads
/// `fedora-aarch64/repodata/repomd.xml`, so the index is the release tagged
/// `fedora-aarch64/repodata`, and the packages are `fedora-aarch64-rpms`.
fn tag(base: &str, architecture: &str) -> Option<(&'static str, &'static str)> {
    let one = |tag| (tag, tag);
    Some(match (base, architecture) {
        ("pacman", "arm64") => one("repo-aarch64"),
        ("pacman", "arm") => one("repo-armv7h"),
        ("apk", "arm64") => one("aarch64"),
        ("apk", "arm") => one("armv7"),
        ("dpkg", "arm64") => one("debian-arm64"),
        ("dpkg", "arm") => one("debian-armhf"),
        ("rpm", "arm64") => ("fedora-aarch64/repodata", "fedora-aarch64-rpms"),
        _ => return None,
    })
}

/// The kernel package for a layer's platform on the dev channel (`dev`) or
/// the releases', for a root of `base` (`pacman`, `apk`, `dpkg`, `rpm`); `release` asks for
/// one release's (`0.3.25`), which the repository may no longer carry.
/// `None` when none is published; a repository that can't be reached is an
/// error like any other asset's, never `None`.
pub fn resolve(base: &str, layer_gz: &[u8], dev: bool, release: Option<&str>) -> Result<Option<Package>> {
    let (platform, architecture) = layer_platform(layer_gz)?;
    let name = name(&platform, dev);
    let Some((tag, files)) = tag(base, &architecture) else { return Ok(None) };
    let found = if base == "pacman" {
        let Some(db) = get_published(&format!("{REPOSITORY}/{tag}/orchard.db"))? else { return Ok(None) };
        pacman_entry(&db, &name)?
    } else {
        // apk, dpkg and rpm: the publish's built.json.
        let Some(built) = get_published(&format!("{REPOSITORY}/{tag}/built.json"))? else { return Ok(None) };
        built_entry(&built, &name)?
    };
    let found = match (found, release) {
        // One release's: the newest if it is that one, else the one the
        // repository keeps for good (kernels.json).
        (Some(entry), Some(r)) if !entry.1.starts_with(&format!("{r}-")) => kept_entry(tag, &name, r)?,
        (None, Some(r)) => kept_entry(tag, &name, r)?,
        (found, _) => found,
    };
    let Some((file, version, sha256, bytes)) = found else { return Ok(None) };
    if !stageable(&file) {
        return Ok(None);
    }
    Ok(Some(Package { name, base: base.to_owned(), url: format!("{REPOSITORY}/{files}/{file}"), file, version, sha256: sha256.to_ascii_lowercase(), bytes }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_channel_names_the_package() {
        assert_eq!(name("apple-16k", true), "linux-orchard-dev-apple-16k");
        assert_eq!(name("apple-armv7", false), "linux-orchard-apple-armv7");
    }

    #[test]
    fn built_json_gives_an_apk_its_checksum() {
        let built = json!({
            "linux-orchard-dev-apple-16k": {"file": "linux-orchard-dev-apple-16k-20261208.1432-r0.apk", "version": "20261208.1432-r0", "sha256": "ab", "bytes": 7, "recipe": "x"},
            "linux-orchard-apple-16k": {"version": "0.3.24-r0", "recipe": "y"}
        })
        .to_string();
        let (file, version, sha, bytes) = built_entry(built.as_bytes(), "linux-orchard-dev-apple-16k").unwrap().unwrap();
        assert_eq!((file.as_str(), version.as_str(), sha.as_str(), bytes), ("linux-orchard-dev-apple-16k-20261208.1432-r0.apk", "20261208.1432-r0", "ab", 7));
        assert!(built_entry(built.as_bytes(), "linux-orchard-apple-16k").unwrap().is_none(), "recorded before files were");
        assert!(built_entry(built.as_bytes(), "linux-orchard-apple-4k").unwrap().is_none());
    }

    #[test]
    fn each_base_has_its_repository() {
        let one = |t| Some((t, t));
        assert_eq!(tag("pacman", "arm64"), one("repo-aarch64"));
        assert_eq!(tag("pacman", "arm"), one("repo-armv7h"));
        assert_eq!(tag("apk", "arm64"), one("aarch64"));
        assert_eq!(tag("apk", "arm"), one("armv7"));
        assert_eq!(tag("dpkg", "arm64"), one("debian-arm64"));
        assert_eq!(tag("dpkg", "arm"), one("debian-armhf"));
        // Fedora: its index and its packages are two releases; no 32-bit ARM.
        assert_eq!(tag("rpm", "arm64"), Some(("fedora-aarch64/repodata", "fedora-aarch64-rpms")));
        assert_eq!(tag("rpm", "arm"), None);
        assert_eq!(tag("zypper", "arm64"), None);
        assert_eq!(tag("dpkg", "x86_64"), None);
    }

    #[test]
    fn built_json_gives_an_rpm_its_checksum() {
        let built = json!({
            "linux-orchard-dev-apple-16k": {"file": "linux-orchard-dev-apple-16k-20261214.0605-1.aarch64.rpm", "version": "20261214.0605-1", "sha256": "EF", "bytes": 11, "recipe": "x"}
        })
        .to_string();
        let (file, version, sha, bytes) = built_entry(built.as_bytes(), "linux-orchard-dev-apple-16k").unwrap().unwrap();
        assert_eq!((file.as_str(), version.as_str(), sha.as_str(), bytes), ("linux-orchard-dev-apple-16k-20261214.0605-1.aarch64.rpm", "20261214.0605-1", "EF", 11));
        assert!(stageable(&file));
        let kernels = json!({"linux-orchard-apple-16k": {
            "0.3.24-1": {"file": "linux-orchard-apple-16k-0.3.24-1.aarch64.rpm", "sha256": "aa", "bytes": 3}
        }})
        .to_string();
        let (file, version, _, _) = kept(kernels.as_bytes(), "linux-orchard-apple-16k", "0.3.24").unwrap().unwrap();
        assert_eq!((file.as_str(), version.as_str()), ("linux-orchard-apple-16k-0.3.24-1.aarch64.rpm", "0.3.24-1"));
    }

    #[test]
    fn built_json_gives_a_deb_its_checksum() {
        let built = json!({
            "linux-orchard-apple-16k": {"file": "linux-orchard-apple-16k_0.3.24-1_arm64.deb", "version": "0.3.24-1", "sha256": "CD", "bytes": 9, "recipe": "x"}
        })
        .to_string();
        let (file, version, sha, bytes) = built_entry(built.as_bytes(), "linux-orchard-apple-16k").unwrap().unwrap();
        assert_eq!((file.as_str(), version.as_str(), sha.as_str(), bytes), ("linux-orchard-apple-16k_0.3.24-1_arm64.deb", "0.3.24-1", "CD", 9));
        assert!(stageable(&file));
        let kernels = json!({"linux-orchard-apple-armv7": {
            "0.3.24-1": {"file": "linux-orchard-apple-armv7_0.3.24-1_armhf.deb", "sha256": "aa", "bytes": 3}
        }})
        .to_string();
        let (file, version, _, _) = kept(kernels.as_bytes(), "linux-orchard-apple-armv7", "0.3.24").unwrap().unwrap();
        assert_eq!((file.as_str(), version.as_str()), ("linux-orchard-apple-armv7_0.3.24-1_armhf.deb", "0.3.24-1"));
    }

    #[test]
    fn an_older_release_finds_its_kept_package() {
        let kernels = json!({"linux-orchard-apple-16k": {
            "0.3.24-1": {"file": "linux-orchard-apple-16k-0.3.24-1-aarch64.pkg.tar.zst", "sha256": "aa", "bytes": 3},
            "0.3.24-2": {"file": "linux-orchard-apple-16k-0.3.24-2-aarch64.pkg.tar.zst", "sha256": "bb", "bytes": 4},
            "0.3.25-1": {"file": "linux-orchard-apple-16k-0.3.25-1-aarch64.pkg.tar.zst", "sha256": "cc", "bytes": 5}
        }})
        .to_string();
        let (file, version, sha, _) = kept(kernels.as_bytes(), "linux-orchard-apple-16k", "0.3.24").unwrap().unwrap();
        assert_eq!((version.as_str(), sha.as_str()), ("0.3.24-2", "bb"), "that release's newest build");
        assert!(file.ends_with("0.3.24-2-aarch64.pkg.tar.zst"));
        assert!(kept(kernels.as_bytes(), "linux-orchard-apple-16k", "0.3.2").unwrap().is_none(), "0.3.2 is not 0.3.24");
        assert!(kept(kernels.as_bytes(), "linux-orchard-apple-4k", "0.3.24").unwrap().is_none());
    }

    #[test]
    fn only_plain_names_are_staged() {
        assert!(stageable("linux-orchard-apple-16k-0.3.2-1-aarch64.pkg.tar.zst"));
        assert!(!stageable("a+b.pkg"));
        assert!(!stageable("../x"));
    }

    #[test]
    fn pacman_desc_entries_are_found_by_name() {
        let desc = b"%CSIZE%\n42\n\n%FILENAME%\nlinux-orchard-apple-16k-0.3.2-1-aarch64.pkg.tar.zst\n\n%NAME%\nlinux-orchard-apple-16k\n\n%VERSION%\n0.3.2-1\n\n%SHA256SUMS%\nx\n\n%SHA256SUM%\nABC\n";
        let tar = orchard_formats::tar::write(&[orchard_formats::tar::Entry {
            path: "linux-orchard-apple-16k-0.3.2-1/desc",
            mode: 0o644,
            data: desc,
        }])
        .unwrap();
        let (file, version, sha, size) = pacman_entry(&tar, "linux-orchard-apple-16k").unwrap().unwrap();
        assert_eq!(size, 42);
        assert_eq!((file.as_str(), version.as_str(), sha.as_str()), ("linux-orchard-apple-16k-0.3.2-1-aarch64.pkg.tar.zst", "0.3.2-1", "ABC"));
        assert!(pacman_entry(&tar, "linux-orchard-apple-4k").unwrap().is_none());
    }
}
