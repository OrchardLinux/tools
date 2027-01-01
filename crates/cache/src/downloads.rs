//! The downloaded files in the cache's `files` directory (the pinned files
//! of [`crate::pinned`]: a release's root image, its platform layer, the
//! programs a route runs) and the one size limit Orchard's own directories
//! keep: the build cache and these files together.
//!
//! Every such file can be made again: it is fetched once more from its
//! address the next time something needs it. So the least recently used go
//! first when the cache is over its limit, but never one a running command
//! holds: whatever takes a file from the cache holds it ([`hold`]) until it
//! ends, and a file is deleted only under its own exclusive lock
//! ([`remove`]). A partial file goes only when no download holds its lock.
use crate::component::{on_disk, try_lock};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// GiB Orchard's cache may use; `ORCHARD_CACHE_BUDGET_GB` changes it, 0
/// turns the limit off.
const BUDGET_GB: f64 = 20.0;

/// Bytes Orchard's cache may use, downloaded files and the build cache
/// together; 0: no limit.
pub fn budget() -> u64 {
    let gb = std::env::var("ORCHARD_CACHE_BUDGET_GB").ok().and_then(|v| v.parse().ok()).unwrap_or(BUDGET_GB);
    (gb * (1u64 << 30) as f64) as u64
}

/// One downloaded file, or what a download left of one.
#[derive(Debug, Clone)]
pub struct Download {
    pub path: PathBuf,
    pub size: u64,
    /// When it was last used (fetched, or taken from the cache).
    pub used: SystemTime,
    /// What a download left: `<sha256>.partial` (with its `.partial.upto`).
    pub partial: bool,
}

/// The files that are held until this process ends ([`hold`]).
static HELD: Mutex<Vec<File>> = Mutex::new(Vec::new());

fn is_sha256(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The downloaded files in `files` and the partial ones, least recently
/// used first. Nothing else there is listed: not the store's own files, not
/// locks, not firmware keys.
pub fn listed(files: &Path) -> Vec<Download> {
    let Ok(items) = fs::read_dir(files) else {
        return Vec::new();
    };
    let mut found: Vec<Download> = items
        .flatten()
        .filter_map(|item| {
            let name = item.file_name().to_string_lossy().into_owned();
            let partial = match name.strip_suffix(".partial") {
                Some(sha) if is_sha256(sha) => true,
                _ if is_sha256(&name) => false,
                _ => return None,
            };
            let meta = fs::symlink_metadata(item.path()).ok().filter(|m| m.is_file())?;
            let mut size = on_disk(&item.path());
            if partial {
                size += on_disk(&item.path().with_extension("partial.upto"));
            }
            Some(Download { path: item.path(), size, used: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), partial })
        })
        .collect();
    found.sort_by_key(|d| d.used);
    found
}

/// Holds the file at `path` until this process ends, so that nothing
/// deletes it while a command uses it, and marks it used now. False when
/// there is no file there any more (it was deleted just before): whoever
/// asked fetches it again.
pub fn hold(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(file) = File::open(path) else {
        return false;
    };
    if file.lock_shared().is_err() {
        return false;
    }
    // What was opened is still what the name points at.
    let same = match (file.metadata(), fs::metadata(path)) {
        (Ok(a), Ok(b)) => a.ino() == b.ino() && a.dev() == b.dev(),
        _ => false,
    };
    if !same {
        return false;
    }
    let _ = file.set_modified(SystemTime::now());
    HELD.lock().unwrap_or_else(|e| e.into_inner()).push(file);
    true
}

/// Deletes a downloaded file that nothing holds, or a partial one that no
/// download writes. False, and nothing deleted, when it is in use.
pub fn remove(download: &Download) -> bool {
    if download.partial {
        let sha = download.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let lock = download.path.with_file_name(format!(".{sha}.lock"));
        let Some(_held) = try_lock(&lock).ok().flatten() else {
            return false;
        };
        let _ = fs::remove_file(download.path.with_extension("partial.upto"));
        return fs::remove_file(&download.path).is_ok();
    }
    let Ok(file) = File::open(&download.path) else {
        return false;
    };
    // A holder in this process or another has it locked shared.
    if file.try_lock().is_err() {
        return false;
    }
    fs::remove_file(&download.path).is_ok()
}

/// Bytes the build cache under `root` takes on disk: components, work
/// directories, kernel trees, git objects and ccache.
pub fn build_usage(root: &Path) -> u64 {
    ["components", "work", "kernel-work", "git", "ccache"].iter().map(|d| on_disk(&root.join(d))).sum()
}

/// Bytes the downloaded files under `root` take, partial ones included.
pub fn usage(root: &Path) -> u64 {
    listed(&root.join("files")).iter().map(|d| d.size).sum()
}

/// After a download: deletes the least recently used downloaded files under
/// `root` that nothing holds until the cache (these and the build cache)
/// fits its [`budget`]. The build cache itself is fitted before a build
/// (orchard-build's `manage::fit`), which weighs both. Returns the bytes
/// freed.
pub fn keep_within(root: &Path, say: &dyn Fn(&str)) -> u64 {
    let limit = budget();
    if limit == 0 {
        return 0;
    }
    let downloads = listed(&root.join("files"));
    let mut used = build_usage(root) + downloads.iter().map(|d| d.size).sum::<u64>();
    let mut freed = 0;
    for download in downloads {
        if used <= limit {
            break;
        }
        if remove(&download) {
            used = used.saturating_sub(download.size);
            freed += download.size;
            say(&format!("cache: removed the download {} ({} bytes, least recently used)", name(&download.path), download.size));
        }
    }
    freed
}

/// A file's name, for what is said about it.
pub fn name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

    fn file(files: &Path, name: &str, size: usize, age: u64) -> PathBuf {
        let path = files.join(name);
        fs::write(&path, vec![1u8; size]).unwrap();
        let at = SystemTime::now() - Duration::from_secs(age);
        File::options().write(true).open(&path).unwrap().set_modified(at).unwrap();
        path
    }

    #[test]
    fn only_downloads_and_partial_ones_are_listed_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path();
        file(files, A, 10, 100);
        file(files, &format!("{B}.partial"), 10, 300);
        file(files, &format!("{B}.partial.upto"), 5, 300);
        file(files, &format!(".{C}.lock"), 0, 10);
        file(files, &format!("sha256-{C}"), 10, 500);
        file(files, &format!("key-{C}-{C}"), 10, 500);
        file(files, &format!("{C}.bad"), 10, 500);
        let names: Vec<String> = listed(files).iter().map(|d| name(&d.path)).collect();
        assert_eq!(names, [format!("{B}.partial"), A.to_owned()]);
    }

    #[test]
    fn a_held_file_stays_and_a_download_in_progress_too() {
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path();
        let held = file(files, A, 10, 100);
        assert!(hold(&held));
        let by_name = |n: &str| listed(files).into_iter().find(|d| name(&d.path) == n).unwrap();
        assert!(!remove(&by_name(A)), "a held file is kept");
        assert!(held.exists());
        // A partial file whose download holds its lock stays; once it ends, it goes.
        let partial = file(files, &format!("{B}.partial"), 10, 100);
        let upto = file(files, &format!("{B}.partial.upto"), 5, 100);
        let lock = try_lock(&files.join(format!(".{B}.lock"))).unwrap().unwrap();
        assert!(!remove(&by_name(&format!("{B}.partial"))));
        drop(lock);
        assert!(remove(&by_name(&format!("{B}.partial"))));
        assert!(!partial.exists() && !upto.exists());
        // One nobody holds goes.
        let free = file(files, C, 10, 100);
        assert!(remove(&by_name(C)));
        assert!(!free.exists());
        // Gone before it could be held: the caller fetches it again.
        assert!(!hold(&free));
    }

    #[test]
    fn keeping_within_the_budget_removes_the_least_recently_used() {
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path().join("files");
        fs::create_dir_all(&files).unwrap();
        let mb = 1 << 20;
        let oldest = file(&files, A, 3 * mb, 300);
        let older = file(&files, B, 3 * mb, 200);
        let newest = file(&files, C, 3 * mb, 100);
        // 9 MiB of downloads against a limit of 7 MiB: the oldest goes.
        std::env::set_var("ORCHARD_CACHE_BUDGET_GB", format!("{}", 7.0 / 1024.0));
        let freed = keep_within(dir.path(), &|_| {});
        assert!(freed >= 3 * mb as u64);
        assert!(!oldest.exists() && older.exists() && newest.exists());
        // One this run holds stays, however old: the next one goes instead.
        assert!(hold(&older));
        file(&files, A, 3 * mb, 400);
        std::env::set_var("ORCHARD_CACHE_BUDGET_GB", format!("{}", 4.0 / 1024.0));
        keep_within(dir.path(), &|_| {});
        assert!(older.exists(), "held");
        assert!(!files.join(A).exists() && !newest.exists());
        std::env::set_var("ORCHARD_CACHE_BUDGET_GB", "0");
        assert_eq!(keep_within(dir.path(), &|_| {}), 0);
        std::env::remove_var("ORCHARD_CACHE_BUDGET_GB");
    }
}
