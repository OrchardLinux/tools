//! orchard's board data, fetched from the main branch on GitHub and kept in
//! the cache directory. Used when no local data directory is given.
use orchard_cache::http;
use orchard_cache::store::Store;
use orchard_cache::{Code, Context, Error, Result};
use orchard_formats::tar;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const URL: &str = "https://codeload.github.com/OrchardLinux/orchard/tar.gz/refs/heads/main";
const TIMEOUT: Duration = Duration::from_secs(30);
/// How long an answer from main counts, in seconds.
const ASK_AGAIN: u64 = 600;
/// In a staged copy: the [`Copy`] it is.
const STAGED_COPY: &str = ".source.json";
/// Archives larger than this are refused, compressed or not.
const MAX_ARCHIVE: u64 = 256 << 20;
/// The parts of the repository that are board data.
const KEEP: &[&str] = &[
    "devices/",
    "chips/",
    "platforms/",
    "features.toml",
    "boot-paths.toml",
    "routes.toml",
];

/// Where the board data in use came from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Copy {
    /// The commit of main the copy was made from.
    pub commit: Option<String>,
    etag: Option<String>,
    /// When the copy was last fetched or confirmed unchanged, in Unix seconds.
    pub checked: u64,
}

/// The board data directory, and the copy it holds if it came from GitHub.
pub struct Data {
    pub dir: PathBuf,
    pub copy: Option<Copy>,
}

/// The data to use: `explicit` if given, otherwise the copy of main here,
/// at once. A newer one that [`stage`] fetched is put in place first, once
/// per run, never under a command that is reading. Only where there is no
/// copy yet is main waited for.
pub fn resolve(explicit: Option<&Path>, store: &Store) -> Result<Data> {
    if let Some(dir) = explicit {
        return Ok(Data {
            dir: dir.to_owned(),
            copy: None,
        });
    }
    static TAKEN: AtomicBool = AtomicBool::new(false);
    // Once per run: later parts of it read the same copy.
    if !TAKEN.swap(true, Ordering::SeqCst) {
        take_staged(store)?;
    }
    let Some(copy) = read_copy(store) else {
        return update(store);
    };
    Ok(Data {
        dir: current(store),
        copy: Some(copy),
    })
}

impl Data {
    /// Whether it is a copy that main was not asked about for a while.
    pub fn due(&self) -> bool {
        self.copy.as_ref().is_some_and(|copy| now().saturating_sub(copy.checked) >= ASK_AGAIN)
    }
}

/// The data to use without fetching anything: `explicit`, or the copy from
/// main if there is one.
pub fn existing(explicit: Option<&Path>, store: &Store) -> Option<PathBuf> {
    match explicit {
        Some(dir) => Some(dir.to_owned()),
        None => read_copy(store).map(|_| current(store)),
    }
}

/// Fetches main now, unless it is unchanged since the last copy.
pub fn update(store: &Store) -> Result<Data> {
    let copy = match fetch(read_copy(store))? {
        Fetched::Unchanged(copy) => copy,
        Fetched::New(bytes, etag) => {
            let archive = tar::read(&bytes).context(URL)?;
            let fresh = unpack(store, &archive)?;
            swap_in(store, &fresh)?;
            Copy { commit: archive.comment, etag, checked: now() }
        }
    };
    let _ = fs::remove_dir_all(staged(store));
    write_copy(store, &copy)?;
    Ok(Data {
        dir: current(store),
        copy: Some(copy),
    })
}

/// Fetches main where it changed and leaves it beside the copy in use, for
/// the next command ([`resolve`]).
pub fn stage(store: &Store) -> Result<()> {
    match fetch(read_copy(store))? {
        Fetched::Unchanged(copy) => write_copy(store, &copy),
        Fetched::New(bytes, etag) => {
            let archive = tar::read(&bytes).context(URL)?;
            let fresh = unpack(store, &archive)?;
            stage_unpacked(store, &fresh, &Copy { commit: archive.comment, etag, checked: now() })
        }
    }
}

/// Names the unpacked data at `fresh` as the next copy, whole with its record.
fn stage_unpacked(store: &Store, fresh: &Path, copy: &Copy) -> Result<()> {
    fs::write(fresh.join(STAGED_COPY), serde_json::to_vec(copy).expect("copy serializes")).context(fresh.display())?;
    let staged = staged(store);
    let _ = fs::remove_dir_all(&staged);
    fs::rename(fresh, &staged).context(staged.display())
}

/// Puts the copy an earlier command fetched in place, if there is one.
fn take_staged(store: &Store) -> Result<()> {
    let mine = store.dir().join("data").join(format!(".new-{}", std::process::id()));
    let _ = fs::remove_dir_all(&mine);
    // The rename takes it: another command at the same time finds none.
    if fs::rename(staged(store), &mine).is_err() {
        return Ok(());
    }
    let copy = fs::read(mine.join(STAGED_COPY)).ok().and_then(|text| serde_json::from_slice::<Copy>(&text).ok());
    let Some(copy) = copy else {
        let _ = fs::remove_dir_all(&mine);
        return Ok(());
    };
    swap_in(store, &mine)?;
    write_copy(store, &copy)
}

/// What main answered: unchanged since the copy, or its archive and ETag.
enum Fetched {
    Unchanged(Copy),
    New(Vec<u8>, Option<String>),
}

fn fetch(old: Option<Copy>) -> Result<Fetched> {
    let agent = http::agent(URL, TIMEOUT)?;
    let mut request = agent.get(URL);
    if let Some(etag) = old.as_ref().and_then(|c| c.etag.as_deref()) {
        request = request.header("If-None-Match", etag);
    }
    let mut response = request
        .call()
        .map_err(|e| Error::new(Code::Network, e.to_string()).context(URL))?;
    // Not modified: main is unchanged since the copy was made.
    if response.status().as_u16() == 304 {
        let old = old.ok_or_else(|| {
            Error::new(
                Code::Network,
                "server answered not modified to a first fetch",
            )
            .context(URL)
        })?;
        return Ok(Fetched::Unchanged(Copy { checked: now(), ..old }));
    }
    let etag = response
        .headers()
        .get("ETag")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let compressed = response
        .body_mut()
        .with_config()
        .limit(MAX_ARCHIVE)
        .read_to_vec()
        .map_err(|e| Error::new(Code::Network, e.to_string()).context(URL))?;
    let mut bytes = Vec::new();
    flate2::read::GzDecoder::new(&compressed[..])
        .take(MAX_ARCHIVE + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::new(Code::Format, e.to_string()).context(URL))?;
    if bytes.len() as u64 > MAX_ARCHIVE {
        return Err(Error::new(Code::TooLarge, "archive is too large").context(URL));
    }
    Ok(Fetched::New(bytes, etag))
}

/// Writes the board data from `archive` beside the current copy.
fn unpack(store: &Store, archive: &tar::Archive) -> Result<PathBuf> {
    let root = store.dir().join("data");
    let fresh = root.join(format!(".fetch-{}", std::process::id()));
    let _ = fs::remove_dir_all(&fresh);
    let mut kept = 0;
    for file in &archive.files {
        // Paths start with the snapshot's top directory, such as `orchard-main/`.
        let Some((_, path)) = file.path.split_once('/') else {
            continue;
        };
        if !KEEP.iter().any(|k| path.starts_with(k))
            || path.split('/').any(|c| c == ".." || c.is_empty())
        {
            continue;
        }
        let target = fresh.join(path);
        fs::create_dir_all(target.parent().unwrap()).context(target.display())?;
        fs::write(&target, file.data).context(target.display())?;
        kept += 1;
    }
    if kept == 0 || !fresh.join("devices").is_dir() {
        let _ = fs::remove_dir_all(&fresh);
        return Err(Error::new(Code::Format, "archive holds no board data").context(URL));
    }
    Ok(fresh)
}

/// Makes the data at `fresh` the current copy.
fn swap_in(store: &Store, fresh: &Path) -> Result<()> {
    let old = store.dir().join("data").join(format!(".old-{}", std::process::id()));
    let current = current(store);
    if current.exists() {
        fs::rename(&current, &old).context(current.display())?;
    }
    fs::rename(fresh, &current).context(current.display())?;
    let _ = fs::remove_dir_all(&old);
    Ok(())
}

fn current(store: &Store) -> PathBuf {
    store.dir().join("data/current")
}

/// The next copy, fetched in the background.
fn staged(store: &Store) -> PathBuf {
    store.dir().join("data/next")
}

fn read_copy(store: &Store) -> Option<Copy> {
    let text = fs::read_to_string(store.dir().join("data/source.json")).ok()?;
    let copy: Copy = serde_json::from_str(&text).ok()?;
    current(store).join("devices").is_dir().then_some(copy)
}

fn write_copy(store: &Store, copy: &Copy) -> Result<()> {
    let path = store.dir().join("data/source.json");
    let temp = path.with_extension(format!("json.{}", std::process::id()));
    fs::write(&temp, serde_json::to_vec(copy).expect("copy serializes"))
        .and_then(|_| fs::rename(&temp, &path))
        .context(path.display())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(commit: &str) -> Copy {
        Copy { commit: Some(commit.into()), etag: Some(format!("etag-{commit}")), checked: 1 }
    }

    fn unpacked(store: &Store, commit: &str) -> PathBuf {
        let dir = store.dir().join("data").join(format!(".fetch-{commit}"));
        fs::create_dir_all(dir.join("devices")).unwrap();
        fs::write(dir.join("devices/which"), commit).unwrap();
        dir
    }

    /// A background update leaves the copy in use alone; the next command
    /// puts it in place, with its record.
    #[test]
    fn a_staged_copy_is_taken_by_the_next_command() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(Some(dir.path())).unwrap();
        let which = || fs::read_to_string(current(&store).join("devices/which")).unwrap();
        swap_in(&store, &unpacked(&store, "one")).unwrap();
        write_copy(&store, &copy("one")).unwrap();
        stage_unpacked(&store, &unpacked(&store, "two"), &copy("two")).unwrap();
        assert_eq!(which(), "one");
        assert_eq!(read_copy(&store).unwrap().commit.as_deref(), Some("one"));
        take_staged(&store).unwrap();
        assert_eq!(which(), "two");
        assert_eq!(read_copy(&store).unwrap().commit.as_deref(), Some("two"));
        assert!(!staged(&store).exists());
        let used = |checked| Data { dir: current(&store), copy: Some(Copy { checked, ..copy("two") }) };
        assert!(used(1).due() && !used(now()).due());
        // Nothing staged: nothing changes.
        take_staged(&store).unwrap();
        assert_eq!(which(), "two");
    }
}
