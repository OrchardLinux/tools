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
use std::collections::BTreeMap;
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
    /// The 32-bit boards' Cascadia loaders, by board.
    pub cascadia: BTreeMap<String, Receipt>,
}

fn get(url: &str, limit: usize) -> Result<Vec<u8>> {
    let mut http = Http::probe(url, TIMEOUT)?;
    let size = http.size() as usize;
    if size > limit {
        return Err(Error::new(Code::Format, format!("{url} is larger than expected")));
    }
    http.fetch(0, size)
}

/// Where a choice's files are, and the build's name.
pub fn base(orchard: &Orchard) -> Result<(String, String)> {
    match orchard {
        // orchard's `dev` release names the newest dev build (latest.json).
        Orchard::Dev => {
            let pointer = orchard_cache::http::pointer(|| get(&format!("{RELEASES}/download/dev/latest.json"), 64 << 10))
                .map_err(|e| e.context("orchard's newest dev build"))?;
            let doc: serde_json::Value =
                serde_json::from_slice(&pointer).map_err(|_| Error::new(Code::Format, "orchard's latest.json is not JSON"))?;
            let name = doc["name"].as_str().unwrap_or_default();
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')) {
                return Err(Error::new(Code::Format, "orchard's latest.json names no build"));
            }
            Ok((format!("{RELEASES}/download/{name}/"), name.to_owned()))
        }
        Orchard::Latest => Ok((format!("{RELEASES}/latest/download/"), "latest".to_owned())),
        Orchard::Version(tag) => Ok((format!("{RELEASES}/download/{tag}/"), tag.clone())),
    }
}

/// The build a choice names, for the boards of one architecture (`arm`:
/// the 32-bit ones).
pub fn build(orchard: &Orchard, arm: bool) -> Result<Build> {
    let (base, name) = base(orchard)?;
    let file = if arm { "platforms-armv7.toml" } else { "platforms.toml" };
    let text = get(&format!("{base}{file}"), 1 << 20).map_err(|e| e.context(format!("Orchard {name}")))?;
    let text = String::from_utf8(text).map_err(|_| Error::new(Code::Format, format!("{file} is not UTF-8")))?;
    parse(&text, &base, &name)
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
    let cascadia = match loaders.get("cascadia").and_then(toml::Value::as_table) {
        Some(boards) => boards
            .iter()
            .filter_map(|(board, row)| row.as_table().map(|row| receipt_in(row, base).map(|r| (board.clone(), r))))
            .collect::<Result<_>>()?,
        None => BTreeMap::new(),
    };
    Ok(Build {
        base: base.to_owned(),
        name: name.to_owned(),
        platforms,
        install_tools: receipt_in(&required("install_tools")?, base)?,
        board_data: receipt_in(&required("board_data")?, base)?,
        pongo: loader("pongo")?,
        m1n1: loader("m1n1")?,
        cascadia,
    })
}

/// One more file of the build, by its name there, with the hash its
/// SHA256SUMS lists (the iBSS route's m1n1-idevice.macho).
pub fn published(orchard: &Orchard, file: &str) -> Result<Receipt> {
    let (base, name) = base(orchard)?;
    let sums = get(&format!("{base}SHA256SUMS"), 1 << 20)?;
    let sums = String::from_utf8(sums).map_err(|_| Error::new(Code::Format, "SHA256SUMS is not UTF-8"))?;
    let sha256 = sums
        .lines()
        .find_map(|l| l.split_once("  ").filter(|(_, n)| n.trim_start_matches("./") == file).map(|(h, _)| h.to_owned()))
        .ok_or_else(|| Error::new(Code::NotFound, format!("Orchard {name} has no {file}")))?;
    let url = format!("{base}{file}");
    let bytes = Http::probe(&url, TIMEOUT)?.size();
    Ok(Receipt { url, bytes, sha256, expanded_bytes: None })
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(b.cascadia.is_empty());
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
            let b = build(&orchard, false).unwrap();
            assert!(!b.platforms.is_empty(), "{}", b.name);
        }
    }
}
