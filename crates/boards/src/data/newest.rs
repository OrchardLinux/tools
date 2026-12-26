//! Which of orchard's dev builds is the newest: what everything a device
//! is started or installed with comes from (its loaders, board data and
//! platform layers).
//!
//! Asked every time a device is used, with one small request: the dev
//! release's `latest.json`, with the short wait `orchard build` gives it,
//! so a computer without a network goes on with what it has at once. The
//! answer is kept in the cache directory (`data/dev-build.json`); where
//! orchard's releases can't be reached, the build named last stands in,
//! with one line saying so. A run asks once: all its parts come from one
//! build.
use orchard_cache::http;
use orchard_cache::{Code, Context, Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The dev release's pointer to its newest build.
pub const POINTER: &str = "https://github.com/OrchardLinux/orchard/releases/download/dev/latest.json";
/// How long the pointer may take, once more after a second: as long as
/// `orchard build` gives it.
const WAIT: Duration = Duration::from_secs(10);
/// A run (or the window app within this long) asks once.
const ASK_AGAIN: Duration = Duration::from_secs(600);

#[derive(Serialize, Deserialize)]
struct Last {
    name: String,
}

#[derive(Deserialize)]
struct Pointer {
    name: String,
}

/// The newest dev build's name (`dev-20261219.1526`): asked now, or where
/// orchard's releases can't be reached, the one named last.
pub fn dev_build(cache: &Path) -> Result<String> {
    static ASKED: Mutex<BTreeMap<PathBuf, (Instant, String)>> = Mutex::new(BTreeMap::new());
    // Held while asking: a second part of the run waits for the one answer.
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, name)) = asked.get(cache) {
        if at.elapsed() < ASK_AGAIN {
            return Ok(name.clone());
        }
    }
    let name = dev_build_with(cache, fetch_pointer, &|line| orchard_cache::note!("{line}"))?;
    asked.insert(cache.to_owned(), (Instant::now(), name.clone()));
    Ok(name)
}

/// [`dev_build`] with the pointer fetched by `fetch` and its line said by
/// `say`, never kept for the run.
pub fn dev_build_with(cache: &Path, fetch: impl FnOnce() -> Result<Vec<u8>>, say: &dyn Fn(&str)) -> Result<String> {
    match fetch().and_then(|bytes| name(&bytes)) {
        Ok(name) => {
            // Kept for offline; a failure to keep it changes nothing now.
            let _ = remember(cache, &name);
            Ok(name)
        }
        // Offline, or the pointer missing (between two builds, or a release
        // that lost it): the build named last, as offline.
        Err(error) if matches!(error.code, Code::Network | Code::NotFound) => match last(cache) {
            Some(name) => {
                say(&format!(
                    "orchard's newest dev build can't be reached ({}); using {name}, the newest fetched before",
                    error.message
                ));
                Ok(name)
            }
            None => Err(error
                .context("orchard's newest dev build")
                .hint("connect to the network once: what is fetched then works offline too")),
        },
        Err(error) => Err(error.context("orchard's newest dev build")),
    }
}

/// The build named last, if one was.
pub fn last(cache: &Path) -> Option<String> {
    let last: Last = serde_json::from_slice(&fs::read(path(cache)).ok()?).ok()?;
    plain(&last.name).then_some(last.name)
}

fn remember(cache: &Path, name: &str) -> Result<()> {
    let path = path(cache);
    let temp = path.with_extension(format!("json.{}", std::process::id()));
    fs::create_dir_all(path.parent().expect("the record has a directory"))
        .and_then(|()| fs::write(&temp, serde_json::to_vec(&Last { name: name.to_owned() }).expect("serializes")))
        .and_then(|()| fs::rename(&temp, &path))
        .context(path.display())
}

fn path(cache: &Path) -> PathBuf {
    cache.join("data/dev-build.json")
}

fn name(pointer: &[u8]) -> Result<String> {
    let pointer: Pointer = serde_json::from_slice(pointer)
        .map_err(|e| Error::new(Code::Format, e.to_string()))
        .context("latest.json")?;
    match plain(&pointer.name) {
        true => Ok(pointer.name),
        false => Err(Error::new(Code::Format, "latest.json names no build")),
    }
}

/// A name that is safe as one part of a URL and of a path.
pub fn plain(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// `latest.json`: one more try after a second, then a network error.
fn fetch_pointer() -> Result<Vec<u8>> {
    let once = || http::pointer(|| get(POINTER, WAIT));
    once().or_else(|error| match error.code {
        Code::Network => {
            std::thread::sleep(Duration::from_secs(1));
            once()
        }
        _ => Err(error),
    })
}

fn get(url: &str, wait: Duration) -> Result<Vec<u8>> {
    let network = |e: ureq::Error| Error::new(Code::Network, e.to_string()).context(url);
    let mut response = http::agent(url, wait)?.get(url).call().map_err(network)?;
    response.body_mut().with_config().limit(64 << 10).read_to_vec().map_err(network)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn offline() -> Result<Vec<u8>> {
        Err(Error::new(Code::Network, "no route to host"))
    }

    #[test]
    fn the_newest_is_asked_and_kept_for_offline() {
        let dir = tempfile::tempdir().unwrap();
        let said = RefCell::new(Vec::new());
        let say = |line: &str| said.borrow_mut().push(line.to_owned());
        // Never asked and offline: nothing to go on.
        let e = dev_build_with(dir.path(), offline, &say).unwrap_err();
        assert_eq!(e.code, Code::Network);
        let got = dev_build_with(dir.path(), || Ok(br#"{"name": "dev-20261219.1526", "commit": "ab"}"#.to_vec()), &say);
        assert_eq!(got.unwrap(), "dev-20261219.1526");
        assert!(said.borrow().is_empty());
        // Offline later: the build named last, said once.
        assert_eq!(dev_build_with(dir.path(), offline, &say).unwrap(), "dev-20261219.1526");
        assert_eq!(said.borrow().len(), 1);
        assert!(said.borrow()[0].contains("using dev-20261219.1526"), "{:?}", said.borrow());
    }

    #[test]
    fn a_missing_pointer_takes_the_kept_build_as_offline() {
        let dir = tempfile::tempdir().unwrap();
        let said = RefCell::new(Vec::new());
        let say = |line: &str| said.borrow_mut().push(line.to_owned());
        let missing = || Err(Error::new(Code::NotFound, "latest.json: not found"));
        // Nothing kept: still an error.
        assert_eq!(dev_build_with(dir.path(), missing, &say).unwrap_err().code, Code::NotFound);
        assert!(said.borrow().is_empty());
        remember(dir.path(), "dev-20261219.1526").unwrap();
        assert_eq!(dev_build_with(dir.path(), missing, &say).unwrap(), "dev-20261219.1526");
        assert_eq!(said.borrow().len(), 1);
        assert!(said.borrow()[0].contains("can't be reached (latest.json: not found); using dev-20261219.1526"), "{:?}", said.borrow());
    }

    #[test]
    fn a_pointer_that_names_no_build_is_an_error_not_offline() {
        let dir = tempfile::tempdir().unwrap();
        remember(dir.path(), "dev-1").unwrap();
        let e = dev_build_with(dir.path(), || Ok(br#"{"name": "../x"}"#.to_vec()), &|_| {}).unwrap_err();
        assert_eq!(e.code, Code::Format);
        assert_eq!(last(dir.path()).as_deref(), Some("dev-1"));
    }
}
