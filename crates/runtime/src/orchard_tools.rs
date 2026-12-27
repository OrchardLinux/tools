//! Orchard's tools (Pongo, m1n1, board data) for the launcher: from the
//! chosen Orchard (the newest dev build or orchard's newest release),
//! checked against its SHA256SUMS. A start uses the set kept here
//! (`orchard-tools.json`) at once and never waits for the network; the
//! newest build is asked for beside it, and its three files are downloaded
//! before the set kept is replaced, for the next start. Only a start with
//! no whole set here (the first one) waits for the download.
use crate::release::Receipt;
use orchard_cache::http::Http;
use orchard_cache::source::Source;
use orchard_cache::{Code, Error, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(20);
/// The last set fetched, for starting without the network.
const LAST: &str = "orchard-tools.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tools {
    /// The build the set is from (`dev-20261219.1526`, `latest`, `v0.3.25`).
    pub build: String,
    pub pongo: Receipt,
    pub m1n1: Receipt,
    pub board_data: Receipt,
}

/// The tools to start with: the set kept here where all its files are
/// (`here`), with the newest build's fetched in the background for the next
/// start; else the newest build's, their files downloaded by `fetch_file`.
pub fn current(
    cache: &Path,
    orchard: &orchard_flow::Orchard,
    here: impl Fn(&Receipt) -> bool,
    fetch_file: impl Fn(&Receipt) -> Result<PathBuf> + Send + 'static,
) -> Result<Tools> {
    let Some(held) = whole(recall(cache, orchard), here) else {
        return latest(cache, orchard, fetch_file);
    };
    let (cache, orchard, build) = (cache.to_owned(), orchard.clone(), held.build.clone());
    std::thread::spawn(move || match latest(&cache, &orchard, fetch_file) {
        Ok(newest) if newest.build != build => orchard_cache::note!("Orchard's tools: {} is here for the next start (this one uses {build})", newest.build),
        Ok(_) => {}
        // This start has what it needs; the next one asks again.
        Err(error) => orchard_cache::note!("Orchard's tools: the newest could not be fetched: {error}"),
    });
    Ok(held)
}

/// The set kept, where its build is known and every file of it is here.
fn whole(held: Option<Tools>, here: impl Fn(&Receipt) -> bool) -> Option<Tools> {
    held.filter(|h| !h.build.is_empty() && [&h.pongo, &h.m1n1, &h.board_data].into_iter().all(here))
}

/// The newest build's tools, asked for now, their files downloaded by
/// `fetch_file` first; offline, the set kept here.
pub fn latest(cache: &Path, orchard: &orchard_flow::Orchard, fetch_file: impl Fn(&Receipt) -> Result<PathBuf>) -> Result<Tools> {
    choose(
        cache,
        orchard,
        crate::channel::base(cache, orchard),
        |base, name| {
            let tools = fetch(base, name)?;
            if let Some(held) = recall(cache, orchard).filter(|h| h.build != name) {
                crate::channel::carry(cache, &held.build, name, &fetch_file)?;
            }
            Ok(tools)
        },
        &fetch_file,
        &|line| orchard_cache::note!("{line}"),
    )
}

/// `newest`: the newest build's base and name; `set`: its tools.
fn choose(
    cache: &Path,
    orchard: &orchard_flow::Orchard,
    newest: Result<(String, String)>,
    set: impl FnOnce(&str, &str) -> Result<Tools>,
    fetch_file: impl Fn(&Receipt) -> Result<PathBuf>,
    say: &dyn Fn(&str),
) -> Result<Tools> {
    let held = recall(cache, orchard);
    // Only where the network failed does the set kept here stand in.
    let fallback = |held: Option<Tools>, error: Error| match held {
        Some(held) if error.code == Code::Network => {
            say(&format!("Orchard's tools: {} can't be reached; using those of {}, fetched before", error.message, held.build));
            Ok(held)
        }
        Some(_) => Err(error),
        None => Err(error.context("Orchard's tools (needs the internet once)")),
    };
    let (base, name) = match newest {
        Ok(newest) => newest,
        Err(error) => return fallback(held, error),
    };
    // The same build: nothing to fetch. (`latest` names whichever release is newest.)
    if let Some(held) = held.as_ref().filter(|h| h.build == name && name != "latest") {
        return Ok(held.clone());
    }
    let newest = match set(&base, &name) {
        Ok(newest) => newest,
        Err(error) => return fallback(held, error),
    };
    if held.as_ref() != Some(&newest) {
        for r in [&newest.pongo, &newest.m1n1, &newest.board_data] {
            if let Err(error) = fetch_file(r) {
                return fallback(held, error);
            }
        }
    }
    remember(cache, orchard, &newest);
    Ok(newest)
}

fn fetch(base: &str, build: &str) -> Result<Tools> {
    let base = base.trim_end_matches('/');
    let mut sums = Http::probe(&format!("{base}/SHA256SUMS"), TIMEOUT)?;
    let size = sums.size() as usize;
    let text = String::from_utf8(sums.read_at(0, size)?).map_err(|_| Error::new(Code::Format, "SHA256SUMS is not UTF-8"))?;
    let pin = |name: &str| -> Result<Receipt> {
        let sha256 = text
            .lines()
            .find_map(|l| l.split_once("  ").filter(|(_, n)| n.trim_start_matches("./") == name).map(|(h, _)| h.to_owned()))
            .ok_or_else(|| Error::new(Code::NotFound, format!("orchard's release has no {name}")))?;
        let url = format!("{base}/{name}");
        let bytes = Http::probe(&url, TIMEOUT)?.size();
        Ok(Receipt { url, bytes, sha256, expanded_bytes: None })
    };
    Ok(Tools { build: build.to_owned(), pongo: pin("pongo.bin")?, m1n1: pin("m1n1.bin")?, board_data: pin("board-data.tar.gz")? })
}

/// One more file of orchard's newest release, by its name there, with the
/// hash the release lists for it; offline, the one read before.
pub fn published(cache: &Path, name: &str) -> Result<Receipt> {
    crate::channel::published(cache, &orchard_flow::Orchard::Latest, name)
}

fn to_json(r: &Receipt) -> Value {
    json!({"url": r.url, "bytes": r.bytes, "sha256": r.sha256})
}

fn from_json(v: &Value) -> Option<Receipt> {
    Some(Receipt { url: v["url"].as_str()?.to_owned(), bytes: v["bytes"].as_u64()?, sha256: v["sha256"].as_str()?.to_owned(), expanded_bytes: None })
}

fn remember(cache: &Path, orchard: &orchard_flow::Orchard, t: &Tools) {
    let v = json!({"orchard": orchard.name(), "build": t.build, "pongo": to_json(&t.pongo), "m1n1": to_json(&t.m1n1), "board_data": to_json(&t.board_data)});
    // Swapped in whole: a set half written is never read.
    let temp = cache.join(format!(".{LAST}.{}", std::process::id()));
    let _ = std::fs::create_dir_all(cache)
        .and_then(|()| std::fs::write(&temp, serde_json::to_vec_pretty(&v).expect("tools")))
        .and_then(|()| std::fs::rename(&temp, cache.join(LAST)));
}

/// The last set fetched for that Orchard (a set from before the choice
/// existed counts as the releases').
fn recall(cache: &Path, orchard: &orchard_flow::Orchard) -> Option<Tools> {
    let v: Value = serde_json::from_slice(&std::fs::read(cache.join(LAST)).ok()?).ok()?;
    if v["orchard"].as_str().unwrap_or("latest") != orchard.name() {
        return None;
    }
    // A set kept before the build was named is asked for again.
    let build = v["build"].as_str().unwrap_or_default().to_owned();
    Some(Tools { build, pongo: from_json(&v["pongo"])?, m1n1: from_json(&v["m1n1"])?, board_data: from_json(&v["board_data"])? })
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_flow::Orchard;
    use std::cell::RefCell;

    const BASE: &str = "https://github.com/OrchardLinux/orchard/releases/download";

    fn set(build: &str) -> Tools {
        let r = |n: &str| Receipt { url: format!("{BASE}/{build}/{n}"), bytes: 3, sha256: format!("{build}-{n}"), expanded_bytes: None };
        Tools { build: build.to_owned(), pongo: r("pongo.bin"), m1n1: r("m1n1.bin"), board_data: r("board-data.tar.gz") }
    }

    fn newest(build: &str) -> Result<(String, String)> {
        Ok((format!("{BASE}/{build}/"), build.to_owned()))
    }

    fn offline() -> Error {
        Error::new(Code::Network, "no route to host")
    }

    #[test]
    fn the_last_set_is_recalled() {
        let dir = tempfile::tempdir().unwrap();
        let tools = set("dev-1");
        let dev = Orchard::Dev;
        assert_eq!(recall(dir.path(), &dev), None);
        remember(dir.path(), &dev, &tools);
        assert_eq!(recall(dir.path(), &dev), Some(tools));
        assert_eq!(recall(dir.path(), &Orchard::Latest), None, "another Orchard's set");
    }

    /// A start waits for the network only where a file of the set is missing.
    #[test]
    fn a_whole_set_here_starts_without_asking() {
        assert_eq!(whole(Some(set("dev-1")), |_| true), Some(set("dev-1")));
        assert_eq!(whole(Some(set("dev-1")), |r| !r.url.ends_with("m1n1.bin")), None);
        assert_eq!(whole(None, |_| true), None);
        // Kept before the build was named: asked for again.
        let mut unnamed = set("dev-1");
        unnamed.build.clear();
        assert_eq!(whole(Some(unnamed), |_| true), None);
    }

    #[test]
    fn an_update_takes_the_newest_build() {
        let dir = tempfile::tempdir().unwrap();
        let fetched = RefCell::new(Vec::new());
        let fetch_file = |r: &Receipt| {
            fetched.borrow_mut().push(r.url.clone());
            Ok(PathBuf::new())
        };
        let said = RefCell::new(Vec::new());
        let say = |line: &str| said.borrow_mut().push(line.to_owned());
        // The first start, offline: an error.
        let e = choose(dir.path(), &Orchard::Dev, Err(offline()), |_, _| unreachable!(), fetch_file, &say).unwrap_err();
        assert_eq!(e.code, Code::Network);
        // Online: the newest set, its files fetched.
        let got = choose(dir.path(), &Orchard::Dev, newest("dev-1"), |_, b| Ok(set(b)), fetch_file, &say).unwrap();
        assert_eq!(got, set("dev-1"));
        assert_eq!(fetched.borrow().len(), 3);
        // The same build again: nothing more is asked or downloaded.
        let got = choose(dir.path(), &Orchard::Dev, newest("dev-1"), |_, _| unreachable!("same build"), fetch_file, &say).unwrap();
        assert_eq!(got, set("dev-1"));
        assert_eq!(fetched.borrow().len(), 3);
        // A newer build (the user's report: a fixed m1n1 published since).
        let got = choose(dir.path(), &Orchard::Dev, newest("dev-2"), |_, b| Ok(set(b)), fetch_file, &say).unwrap();
        assert_eq!(got, set("dev-2"));
        assert_eq!(fetched.borrow().len(), 6);
        assert!(fetched.borrow()[3..].iter().all(|u| u.contains("/dev-2/")));
        assert_eq!(recall(dir.path(), &Orchard::Dev), Some(set("dev-2")));
        assert!(said.borrow().is_empty());
        // Offline: the set kept, said once.
        let got = choose(dir.path(), &Orchard::Dev, Err(offline()), |_, _| unreachable!(), fetch_file, &say).unwrap();
        assert_eq!(got, set("dev-2"));
        assert_eq!(said.borrow().len(), 1);
        assert!(said.borrow()[0].contains("dev-2"), "{:?}", said.borrow());
        // Online, but the newest build's files can't be read: the set kept.
        let got = choose(dir.path(), &Orchard::Dev, newest("dev-3"), |_, _| Err(offline()), fetch_file, &say).unwrap();
        assert_eq!(got, set("dev-2"));
        // Not the network: an error.
        let e = choose(dir.path(), &Orchard::Dev, newest("dev-3"), |_, _| Err(Error::new(Code::Format, "bad")), fetch_file, &say);
        assert_eq!(e.unwrap_err().code, Code::Format);
    }

    #[test]
    fn a_newer_set_downloaded_in_part_leaves_the_kept_set_whole() {
        let dir = tempfile::tempdir().unwrap();
        let ok = |_: &Receipt| Ok(PathBuf::new());
        choose(dir.path(), &Orchard::Dev, newest("dev-1"), |_, b| Ok(set(b)), ok, &|_| {}).unwrap();
        // Pongo comes, m1n1 does not.
        let partial = |r: &Receipt| match r.url.ends_with("m1n1.bin") {
            true => Err(offline()),
            false => Ok(PathBuf::new()),
        };
        let got = choose(dir.path(), &Orchard::Dev, newest("dev-2"), |_, b| Ok(set(b)), partial, &|_| {}).unwrap();
        assert_eq!(got, set("dev-1"));
        assert_eq!(recall(dir.path(), &Orchard::Dev), Some(set("dev-1")));
        // A set kept before the build was named is read and asked for again.
        let v: Value = serde_json::from_slice(&std::fs::read(dir.path().join(LAST)).unwrap()).unwrap();
        let mut old = v.as_object().unwrap().clone();
        old.remove("build");
        std::fs::write(dir.path().join(LAST), serde_json::to_vec(&old).unwrap()).unwrap();
        let mut held = set("dev-1");
        held.build.clear();
        assert_eq!(recall(dir.path(), &Orchard::Dev), Some(held));
        let got = choose(dir.path(), &Orchard::Dev, newest("dev-1"), |_, b| Ok(set(b)), ok, &|_| {}).unwrap();
        assert_eq!(got, set("dev-1"));
    }

    /// The newest release has the three tools (network; run with --ignored).
    #[test]
    #[ignore]
    fn the_newest_release_has_them() {
        let t = fetch("https://github.com/OrchardLinux/orchard/releases/latest/download/", "latest").unwrap();
        assert!(t.pongo.bytes > 0 && t.m1n1.bytes > 0 && t.board_data.bytes > 0);
    }
}
