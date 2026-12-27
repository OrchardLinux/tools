//! The Orchard a device gets (the Options' "Orchard version"): one build of
//! orchard, the newest dev build, the newest release or one release, read
//! from its platform index (`platforms.toml`, `platforms-armv7.toml`). The
//! index names everything that build carries for a device: each platform's
//! layer (kernel, modules, device trees, initrd, hardware defaults), the
//! install tools, the board data, Pongo and m1n1. The installer takes all
//! of them from the one build, so they always fit each other; the
//! distribution's release gives the root.
use crate::release::{Platform, Receipt};
use orchard_cache::http::Http;
use orchard_cache::source::Source;
use orchard_cache::{Code, Error, Result};
use orchard_flow::Orchard;
use std::path::Path;
use std::time::Duration;

const RELEASES: &str = "https://github.com/OrchardLinux/orchard/releases";
const TIMEOUT: Duration = Duration::from_secs(30);

/// What one build of orchard carries for the boards of one architecture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    /// Where its files are, ending in `/`.
    pub base: String,
    /// `dev-20261208.1432`, `v0.3.25`, or `latest`.
    pub name: String,
    pub platforms: Vec<Platform>,
    pub install_tools: Receipt,
    pub board_data: Receipt,
    pub pongo: Option<Receipt>,
    pub m1n1: Option<Receipt>,
}

fn get(url: &str, limit: usize) -> Result<Vec<u8>> {
    let mut http = Http::probe(url, TIMEOUT)?;
    let size = http.size() as usize;
    if size > limit {
        return Err(Error::new(Code::Format, format!("{url} is larger than expected")));
    }
    http.fetch(0, size)
}

/// Where a choice's files are, and the build's name. The newest dev build
/// is asked once per run; offline, the one named last
/// ([`orchard_boards::data::newest`]).
pub fn base(cache: &Path, orchard: &Orchard) -> Result<(String, String)> {
    match orchard {
        // orchard's `dev` release names the newest dev build (latest.json).
        Orchard::Dev => {
            let name = orchard_boards::data::newest::dev_build(cache)?;
            Ok((format!("{RELEASES}/download/{name}/"), name))
        }
        Orchard::Latest => Ok((format!("{RELEASES}/latest/download/"), "latest".to_owned())),
        Orchard::Version(tag) => Ok((format!("{RELEASES}/download/{tag}/"), tag.clone())),
    }
}

/// The build a choice names, for the boards of one architecture (`arm`:
/// the 32-bit ones).
pub fn build(cache: &Path, orchard: &Orchard, arm: bool) -> Result<Build> {
    let (base, name) = base(cache, orchard)?;
    let file = if arm { "platforms-armv7.toml" } else { "platforms.toml" };
    let text = kept(cache, &name, file, || get(&format!("{base}{file}"), 1 << 20)).map_err(|e| e.context(format!("Orchard {name}")))?;
    let text = String::from_utf8(text).map_err(|_| Error::new(Code::Format, format!("{file} is not UTF-8")))?;
    parse(&text, &base, &name)
}

/// The small files read from orchard's builds (platform indexes, the
/// receipts of single files), kept by build for offline:
/// `orchard-builds/<build>/<file>`.
const KEPT: &str = "orchard-builds";
/// What a single file's receipt is named after the file.
const RECEIPT: &str = ".receipt.json";
/// How many builds' small files stay.
const KEEP_BUILDS: usize = 3;

/// The build's small file `file`: fetched now, and kept; where orchard's
/// releases can't be reached or the file is missing there, the copy kept
/// from before.
fn kept(cache: &Path, build: &str, file: &str, fetch: impl FnOnce() -> Result<Vec<u8>>) -> Result<Vec<u8>> {
    let dir = cache.join(KEPT).join(build);
    let path = dir.join(file);
    match fetch() {
        Ok(bytes) => {
            let temp = dir.join(format!(".{file}.{}", std::process::id()));
            let wrote = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&temp, &bytes)).and_then(|()| std::fs::rename(&temp, &path));
            if wrote.is_ok() {
                prune(&cache.join(KEPT), build);
            }
            Ok(bytes)
        }
        Err(error) if matches!(error.code, Code::Network | Code::NotFound) => match std::fs::read(&path) {
            Ok(bytes) => {
                // The newest dev build's line said which build is used.
                if build == "latest" {
                    orchard_cache::note!("orchard's newest release can't be reached ({}); using its {file} fetched before", error.message);
                }
                Ok(bytes)
            }
            Err(_) => Err(error),
        },
        Err(error) => Err(error),
    }
}

/// Keeps the newest few builds' small files, `build`'s among them.
fn prune(root: &Path, build: &str) {
    let Ok(items) = std::fs::read_dir(root) else { return };
    let mut old: Vec<_> = items
        .flatten()
        .filter(|i| i.file_name() != build && i.path().is_dir())
        .map(|i| (i.metadata().and_then(|m| m.modified()).ok(), i.path()))
        .collect();
    old.sort();
    let extra = old.len().saturating_sub(KEEP_BUILDS - 1);
    for (_, path) in old.into_iter().take(extra) {
        let _ = std::fs::remove_dir_all(path);
    }
}

/// A platform index (`orchard.platforms`, schema 1), its files below `base`.
pub fn parse(text: &str, base: &str, name: &str) -> Result<Build> {
    use orchard_boards::release::receipt_in;
    let format = |m: &str| Error::new(Code::Format, format!("orchard's platform index: {m}"));
    let doc: toml::Table = toml::from_str(text).map_err(|e| format(e.message()))?;
    if doc.get("kind").and_then(toml::Value::as_str) != Some("orchard.platforms") {
        return Err(format("not a platform index"));
    }
    if doc.get("schema").and_then(toml::Value::as_integer) != Some(1) {
        return Err(format("this installer is out of date: download the current one"));
    }
    let table = |doc: &toml::Table, key: &str| doc.get(key).and_then(toml::Value::as_table).cloned();
    let required = |key: &str| table(&doc, key).ok_or_else(|| format(&format!("no [{key}]")));
    let mut platforms = Vec::new();
    for (platform, row) in required("platforms")? {
        let row = row.as_table().ok_or_else(|| format("a platform is not a table"))?;
        let boards = row
            .get("boards")
            .and_then(toml::Value::as_array)
            .map(|a| a.iter().filter_map(|b| b.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        platforms.push(Platform { name: platform.clone(), boards, layer: receipt_in(row, base)? });
    }
    let loaders = table(&doc, "loaders").unwrap_or_default();
    let loader = |key: &str| loaders.get(key).and_then(toml::Value::as_table).map(|row| receipt_in(row, base)).transpose();
    // Any other loader (older builds' `loaders.cascadia`, Project
    // Cascadia's per board) is not one these tools start: left out.
    Ok(Build {
        base: base.to_owned(),
        name: name.to_owned(),
        platforms,
        install_tools: receipt_in(&required("install_tools")?, base)?,
        board_data: receipt_in(&required("board_data")?, base)?,
        pongo: loader("pongo")?,
        m1n1: loader("m1n1")?,
    })
}

/// One more file of the build, by its name there, with the hash its
/// SHA256SUMS lists (the iBSS route's m1n1-idevice.macho). Kept by build:
/// a named build never changes, so its receipt is read once; of `latest`,
/// the receipt read before stands in offline.
pub fn published(cache: &Path, orchard: &Orchard, file: &str) -> Result<Receipt> {
    let (base, name) = base(cache, orchard)?;
    let receipt_file = format!("{file}{RECEIPT}");
    if name != "latest" {
        let held = std::fs::read(cache.join(KEPT).join(&name).join(&receipt_file)).ok();
        if let Some(receipt) = held.and_then(|text| receipt_from(&text).ok()) {
            return Ok(receipt);
        }
    }
    let receipt = kept(cache, &name, &receipt_file, || {
        let sums = get(&format!("{base}SHA256SUMS"), 1 << 20)?;
        let sums = String::from_utf8(sums).map_err(|_| Error::new(Code::Format, "SHA256SUMS is not UTF-8"))?;
        let sha256 = sums
            .lines()
            .find_map(|l| l.split_once("  ").filter(|(_, n)| n.trim_start_matches("./") == file).map(|(h, _)| h.to_owned()))
            .ok_or_else(|| Error::new(Code::NotFound, format!("Orchard {name} has no {file}")))?;
        let url = format!("{base}{file}");
        let bytes = Http::probe(&url, TIMEOUT)?.size();
        Ok(serde_json::to_vec(&serde_json::json!({"url": url, "bytes": bytes, "sha256": sha256})).expect("serializes"))
    })?;
    receipt_from(&receipt)
}

/// The single files used of the build `from`, fetched for the build `to`
/// too: a start with `to` finds them here. One `to` lacks is left out.
pub fn carry(cache: &Path, from: &str, to: &str, fetch_file: impl Fn(&Receipt) -> Result<std::path::PathBuf>) -> Result<()> {
    let Ok(items) = std::fs::read_dir(cache.join(KEPT).join(from)) else { return Ok(()) };
    for item in items.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        let Some(file) = name.strip_suffix(RECEIPT).filter(|f| !f.starts_with('.')) else { continue };
        match published(cache, &Orchard::Version(to.to_owned()), file) {
            Ok(receipt) => drop(fetch_file(&receipt)?),
            Err(error) if error.code == Code::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn receipt_from(text: &[u8]) -> Result<Receipt> {
    let v: serde_json::Value = serde_json::from_slice(text).map_err(|e| Error::new(Code::Format, e.to_string()))?;
    let field = |k: &str| v[k].as_str().map(str::to_owned).ok_or_else(|| Error::new(Code::Format, format!("a kept receipt has no {k}")));
    let bytes = v["bytes"].as_u64().ok_or_else(|| Error::new(Code::Format, "a kept receipt has no size"))?;
    Ok(Receipt { url: field("url")?, bytes, sha256: field("sha256")?, expanded_bytes: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new build brings the single files used of the one before it.
    #[test]
    fn single_files_are_carried_to_the_next_build_and_read_without_asking() {
        let dir = tempfile::tempdir().unwrap();
        for build in ["dev-1", "dev-2"] {
            let kept = dir.path().join(KEPT).join(build);
            std::fs::create_dir_all(&kept).unwrap();
            let text = format!(r#"{{"url": "https://example/{build}/a", "bytes": 3, "sha256": "ab"}}"#);
            std::fs::write(kept.join(format!("a{RECEIPT}")), text).unwrap();
            std::fs::write(kept.join("platforms.toml"), "").unwrap();
        }
        let got = published(dir.path(), &Orchard::Version("dev-1".into()), "a").unwrap();
        assert_eq!(got.url, "https://example/dev-1/a");
        let fetched = std::cell::RefCell::new(Vec::new());
        carry(dir.path(), "dev-1", "dev-2", |r| {
            fetched.borrow_mut().push(r.url.clone());
            Ok(std::path::PathBuf::new())
        })
        .unwrap();
        assert_eq!(*fetched.borrow(), ["https://example/dev-2/a"]);
        carry(dir.path(), "dev-0", "dev-2", |_| unreachable!()).unwrap();
    }

    const INDEX: &str = r#""schema" = 1
"kind" = "orchard.platforms"
"commit" = "8702458f94ebb07118bc1c0654c8ba887ca1d32c"
["loaders"."pongo"]
"file" = "pongo.bin"
"bytes" = 3
"sha256" = "5243c6c6d35b1711e372130db6e2bdd9f282b0e66504c72f6f78bf4355aae4a0"
["loaders"."m1n1"]
"file" = "m1n1.bin"
"bytes" = 4
"sha256" = "e451316a7e4a0a4bcca118bd0ad78d9d63a75e3385e8232a730eb95ce598e275"
["install_tools"]
"file" = "install-tools.tar.gz"
"bytes" = 5
"sha256" = "bcce3afdcaffb21939ccfd841ac733df614be65ad76b297ebcbd8a2fea6b87fa"
["board_data"]
"file" = "board-data.tar.gz"
"bytes" = 6
"sha256" = "43139976fe9347301a3f7b262b7348b2d6f422019e5163cd8b6ac2a9dd8d013b"
["platforms"."apple-16k"]
"file" = "platform-apple-16k.tar.gz"
"bytes" = 7
"sha256" = "bf44132ab6de8d00f9d2a513de3d282fbfc08a20e6a9cf3506fb3d049e3d8bc5"
"expanded_bytes" = 9
"boards" = ["j71b", "n841"]
"#;

    #[test]
    fn a_build_carries_everything_a_device_needs_from_it() {
        let base = "https://github.com/OrchardLinux/orchard/releases/download/dev-20261208.1432/";
        let b = parse(INDEX, base, "dev-20261208.1432").unwrap();
        assert_eq!(b.platforms.len(), 1);
        assert_eq!(b.platforms[0].boards, ["j71b", "n841"]);
        assert_eq!(b.platforms[0].layer.url, format!("{base}platform-apple-16k.tar.gz"));
        assert_eq!(b.platforms[0].layer.expanded_bytes, Some(9));
        assert_eq!(b.install_tools.url, format!("{base}install-tools.tar.gz"));
        assert_eq!(b.board_data.bytes, 6);
        assert_eq!(b.m1n1.unwrap().url, format!("{base}m1n1.bin"));
    }

    #[test]
    fn an_older_builds_cascadia_loaders_are_left_out() {
        let old = format!("{INDEX}[\"loaders\".\"cascadia\".\"n94\"]\n\"file\" = \"cascadia-n94.bin\"\n\"bytes\" = 8\n\"sha256\" = \"{}\"\n", "0".repeat(64));
        let b = parse(&old, "x/", "x").unwrap();
        assert_eq!(b, parse(INDEX, "x/", "x").unwrap());
    }

    #[test]
    fn another_document_or_schema_is_refused() {
        assert!(parse(&INDEX.replace("orchard.platforms", "orchard.install"), "x/", "x").is_err());
        assert!(parse(&INDEX.replace("\"schema\" = 1", "\"schema\" = 2"), "x/", "x").is_err());
    }

    /// The newest dev build or release has an index (network; run with --ignored).
    #[test]
    #[ignore]
    fn the_published_builds_have_indexes() {
        for orchard in [Orchard::Latest, Orchard::Dev] {
            let cache = tempfile::tempdir().unwrap();
            let b = build(cache.path(), &orchard, false).unwrap();
            assert!(!b.platforms.is_empty(), "{}", b.name);
        }
    }

    #[test]
    fn a_builds_small_files_are_kept_for_offline() {
        let cache = tempfile::tempdir().unwrap();
        let offline = || Err(Error::new(Code::Network, "no route to host"));
        assert_eq!(kept(cache.path(), "dev-1", "platforms.toml", offline).unwrap_err().code, Code::Network);
        assert_eq!(kept(cache.path(), "dev-1", "platforms.toml", || Ok(b"one".to_vec())).unwrap(), b"one");
        assert_eq!(kept(cache.path(), "dev-1", "platforms.toml", offline).unwrap(), b"one");
        // Missing there: the copy too, as offline; nothing kept, still the error.
        let missing = || Err(Error::new(Code::NotFound, "gone"));
        assert_eq!(kept(cache.path(), "dev-1", "platforms.toml", missing).unwrap(), b"one");
        assert_eq!(kept(cache.path(), "dev-0", "platforms.toml", missing).unwrap_err().code, Code::NotFound);
        // Another failure is not covered by the copy.
        let e = kept(cache.path(), "dev-1", "platforms.toml", || Err(Error::new(Code::Format, "garbled"))).unwrap_err();
        assert_eq!(e.code, Code::Format);
        // Only the newest few builds' files stay.
        for n in 2..=5 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            kept(cache.path(), &format!("dev-{n}"), "platforms.toml", || Ok(b"x".to_vec())).unwrap();
        }
        let mut left: Vec<String> = std::fs::read_dir(cache.path().join(KEPT)).unwrap().map(|i| i.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["dev-3", "dev-4", "dev-5"]);
    }
}
