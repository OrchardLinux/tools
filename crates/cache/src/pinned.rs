//! A pinned file (an address, a size and a SHA-256) fetched into a directory
//! of the cache: `<sha256>` once it is complete and checked,
//! `<sha256>.partial` until then.
//!
//! A download writes its ranges in any order into a partial file of the
//! full length, and cuts it back to what is complete in order when it
//! stops. A process that is killed cuts nothing, so beside the partial file
//! `<sha256>.partial.upto` says how far it is complete in order, with the
//! SHA-256 of exactly those bytes. The next download keeps them only when
//! the bytes in the file have that hash: a record that is old, damaged,
//! another file's or ahead of what reached the disk proves nothing, and the
//! download starts over. The record is written under the download's lock.
//!
//! One download of a file at a time, across processes: a second orchard
//! that wants the same file waits for the first and takes what it made. Two
//! writers on one partial file break each other (each sizes and cuts it as
//! its own).
//!
//! A download whose checksum does not match is not the end: it is set aside
//! and the file is fetched once more, from its start, in one request. When
//! that one matches, the run log says where the first differed from it.
use crate::http::{self, Http};
use crate::{Code, Error, Result};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::hash::{Hash, Hasher};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// What a release states about a file.
pub struct Pin<'a> {
    pub url: &'a str,
    pub bytes: u64,
    pub sha256: &'a str,
}

/// A pinned file in the cache, and what it took to get it there.
pub struct Fetched {
    pub path: PathBuf,
    /// Bytes that came over the network; none when the file was there.
    pub fetched: u64,
    /// Bytes an earlier run had left.
    pub kept: u64,
    pub took: Duration,
}

/// Between two looks at whether another orchard still downloads the file.
const WAIT: Duration = Duration::from_millis(200);
/// The least time between two records of how far a partial file is
/// complete: each one flushes the file first, and a killed download loses
/// no more than this much of what was in order.
const RECORD_EVERY: Duration = Duration::from_secs(1);

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The file in `files`, fetching what is missing, several ranges at once.
/// `progress` hears the bytes that are in; it starts again from zero when
/// the file is fetched a second time. `go` is asked every moment: `Ok(None)`
/// when it said no, with what is in order kept for the next call. `say`
/// gets lines for the run log.
pub fn fetch(
    pin: &Pin,
    files: &Path,
    timeout: Duration,
    progress: &mut dyn FnMut(u64),
    go: &dyn Fn() -> bool,
    say: &dyn Fn(&str),
) -> Result<Option<Fetched>> {
    std::fs::create_dir_all(files)?;
    let place = files.join(pin.sha256);
    let there = || std::fs::metadata(&place).is_ok_and(|m| m.len() == pin.bytes);
    let reused = || Fetched { path: place.clone(), fetched: 0, kept: 0, took: Duration::ZERO };
    // Held from here on, so that nothing that keeps the cache within its
    // limit deletes it while this command uses it (crate::downloads).
    if there() && crate::downloads::hold(&place) {
        return Ok(Some(reused()));
    }
    let name = pin.url.rsplit('/').next().unwrap_or(pin.url);
    let Some(_hold) = Hold::take(&files.join(format!(".{}.lock", pin.sha256)), go, &|| {
        say(&format!("download {name}: another orchard is downloading it; waiting for that one"))
    })?
    else {
        return Ok(None);
    };
    if there() && crate::downloads::hold(&place) {
        return Ok(Some(reused()));
    }
    let partial = files.join(format!("{}.partial", pin.sha256));
    let aside = files.join(format!("{}.bad", pin.sha256));
    let _ = std::fs::remove_file(&aside);
    let started = Instant::now();

    let record = files.join(format!("{}.partial.upto", pin.sha256));
    let mut hash = Sha256::new();
    let kept = match resume(&partial, pin.bytes, &mut hash) {
        0 => recorded(&partial, &record, pin, &mut hash),
        kept => kept,
    };
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(kept == 0).open(&partial)?;
    let http = Http::new(pin.url, pin.bytes, timeout)?;
    let finished = {
        let mut upto = Upto::open(&record, &file, pin, kept, &hash);
        http.download_marking(&file, kept, &mut hash, progress, go, &mut |at, hash| upto.mark(at, hash))
    };
    let ranges = http::ranges_of(pin.bytes - kept);
    let asked_again = http.notes();
    if !asked_again.is_empty() || kept > 0 {
        say(&format!(
            "download {name}: {ranges} ranges, {kept} bytes kept from before{}",
            asked_again.iter().map(|n| format!("; {n}")).collect::<String>()
        ));
    }
    if !finished? {
        return Ok(None);
    }
    file.sync_all()?;
    drop(file);
    // The record is about the partial file as its ranges came in: not
    // about the finished file, nor about a second copy in its place.
    let _ = std::fs::remove_file(&record);
    let first = hex(&hash.finalize());
    let mut fetched = pin.bytes - kept;
    if first != pin.sha256 {
        say(&format!(
            "download {name}: SHA-256 is {first}, the release expects {} ({ranges} ranges, {kept} bytes kept from \
             before); fetching it again in one request",
            pin.sha256
        ));
        std::fs::rename(&partial, &aside)?;
        let again = in_one(pin, &partial, timeout, progress, go, say, name);
        let second = match again {
            Ok(Some(second)) => second,
            other => {
                let _ = std::fs::remove_file(&aside);
                let _ = std::fs::remove_file(&partial);
                return other.map(|_| None);
            }
        };
        if second != pin.sha256 {
            let _ = std::fs::remove_file(&aside);
            let _ = std::fs::remove_file(&partial);
            return Err(Error::new(Code::Format, format!("SHA-256 is {second}, the release expects {}", pin.sha256))
                .context(pin.url));
        }
        match differences(&aside, &partial) {
            Ok(found) => say(&format!("download {name}: the second copy matches. The first {found}")),
            Err(e) => say(&format!("download {name}: the second copy matches; the first could not be compared: {e}")),
        }
        let _ = std::fs::remove_file(&aside);
        fetched += pin.bytes;
    }
    // Held before it gets its name: the file it becomes is never unheld.
    crate::downloads::hold(&partial);
    std::fs::rename(&partial, &place)?;
    Ok(Some(Fetched { path: place, fetched, kept, took: started.elapsed() }))
}

/// The whole file into a new `partial`, in one request: its SHA-256, or
/// `None` when it was stopped.
fn in_one(
    pin: &Pin,
    partial: &Path,
    timeout: Duration,
    progress: &mut dyn FnMut(u64),
    go: &dyn Fn() -> bool,
    say: &dyn Fn(&str),
    name: &str,
) -> Result<Option<String>> {
    let file = OpenOptions::new().read(true).write(true).create_new(true).open(partial)?;
    let http = Http::new(pin.url, pin.bytes, timeout)?;
    let mut hash = Sha256::new();
    let finished = http.download_in_one(&file, &mut hash, progress, go);
    for note in http.notes() {
        say(&format!("download {name}, second time: {note}"));
    }
    if !finished? {
        return Ok(None);
    }
    file.sync_all()?;
    Ok(Some(hex(&hash.finalize())))
}

/// The bytes of an unfinished download that are kept: all of `partial`
/// while it is shorter than the file, hashed into `hash`. Zero where there
/// is none or it can't be read; the download then starts over. One as long
/// as the file was cut off mid-download (it is sized first and its ranges
/// come in any order) and may have holes: zero here too, and [`recorded`]
/// says what of it is kept.
pub fn resume(partial: &Path, bytes: u64, hash: &mut Sha256) -> u64 {
    let Ok(mut file) = File::open(partial) else { return 0 };
    if !file.metadata().is_ok_and(|m| m.len() > 0 && m.len() < bytes) {
        return 0;
    }
    let mut read = Sha256::new();
    let mut buffer = vec![0u8; BLOCK];
    let mut kept = 0u64;
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                read.update(&buffer[..n]);
                kept += n as u64;
            }
            Err(_) => return 0,
        }
    }
    *hash = read;
    kept
}

/// The record's one line. It has the same length each time it is written
/// for a file, so a new one replaces the old one in place, in one write.
fn record_line(pin: &Pin, upto: u64, hash: &Sha256) -> String {
    format!("orchard-partial-1 {:020} {} {upto:020} {}\n", pin.bytes, pin.sha256, hex(&hash.clone().finalize()))
}

/// The bytes of a download that was killed which are kept: the first of
/// `partial`, as far as `record` says they are complete in order, hashed
/// into `hash`. Zero, and the download starts over, unless the partial file
/// has the file's full length (a shorter one was cut back and needs no
/// record), the record is whole and for this file, and the bytes it speaks
/// of are in the partial file and have the hash it states. That last check
/// is what keeps a hole from being taken as data, whoever wrote the record
/// and whatever happened to either file since.
fn recorded(partial: &Path, record: &Path, pin: &Pin, hash: &mut Sha256) -> u64 {
    let Ok(file) = File::open(partial) else { return 0 };
    if !file.metadata().is_ok_and(|m| m.len() == pin.bytes) {
        return 0;
    }
    // A record is one short line; anything long is not one.
    if !std::fs::metadata(record).is_ok_and(|m| m.len() <= 1024) {
        return 0;
    }
    let Ok(mut line) = std::fs::read_to_string(record) else { return 0 };
    // A line that a torn write cut short has no end.
    if line.pop() != Some('\n') {
        return 0;
    }
    let fields: Vec<&str> = line.split(' ').collect();
    let &["orchard-partial-1", bytes, sha256, upto, stated] = fields.as_slice() else { return 0 };
    let (Ok(bytes), Ok(upto)) = (bytes.parse::<u64>(), upto.parse::<u64>()) else { return 0 };
    if bytes != pin.bytes || sha256 != pin.sha256 || upto == 0 || upto > pin.bytes {
        return 0;
    }
    let mut read = Sha256::new();
    let mut buffer = vec![0u8; BLOCK];
    let mut first = file.take(upto);
    let mut kept = 0u64;
    loop {
        match first.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                read.update(&buffer[..n]);
                kept += n as u64;
            }
            Err(_) => return 0,
        }
    }
    if kept != upto || hex(&read.clone().finalize()) != stated {
        return 0;
    }
    *hash = read;
    kept
}

/// The record beside a partial file while it is downloaded.
struct Upto<'a> {
    /// None when it can't be written: the download goes on without one.
    record: Option<File>,
    partial: &'a File,
    pin: &'a Pin<'a>,
    written: Option<Instant>,
}

impl<'a> Upto<'a> {
    /// `kept` bytes of `partial` are in `hash` already. With none, an old
    /// record goes: it is not about the file that is written now.
    fn open(path: &Path, partial: &'a File, pin: &'a Pin<'a>, kept: u64, hash: &Sha256) -> Upto<'a> {
        if kept == 0 {
            let _ = std::fs::remove_file(path);
        }
        let record = OpenOptions::new().write(true).create(true).truncate(false).open(path).ok();
        let mut upto = Upto { record, partial, pin, written: None };
        if kept > 0 {
            // Before the partial file gets its full length again: from
            // then on only the record says what of it is complete.
            upto.mark(kept, hash);
        }
        upto
    }

    /// The first `upto` bytes of the partial file are complete and in
    /// `hash`. Not more often than `RECORD_EVERY`. The file is flushed
    /// first, so the record is not ahead of the disk. Where that or the
    /// write fails, the record before it stands: it is still true.
    fn mark(&mut self, upto: u64, hash: &Sha256) {
        if self.written.is_some_and(|at| at.elapsed() < RECORD_EVERY) {
            return;
        }
        let Some(mut record) = self.record.as_ref() else { return };
        if self.partial.sync_data().is_err() {
            return;
        }
        let line = record_line(self.pin, upto, hash);
        let wrote = record.seek(SeekFrom::Start(0)).and_then(|_| record.write_all(line.as_bytes()));
        if wrote.and_then(|()| record.sync_data()).is_ok() {
            self.written = Some(Instant::now());
        }
    }
}

/// One process at a file's download: an exclusive lock on a file beside
/// it, which the operating system releases when its holder ends, however
/// it ends.
struct Hold {
    _file: File,
    path: PathBuf,
}

impl Hold {
    /// Waits for the lock, asking `go` meanwhile: `None` when it said no.
    /// `waiting` hears once that another process holds it.
    fn take(path: &Path, go: &dyn Fn() -> bool, waiting: &dyn Fn()) -> Result<Option<Hold>> {
        let mut told = false;
        loop {
            let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
            loop {
                match file.try_lock() {
                    Ok(()) => break,
                    Err(TryLockError::WouldBlock) => {
                        if !go() {
                            return Ok(None);
                        }
                        if !std::mem::replace(&mut told, true) {
                            waiting();
                        }
                        std::thread::sleep(WAIT);
                    }
                    // A file system without locks: as it was before there
                    // were any. A download that another one breaks is
                    // fetched again.
                    Err(TryLockError::Error(_)) => break,
                }
            }
            // Its last holder removed the file on leaving: the lock that
            // counts is on the file of that name now.
            if named(&file, path) {
                return Ok(Some(Hold { _file: file, path: path.to_owned() }));
            }
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        // Removed while still held, so the directory keeps no lock files:
        // whoever waits on this one sees that it is gone and takes the lock
        // on a new one. Elsewhere a file that is open can't be removed, and
        // an empty one stays.
        if cfg!(unix) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Whether an open file is the one at `path`.
#[cfg(unix)]
fn named(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (file.metadata(), std::fs::metadata(path)) {
        (Ok(open), Ok(named)) => (open.dev(), open.ino()) == (named.dev(), named.ino()),
        _ => false,
    }
}

#[cfg(not(unix))]
fn named(_file: &File, _path: &Path) -> bool {
    true
}

const BLOCK: usize = 1 << 20;
/// How many stretches a comparison names.
const STRETCHES: usize = 8;

/// What a block of the first copy held in place of the file's.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Held {
    Zeros,
    /// The file's own block from this offset.
    From(u64),
    /// Nothing: the copy ended before.
    Missing,
    Other,
}

/// A block of the copy as it was read: none of it, zeros, or its content's key.
enum Content {
    None,
    Zeros,
    Key(u64),
}

/// Where `bad`, a copy whose checksum did not match, differs from `good`,
/// the same file verified, in blocks of 1 MiB: the stretches, the bytes that
/// differ in each, and what the copy held there (zeros, the file's own bytes
/// from another place, nothing, or something else).
pub fn differences(bad: &Path, good: &Path) -> std::io::Result<String> {
    let (mut bad, mut good) = (File::open(bad)?, File::open(good)?);
    let (bad_len, good_len) = (bad.metadata()?.len(), good.metadata()?.len());
    let key = |block: &[u8]| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        block.hash(&mut hasher);
        hasher.finish()
    };
    // Every block of the file by its content, and the copy's blocks that
    // differ: where, how many bytes, and what is there.
    let mut places = HashMap::new();
    let mut differing: Vec<(u64, u64, u64, Content)> = Vec::new();
    let (mut ours, mut theirs) = (vec![0u8; BLOCK], vec![0u8; BLOCK]);
    let mut at = 0u64;
    while at < good_len {
        let n = BLOCK.min((good_len - at) as usize);
        good.read_exact(&mut ours[..n])?;
        places.entry(key(&ours[..n])).or_insert(at);
        let have = n.min(bad_len.saturating_sub(at) as usize);
        bad.read_exact(&mut theirs[..have])?;
        let differ = ours[..have].iter().zip(&theirs[..have]).filter(|(a, b)| a != b).count() + (n - have);
        if differ > 0 {
            let content = match have {
                0 => Content::None,
                _ if theirs[..have].iter().all(|&b| b == 0) => Content::Zeros,
                _ => Content::Key(key(&theirs[..have])),
            };
            differing.push((at, n as u64, differ as u64, content));
        }
        at += n as u64;
    }
    if differing.is_empty() {
        return Ok(if bad_len > good_len {
            format!("held the file and {} bytes after it.", bad_len - good_len)
        } else {
            "holds the same bytes now: its checksum was made from other bytes than the ones in it at the end \
             (something wrote to the file while it was downloaded)."
                .into()
        });
    }
    let mut stretches: Vec<(u64, u64, u64, Held)> = Vec::new();
    for (at, len, differ, content) in differing {
        let held = match content {
            Content::None => Held::Missing,
            Content::Zeros => Held::Zeros,
            Content::Key(key) => match places.get(&key) {
                Some(&from) if from != at => Held::From(from),
                _ => Held::Other,
            },
        };
        match stretches.last_mut() {
            Some((start, so_far, bytes, before))
                if *start + *so_far == at
                    && match (*before, held) {
                        (Held::From(a), Held::From(b)) => a + *so_far == b,
                        (a, b) => a == b,
                    } =>
            {
                *so_far += len;
                *bytes += differ;
            }
            _ => stretches.push((at, len, differ, held)),
        }
    }
    let total: u64 = stretches.iter().map(|s| s.2).sum();
    let listed: Vec<String> = stretches
        .iter()
        .take(STRETCHES)
        .map(|&(start, len, differ, held)| {
            let what = match held {
                Held::Zeros => "zeros".to_owned(),
                Held::From(from) => format!("the file's bytes from {from}"),
                Held::Missing => "nothing (the copy ended before)".to_owned(),
                Held::Other => "other content".to_owned(),
            };
            format!("{start}+{len}: {differ} bytes differ, {what}")
        })
        .collect();
    let more = match stretches.len().saturating_sub(STRETCHES) {
        0 => String::new(),
        n => format!("; and {n} more"),
    };
    Ok(format!(
        "differed in {} stretch{} of 1 MiB blocks, {total} bytes of {good_len}: {}{more}.",
        stretches.len(),
        if stretches.len() == 1 { "" } else { "es" },
        listed.join("; ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(len: usize, seed: u64) -> Vec<u8> {
        let mut x = seed | 1;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }

    fn compare(bad: &[u8], good: &[u8]) -> String {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("bad"), dir.path().join("good"));
        std::fs::write(&a, bad).unwrap();
        std::fs::write(&b, good).unwrap();
        differences(&a, &b).unwrap()
    }

    #[test]
    fn a_comparison_says_where_a_copy_differs_and_what_it_holds() {
        let good = bytes(5 * BLOCK + 100, 7);
        // Two blocks of zeros: one stretch.
        let mut zeros = good.clone();
        zeros[BLOCK..3 * BLOCK].fill(0);
        let said = compare(&zeros, &good);
        assert!(said.starts_with("differed in 1 stretch of 1 MiB blocks"), "{said}");
        assert!(said.contains(&format!("{BLOCK}+{}: ", 2 * BLOCK)) && said.contains("zeros"), "{said}");
        // The file's own blocks at the wrong place.
        let mut shifted = good.clone();
        shifted.copy_within(3 * BLOCK..5 * BLOCK, BLOCK);
        let said = compare(&shifted, &good);
        assert!(said.contains(&format!("{BLOCK}+{}: ", 2 * BLOCK)), "{said}");
        assert!(said.contains(&format!("the file's bytes from {}", 3 * BLOCK)), "{said}");
        // A few other bytes, in two places.
        let mut other = good.clone();
        other[10] ^= 1;
        other[4 * BLOCK + 5] ^= 1;
        other[4 * BLOCK + 6] ^= 1;
        let said = compare(&other, &good);
        assert!(said.starts_with("differed in 2 stretches"), "{said}");
        assert!(said.contains(&format!("0+{BLOCK}: 1 bytes differ, other content")), "{said}");
        assert!(said.contains(&format!("{}+{BLOCK}: 2 bytes differ, other content", 4 * BLOCK)), "{said}");
        assert!(said.contains(&format!("3 bytes of {}", good.len())), "{said}");
        // Cut short.
        let said = compare(&good[..4 * BLOCK], &good);
        assert!(said.contains(&format!("{}+{}: {} bytes differ, nothing", 4 * BLOCK, BLOCK + 100, BLOCK + 100)), "{said}");
        // The same bytes: the checksum was made from others.
        assert!(compare(&good, &good).starts_with("holds the same bytes now"));
    }

    #[test]
    fn many_stretches_are_counted_not_all_named() {
        let good = bytes(24 * BLOCK, 9);
        let mut bad = good.clone();
        for block in (0..24).step_by(2) {
            bad[block * BLOCK] ^= 0xff;
        }
        let said = compare(&bad, &good);
        assert!(said.starts_with("differed in 12 stretches") && said.contains("; and 4 more."), "{said}");
    }

    #[test]
    fn what_an_unfinished_download_left_is_kept_while_it_is_shorter() {
        let dir = tempfile::tempdir().unwrap();
        let partial = dir.path().join("file.partial");
        let mut hash = Sha256::new();
        assert_eq!(resume(&partial, 6, &mut hash), 0);
        std::fs::write(&partial, b"abc").unwrap();
        assert_eq!(resume(&partial, 6, &mut hash), 3);
        hash.update(b"def");
        assert_eq!(hex(&hash.finalize()), hex(&Sha256::digest(b"abcdef")));
        // As long as the file: it was cut off with holes, and starts over.
        std::fs::write(&partial, b"abcdef").unwrap();
        assert_eq!(resume(&partial, 6, &mut Sha256::new()), 0);
    }

    #[test]
    fn a_second_holder_waits_and_a_released_lock_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".x.lock");
        let first = Hold::take(&path, &|| true, &|| {}).unwrap().unwrap();
        // Held: whoever is told to stop gets nothing.
        let told = std::cell::Cell::new(0);
        assert!(Hold::take(&path, &|| false, &|| told.set(told.get() + 1)).unwrap().is_none());
        assert_eq!(told.get(), 0);
        // A waiter gets it once the holder lets go.
        let waiter = {
            let path = path.clone();
            std::thread::spawn(move || Hold::take(&path, &|| true, &|| {}).unwrap().is_some())
        };
        std::thread::sleep(WAIT);
        drop(first);
        assert!(waiter.join().unwrap());
        if cfg!(unix) {
            assert!(!path.exists());
        }
    }
}
