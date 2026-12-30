//! The default distribution (Omarchy A) and the Orchard package repository
//! for a build started in a Mesa tree without a checkout of either: a
//! checkout of each one's `main`, kept in the cache (`checkouts/NAME`) and
//! moved to the newest `main` at each such build, the way the recipes are a
//! copy of orchard's newest dev build. Nobody edits these checkouts; their
//! own build output (`out/`) stays in them, and of the distribution's
//! releases only the newest is kept.
use crate::sources::git;
use orchard_cache::component::{lock, Lock};
use orchard_cache::store::Store;
use orchard_cache::{Code, Context, Error, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The distribution a Mesa tree's build builds by default.
pub const DISTRIBUTION: &str = "omarchy-a";
/// The Orchard package repository.
pub const PACKAGES: &str = "packages";

/// A checkout in the cache, used by this build alone while it lives.
pub struct Checkout {
    pub path: PathBuf,
    _lock: Lock,
}

fn url(name: &str) -> String {
    format!("https://github.com/OrchardLinux/{name}.git")
}

fn run(command: &mut Command) -> bool {
    let _running = crate::Running::new();
    command
        .stdin(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// OrchardLinux/`name` at its newest `main`, cloned into the cache the
/// first time. Without the network the checkout already there is used.
/// The clone has every commit and tag (a version is described from them)
/// and fetches file contents only as they are checked out.
pub fn checkout(store: &Store, name: &str, say: &dyn Fn(&str)) -> Result<Checkout> {
    checkout_from(store, name, &url(name), say)
}

fn checkout_from(store: &Store, name: &str, url: &str, say: &dyn Fn(&str)) -> Result<Checkout> {
    let directory = store.dir().join("checkouts");
    std::fs::create_dir_all(&directory).context(directory.display())?;
    let path = directory.join(name);
    let held = lock(&directory.join(format!("{name}.lock")), true, &|| {
        say(&format!("Waiting for another build to finish with {} ...", path.display()));
    })?;
    if !path.join(".git").exists() {
        say(&format!("Cloning OrchardLinux/{name} (main) into {}", path.display()));
        let temporary = tempfile::Builder::new()
            .prefix(".clone-")
            .tempdir_in(&directory)
            .context(directory.display())?;
        let clone = temporary.path().join(name);
        let cloned = run(Command::new("git")
            .args(["clone", "-q", "--filter=blob:none", "--single-branch", "--branch", "main", url])
            .arg(&clone));
        if !cloned {
            return Err(Error::new(Code::Network, format!("git could not clone {url}"))
                .hint(format!("connect to the network once, or put a checkout of OrchardLinux/{name} beside the tree")));
        }
        std::fs::rename(&clone, &path).context(path.display())?;
    } else if run(Command::new("git")
        .arg("-C")
        .arg(&path)
        // --force: the distribution moves some tags (dev, nightly) with
        // every dev build, and git refuses to move a tag it has already
        // fetched without it, which fails the whole fetch.
        .args(["fetch", "-q", "--force", "--tags", "origin", "main"]))
    {
        let moved = run(Command::new("git")
            .arg("-C")
            .arg(&path)
            .args(["checkout", "-q", "--force", "--detach", "FETCH_HEAD"]));
        if !moved {
            return Err(Error::new(Code::Build, format!("git could not check out the newest main in {}", path.display())));
        }
    } else {
        say(&format!("Could not reach {url}; building from the main fetched before"));
    }
    let commit = git(&path, &["rev-parse", "--short=12", "HEAD"], &[])?;
    say(&format!("OrchardLinux/{name}: main at {commit} ({})", path.display()));
    Ok(Checkout { path, _lock: held })
}

/// Whether `path` is one of these checkouts.
pub fn is_cached(store: &Store, path: &Path) -> bool {
    path.starts_with(store.dir().join("checkouts"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::tests::{advance, upstream};
    use std::cell::RefCell;

    fn tag(url: &str, name: &str) {
        let source = Path::new(url.trim_start_matches("file://"));
        git(source, &["tag", "-f", name], &[]).unwrap();
    }

    #[test]
    fn a_moved_tag_upstream_still_brings_the_newest_main() {
        let dir = tempfile::tempdir().unwrap();
        let (url, first) = upstream(dir.path());
        tag(&url, "dev");
        let store = Store::open(Some(&dir.path().join("cache"))).unwrap();
        let said = RefCell::new(Vec::<String>::new());
        let say = |line: &str| said.borrow_mut().push(line.to_owned());
        let made = checkout_from(&store, "demo", &url, &say).unwrap();
        assert_eq!(git(&made.path, &["rev-parse", "HEAD"], &[]).unwrap(), first);
        assert_eq!(git(&made.path, &["rev-parse", "dev^{commit}"], &[]).unwrap(), first);
        drop(made);
        // The distribution's dev build moves its tag to the new main.
        let second = advance(&url);
        tag(&url, "dev");
        said.borrow_mut().clear();
        let made = checkout_from(&store, "demo", &url, &say).unwrap();
        assert_eq!(git(&made.path, &["rev-parse", "HEAD"], &[]).unwrap(), second);
        assert_eq!(git(&made.path, &["rev-parse", "dev^{commit}"], &[]).unwrap(), second);
        assert!(!said.borrow().iter().any(|line| line.contains("Could not reach")), "{:?}", said.borrow());
        drop(made);
        // Without the network the checkout already there is used.
        git(&store.dir().join("checkouts/demo"), &["remote", "set-url", "origin", "file:///nonexistent/demo.git"], &[])
            .unwrap();
        said.borrow_mut().clear();
        let made = checkout_from(&store, "demo", &url, &say).unwrap();
        assert_eq!(git(&made.path, &["rev-parse", "HEAD"], &[]).unwrap(), second);
        assert!(said.borrow().iter().any(|line| line.contains("Could not reach")), "{:?}", said.borrow());
    }
}
