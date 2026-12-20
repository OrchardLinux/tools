//! orchard's recipes for a build: the data directory the person names, or a
//! copy of orchard's newest dev build kept in the cache.
//!
//! The dev build's source is the state its published kernels, m1n1 and tools
//! were built from, so a build from it finds them by key instead of
//! compiling. Every build takes the newest dev build's; the copy fetched
//! last stands in only where orchard's releases can't be reached (offline),
//! with what was fetched and built for it.
use crate::{published, read_text, write_text, RELEASES};
use orchard_cache::component::Components;
use orchard_cache::store::Store;
use orchard_cache::{Code, Context, Error, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Inside a copy: the dev build and commit it is.
pub const RECORD: &str = ".orchard-snapshot";
/// The build's own source (`git archive` of the tree it built, with the
/// kernel and m1n1 locks a dev build followed), checked against its
/// SHA256SUMS; GitHub's archive of the tag only for a build without one.
const ASSET: &str = "orchard-source.tar.gz";
const SOURCE: &str = "https://codeload.github.com/OrchardLinux/orchard/tar.gz/refs/tags";
const LIMIT: u64 = 256 << 20;

fn directory(store: &Store) -> PathBuf {
    store.dir().join("recipes")
}

/// The copy in use, if there is one.
pub fn existing(store: &Store) -> Option<PathBuf> {
    let directory = directory(store);
    let tag = read_text(&directory.join("current")).ok()?;
    let path = directory.join(tag.trim());
    path.join("kernel/build").is_file().then_some(path)
}

/// The recipes to build from: `explicit`, else the newest dev build's
/// (fetched when it is new). Where orchard's releases can't be reached, the
/// copy fetched last, whose kernel, m1n1 and tools the cache holds by their
/// keys: a build that worked once works again offline.
pub fn resolve(explicit: Option<&Path>, store: &Store, say: &dyn Fn(&str)) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path.to_owned());
    }
    offline(update(store, say), || existing(store), say)
}

/// The newest copy where it was fetched; where only the network failed,
/// the copy fetched last, said; else the error.
fn offline(newest: Result<PathBuf>, last: impl FnOnce() -> Option<PathBuf>, say: &dyn Fn(&str)) -> Result<PathBuf> {
    match newest {
        Err(error) if error.code == Code::Network => match last() {
            Some(path) => {
                let tag = record(&path).and_then(|r| r["tag"].as_str().map(str::to_owned)).unwrap_or_default();
                say(&format!("orchard's newest dev build can't be reached ({}); using the recipes of {tag}, fetched before", error.message));
                Ok(path)
            }
            None => Err(error),
        },
        newest => newest,
    }
}

/// What a copy says it is: `{tag, commit}`.
pub fn record(root: &Path) -> Option<Value> {
    serde_json::from_str(&read_text(&root.join(RECORD)).ok()?).ok()
}

/// Makes the newest dev build's source the copy in use.
pub fn update(store: &Store, say: &dyn Fn(&str)) -> Result<PathBuf> {
    let pointer =
        published::fetch_pointer(&format!("{RELEASES}/dev/latest.json")).map_err(|e| {
            e.context("orchard's newest dev build")
                .hint("connect to the network once, or point --data at an orchard checkout")
        })?;
    let pointer: Value =
        serde_json::from_slice(&pointer).map_err(|e| Error::new(Code::Format, e.to_string()))?;
    let tag = pointer["name"].as_str().unwrap_or("");
    let plain = !tag.is_empty()
        && tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        && !tag.starts_with('.');
    if !plain {
        return Err(Error::new(
            Code::Format,
            "the dev pointer names no build",
        ));
    }
    let directory = directory(store);
    let target = directory.join(tag);
    if !target.join("kernel/build").is_file() {
        say(&format!("Fetching orchard's recipes ({tag})"));
        std::fs::create_dir_all(&directory).context(directory.display())?;
        let temporary = tempfile::Builder::new()
            .prefix(".fetch-")
            .tempdir_in(&directory)
            .context(directory.display())?;
        let archive = temporary.path().join("source.tar.gz");
        // The tag's commit as committed lacks a dev build's followed locks:
        // a build from it would not find that build's kernel and m1n1.
        let listed = published::sums(&String::from_utf8_lossy(&published::fetch(
            &format!("{RELEASES}/{tag}/SHA256SUMS"),
            1 << 20,
        )?));
        match listed.get(ASSET) {
            Some(sha256) => {
                download(&format!("{RELEASES}/{tag}/{ASSET}"), &archive)?;
                let bytes = std::fs::read(&archive).context(archive.display())?;
                if crate::json::sha256(&bytes) != *sha256 {
                    return Err(Error::new(
                        Code::Format,
                        format!("the {tag} {ASSET} does not match its SHA256SUMS"),
                    ));
                }
            }
            None => download(&format!("{SOURCE}/{tag}"), &archive)?,
        }
        let unpacked = temporary.path().join("unpacked");
        published::extract(&archive, "", &unpacked)?;
        // The build's source is the tree itself; GitHub's archive holds one
        // directory, named after the repository and the tag.
        let top = if unpacked.join("kernel/build").is_file() {
            unpacked.clone()
        } else {
            let mut inner = std::fs::read_dir(&unpacked)
                .context(unpacked.display())?
                .flatten()
                .map(|i| i.path());
            match (inner.next(), inner.next()) {
                (Some(top), None) if top.join("kernel/build").is_file() => top,
                _ => {
                    return Err(Error::new(
                        Code::Format,
                        format!("the source of {tag} is not orchard's"),
                    ))
                }
            }
        };
        write_text(
            &top.join(RECORD),
            &crate::json::pretty(&json!({"tag": tag, "commit": pointer["commit"]})),
        )?;
        if let Err(error) = std::fs::rename(&top, &target) {
            // Another command fetched the same copy first.
            if !target.join("kernel/build").is_file() {
                return Err(Error::from(error).context(target.display()));
            }
        }
    }
    write_text(&directory.join("current"), &format!("{tag}\n"))?;
    remove_old(store, &directory, &target);
    Ok(target)
}

/// How many copies stay besides the one in use: payloads built from them
/// name files in them.
const KEEP: usize = 2;

/// Deletes copies that are not used again, and the example builds of the
/// ones kept, only while no build uses the cache: a running build reads its
/// recipes until it ends.
fn remove_old(store: &Store, directory: &Path, target: &Path) {
    let Ok(Some(_held)) = Components::open(store.dir()).and_then(|cache| cache.try_lock()) else {
        return;
    };
    let Ok(items) = std::fs::read_dir(directory) else {
        return;
    };
    let mut old: Vec<PathBuf> = items
        .flatten()
        .filter(|item| !item.file_name().to_string_lossy().starts_with('.'))
        .map(|item| item.path())
        .filter(|path| path.is_dir() && path != target)
        .collect();
    old.sort_by_key(|path| std::fs::metadata(path).and_then(|m| m.modified()).ok());
    for (index, path) in old.iter().rev().enumerate() {
        match index < KEEP {
            // Kept for its payloads; its examples are built again in the
            // copy in use.
            true => crate::examples::remove_builds(path),
            false => {
                let _ = std::fs::remove_dir_all(path);
            }
        }
    }
}

fn download(url: &str, to: &Path) -> Result<()> {
    let agent = orchard_cache::http::agent(url, Duration::from_secs(60))?;
    let mut response = agent
        .get(url)
        .call()
        .map_err(|e| Error::new(Code::Network, e.to_string()).context(url))?;
    let mut file = std::fs::File::create(to).context(to.display())?;
    let mut body = std::io::Read::take(response.body_mut().as_reader(), LIMIT + 1);
    let size = std::io::copy(&mut body, &mut file)
        .map_err(|e| Error::new(Code::Network, e.to_string()).context(url))?;
    if size > LIMIT {
        return Err(Error::new(
            Code::TooLarge,
            format!("{url} is larger than expected"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a failed network brings the copy fetched last in, and it says
    /// so; anything else that fails stays a failure.
    #[test]
    fn the_copy_fetched_last_stands_in_only_offline() {
        let dir = tempfile::tempdir().unwrap();
        let last = dir.path().join("dev-1");
        std::fs::create_dir_all(&last).unwrap();
        write_text(&last.join(RECORD), r#"{"tag": "dev-1"}"#).unwrap();
        let said = std::cell::RefCell::new(Vec::new());
        let say = |line: &str| said.borrow_mut().push(line.to_owned());
        let newest = dir.path().join("dev-2");
        assert_eq!(offline(Ok(newest.clone()), || Some(last.clone()), &say).unwrap(), newest);
        assert!(said.borrow().is_empty());
        let down = || Err(Error::new(Code::Network, "no route to host"));
        assert_eq!(offline(down(), || Some(last.clone()), &say).unwrap(), last);
        assert!(said.borrow()[0].contains("dev-1"), "{:?}", said.borrow());
        assert_eq!(offline(down(), || None, &say).unwrap_err().code, Code::Network);
        let broken = Err(Error::new(Code::Format, "the dev pointer names no build"));
        assert_eq!(offline(broken, || Some(last.clone()), &say).unwrap_err().code, Code::Format);
    }
}
