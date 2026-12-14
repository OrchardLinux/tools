//! The outside tool the device crate runs itself: gaster's worker, which
//! enters the boot ROM and unwraps firmware keys on the device. Which
//! build is run is pinned here by size and hash.
use orchard_cache::http::Http;
use orchard_cache::source::Source;
use orchard_cache::store::{Key, Store};
use orchard_cache::{Code, Context, Error, Result};
use std::path::PathBuf;
use std::time::Duration;

/// A release file of the worker for one host, as this version accepts it.
struct Pin {
    os: &'static str,
    arch: &'static str,
    asset: &'static str,
    size: usize,
    hash: &'static str,
}

/// Orchard's external worker for entry and firmware key acquisition,
/// orchard-worker-v0.1.5: sizes and checksums from the release's
/// `SHA256SUMS`.
const RELEASE: &str = "https://github.com/OrchardLinux/gaster/releases/download/orchard-worker-v0.1.5";
const PINS: &[Pin] = &[
    Pin {
        os: "macos",
        arch: "aarch64",
        asset: "gaster-worker-macos-aarch64",
        size: 90960,
        hash: "1b62c04da1688155132dbb8b6d0c07ce2401a81f0ddaa1fd3e396a02a4c4f39b",
    },
    Pin {
        os: "macos",
        arch: "x86_64",
        asset: "gaster-worker-macos-x86_64",
        size: 62064,
        hash: "4ae806503727d2afb547f84753f7df7aee06633cc737a29785e6582f7dff1d2b",
    },
    Pin {
        os: "linux",
        arch: "aarch64",
        asset: "gaster-worker-linux-aarch64",
        size: 40320,
        hash: "bd2d8f93aaf06cc5b1590677b4fc7eaa16c89ef9ae2d7cac3dadbdcc19d57f8b",
    },
    Pin {
        os: "linux",
        arch: "x86_64",
        asset: "gaster-worker-linux-x86_64",
        size: 47376,
        hash: "e9cc5627ce60e749443d26166851bf0fef1744c6958ba4c8ba11094a63fccaf1",
    },
];


/// A pinned tool, ready to run.
pub struct Executable {
    pub bytes: Vec<u8>,
    /// Where the tool is written out to run. It is inside the cache, since
    /// the system's temporary directory can be mounted without the right to
    /// run files.
    pub dir: PathBuf,
}

/// How long the download may stall.
const FETCH: Duration = Duration::from_secs(30);

fn pin(os: &str, arch: &str) -> Result<&'static Pin> {
    PINS.iter()
        .find(|pin| pin.os == os && pin.arch == arch)
        .ok_or_else(|| Error::new(Code::Unsupported, format!("gaster: no pinned worker release for {os} {arch}")))
}

/// The pinned file from the cache, or from `fetch` when the cache lacks it.
/// Only bytes with the pin's size and hash are kept and returned.
fn cached(store: &Store, pin: &Pin, fetch: impl FnOnce() -> Result<Vec<u8>>) -> Result<Vec<u8>> {
    let key = Key::Sha256(pin.hash.into());
    let (bytes, fetched) = match store.get(&key)? {
        Some(bytes) => (bytes, false),
        None => (fetch()?, true),
    };
    if bytes.len() != pin.size {
        return Err(Error::new(Code::Format, "gaster: wrong file size"));
    }
    if fetched {
        store.put(&key, &bytes).context("gaster")?;
    }
    Ok(bytes)
}

/// gaster's worker for this host, from the cache or its release.
pub fn worker(store: &Store) -> Result<Executable> {
    let pin = pin(std::env::consts::OS, std::env::consts::ARCH)?;
    let bytes = cached(store, pin, || {
        let url = format!("{RELEASE}/{}", pin.asset);
        Http::new(&url, pin.size as u64, FETCH)?.fetch(0, pin.size)
    })?;
    let dir = store.dir().join("run");
    std::fs::create_dir_all(&dir).context(dir.display())?;
    Ok(Executable { bytes, dir })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(Some(dir.path())).unwrap();
        (dir, store)
    }

    #[test]
    fn each_host_gets_its_own_build_and_another_is_named() {
        for (os, arch) in [("macos", "aarch64"), ("macos", "x86_64"), ("linux", "aarch64"), ("linux", "x86_64")] {
            assert_eq!(pin(os, arch).unwrap().asset, format!("gaster-worker-{os}-{arch}"));
        }
        assert!(pin("windows", "x86_64").is_err_and(|e| e.code == Code::Unsupported));
    }

    #[test]
    fn a_download_is_kept_only_with_the_pinned_size_and_hash() {
        let (_dir, store) = store();
        let pin = pin("macos", "aarch64").unwrap();
        // The right size and the wrong content: the store refuses the hash.
        assert!(cached(&store, pin, || Ok(vec![0; pin.size])).is_err());
        assert!(cached(&store, pin, || Ok(vec![0; 3])).is_err());
        assert!(store.get(&Key::Sha256(pin.hash.into())).unwrap().is_none());
    }
}
