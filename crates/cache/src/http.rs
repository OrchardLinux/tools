//! Reading byte ranges of a remote file over HTTPS. A large read asks for
//! several ranges at once, each over its own connection.
use crate::source::Source;
use crate::{Code, Error, Result};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::Duration;
use ureq::ResponseExt;

/// Tries per range that bring nothing. Only connection failures, 429 and
/// 5xx are retried; a try that delivered bytes goes on from there and
/// doesn't count.
const ATTEMPTS: u32 = 3;
/// The slowest body rate a range may have, in bytes per second. A slow link
/// that keeps delivering succeeds; a stalled one fails.
const MIN_RATE: u64 = 64 * 1024;
/// Connections one large read uses at once. GitHub's release CDN (the
/// signed address a release asset redirects to) limits each connection, not
/// the client: when it is busy one connection gets a few hundred KB/s to a
/// couple of MB/s however fast the link is, and N ranges at once get about N
/// times that. Eight fills a typical home link on such a day and stays a
/// polite number of connections to one host (what download accelerators
/// settle on too).
pub const CONNECTIONS: usize = 8;
/// Reads shorter than this go in one request, as before: more connections
/// would cost more round trips than they save.
pub const PARALLEL_FROM: u64 = 4 << 20;
/// The size a large read's ranges aim at; they are cut evenly. Small enough
/// that the connections share the end of a file and a retried range repeats
/// little, large enough that a request's round trip is small next to its
/// body.
const PART: u64 = 4 << 20;
/// How often the thread that waits for the ranges reports progress and asks
/// whether to go on.
const TICK: Duration = Duration::from_millis(100);
/// The longest wait a server's Retry-After may ask for.
const RETRY_AFTER_MAX: Duration = Duration::from_secs(30);

/// Ranges asked for in one request: the header stays far below what servers
/// accept.
const MAX_RANGES: usize = 128;
/// What a part's headers and separators may add to its bytes.
const PART_OVERHEAD: usize = 1024;

/// Body bytes received by every remote file of this process.
static DOWNLOADED: AtomicU64 = AtomicU64::new(0);

/// How many bytes remote files have downloaded so far in this process.
pub fn downloaded() -> u64 {
    DOWNLOADED.load(Ordering::Relaxed)
}

/// Adds bytes another client of this process downloaded to [`downloaded`].
pub fn count(bytes: usize) {
    DOWNLOADED.fetch_add(bytes as u64, Ordering::Relaxed);
}

/// Whether what is read is still needed: asked about every [`TICK`] while a
/// read is under way, on whichever thread reads.
pub type Go = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// What a read says that ended because nobody needs it any more.
pub const STOPPED: &str = "stopped: no longer needed";

thread_local! {
    /// The predicate the remote files this thread opens take ([`while_needed`]).
    static NEEDED: std::cell::RefCell<Option<Go>> = const { std::cell::RefCell::new(None) };
}

/// Runs `work` with every remote file this thread opens in it stoppable:
/// its reads end within a moment of `go` saying no (also the reads of its
/// forks on other threads), with an error [`stopped`] knows. What a caller
/// stored of earlier reads stays. Downloads into a file have their own
/// predicate (`download`, `orchard_cache::pinned`); this one is for the
/// reads that had none: members of a remote archive, ranges of a firmware.
pub fn while_needed<T>(go: Go, work: impl FnOnce() -> T) -> T {
    struct Back(Option<Go>);
    impl Drop for Back {
        fn drop(&mut self) {
            NEEDED.with(|needed| *needed.borrow_mut() = self.0.take());
        }
    }
    let _back = Back(NEEDED.with(|needed| needed.borrow_mut().replace(go)));
    work()
}

/// Whether `error` is a read that ended because nobody needed it any more.
pub fn stopped(error: &Error) -> bool {
    error.code == Code::Io && error.to_string().contains(STOPPED)
}

fn no_longer_needed() -> Error {
    Error::new(Code::Io, STOPPED)
}

/// This thread's predicate, for a file it opens now.
fn needed_here() -> Option<Go> {
    NEEDED.with(|needed| needed.borrow().clone())
}

/// A remote file. The caller knows its size from the catalog, so the
/// server's idea of the size is checked, not trusted.
pub struct Http {
    /// Whether its reads are still needed ([`while_needed`]); None: always.
    go: Option<Go>,
    agent: ureq::Agent,
    /// The address as given.
    url: String,
    /// Where ranges are asked for: `url`, or the address its redirect led to
    /// once it is resolved. GitHub's is signed and expires; it is resolved
    /// again from `url` when it is refused.
    target: Mutex<String>,
    size: u64,
    timeout: Duration,
    /// ETag or Last-Modified of the first response. A different one later
    /// means the file changed, and members would mix two versions.
    version: Mutex<Option<String>>,
    /// Whether the server answers several ranges in one response: unknown
    /// until the first such request.
    multipart: Option<bool>,
    /// What went wrong on the way and was tried again, for the run log.
    notes: Mutex<Notes>,
}

/// The ranges of a download that were asked for again, and why: the first
/// few in words, the rest counted.
#[derive(Default)]
struct Notes {
    said: Vec<String>,
    more: usize,
}

/// How a download asks for its file.
enum Asked<'a> {
    /// In ranges, several at once. It hears how far the file is complete in
    /// order each time that grows, and the hash of those bytes.
    Ranges(&'a mut dyn FnMut(u64, &Sha256)),
    /// Whole, in one request.
    One,
}

/// How many of a download's retried ranges the run log names.
const NOTES: usize = 8;

impl Http {
    /// `timeout` bounds connecting, the response headers and each body read.
    #[track_caller]
    pub fn new(url: &str, size: u64, timeout: Duration) -> Result<Http> {
        crate::guard::refuse(&format!("reading {url}"))?;
        Ok(Http {
            go: needed_here(),
            agent: agent(url, timeout)?,
            url: url.into(),
            target: Mutex::new(url.into()),
            size,
            timeout,
            version: Mutex::new(None),
            multipart: None,
            notes: Mutex::default(),
        })
    }

    /// Opens a remote file whose size is not known in advance, asking the
    /// server for it. Its redirect is resolved on the way.
    #[track_caller]
    pub fn probe(url: &str, timeout: Duration) -> Result<Http> {
        crate::guard::refuse(&format!("reading {url}"))?;
        // Nothing is asked of a server for a file nobody needs.
        let go = needed_here();
        if go.as_ref().is_some_and(|go| !go()) {
            return Err(no_longer_needed());
        }
        let agent = agent(url, timeout)?;
        let (target, size) = first_byte(&agent, url)?;
        Ok(Http {
            go,
            agent,
            url: url.into(),
            target: Mutex::new(target),
            size,
            timeout,
            version: Mutex::new(None),
            multipart: None,
            notes: Mutex::default(),
        })
    }

    /// Downloads the whole file into `file`, which must be open for reading
    /// and writing, from `from` on: the first `from` bytes are in the file
    /// and in `hash` already. The file is sized first and every range is
    /// written at its place; what is complete from the start is hashed in
    /// order. `progress` hears the bytes in so far, `from` included and
    /// counted across all ranges; `go` returning false stops it. `Ok(false)`
    /// when it was stopped. On a stop or an error the file is cut back to
    /// what is hashed, so a later call goes on from there.
    pub fn download(
        &self,
        file: &File,
        from: u64,
        hash: &mut Sha256,
        progress: &mut dyn FnMut(u64),
        go: &dyn Fn() -> bool,
    ) -> Result<bool> {
        self.fill(file, from, hash, progress, go, Asked::Ranges(&mut |_, _| {}))
    }

    /// [`Http::download`], telling `mark` how far the file is complete in
    /// order each time that grows, with the hash of exactly those bytes as
    /// they were read back from the file. The cut at the end only happens
    /// when this returns: a caller that notes what `mark` hears can go on
    /// from there after a process that was killed.
    pub fn download_marking(
        &self,
        file: &File,
        from: u64,
        hash: &mut Sha256,
        progress: &mut dyn FnMut(u64),
        go: &dyn Fn() -> bool,
        mark: &mut dyn FnMut(u64, &Sha256),
    ) -> Result<bool> {
        self.fill(file, from, hash, progress, go, Asked::Ranges(mark))
    }

    /// The same from the start of the file, as one request over one
    /// connection: what a download that did not match its checksum is
    /// fetched with the second time. Nothing of the file is kept when it
    /// stops or fails.
    pub fn download_in_one(
        &self,
        file: &File,
        hash: &mut Sha256,
        progress: &mut dyn FnMut(u64),
        go: &dyn Fn() -> bool,
    ) -> Result<bool> {
        self.fill(file, 0, hash, progress, go, Asked::One)
    }

    /// The ranges that were asked for again since this was last read, for
    /// the run log: where each was, and why.
    pub fn notes(&self) -> Vec<String> {
        let mut notes = self.notes.lock().expect("notes lock");
        let mut said = std::mem::take(&mut notes.said);
        if notes.more > 0 {
            said.push(format!("and {} more", notes.more));
        }
        notes.more = 0;
        said
    }

    fn note(&self, start: u64, end: u64, at: u64, what: &str) {
        let mut notes = self.notes.lock().expect("notes lock");
        if notes.said.len() < NOTES {
            notes.said.push(format!("range {start}+{} asked again from {at}: {what}", end - start));
        } else {
            notes.more += 1;
        }
    }

    fn fill(
        &self,
        file: &File,
        from: u64,
        hash: &mut Sha256,
        progress: &mut dyn FnMut(u64),
        go: &dyn Fn() -> bool,
        mut asked: Asked,
    ) -> Result<bool> {
        let one = matches!(asked, Asked::One);
        file.set_len(self.size)?;
        let mut buffer = vec![0u8; 1 << 20];
        let mut hashed = from;
        let result = self.ranges(
            from,
            self.size,
            one,
            file,
            &mut |start, end| {
                let mut at = start;
                while at < end {
                    let n = (end - at).min(buffer.len() as u64) as usize;
                    read_at(file, &mut buffer[..n], at)?;
                    hash.update(&buffer[..n]);
                    at += n as u64;
                }
                hashed = end;
                if let Asked::Ranges(mark) = &mut asked {
                    mark(end, hash);
                }
                Ok(())
            },
            &mut |received| progress(from + received),
            go,
        );
        if !matches!(result, Ok(true)) {
            let _ = file.set_len(hashed);
        }
        result
    }

    /// Reads `[start, end)` into `sink`: one request for a short stretch,
    /// else `CONNECTIONS` threads taking evenly cut ranges in turn. `ready`
    /// hears each range once it and all before it are in, in order. `one`
    /// asks for the whole stretch in one request whatever its length.
    fn ranges(
        &self,
        start: u64,
        end: u64,
        one: bool,
        sink: &dyn Sink,
        ready: &mut dyn FnMut(u64, u64) -> Result<()>,
        progress: &mut dyn FnMut(u64),
        go: &dyn Fn() -> bool,
    ) -> Result<bool> {
        let len = end - start;
        if len == 0 {
            return Ok(true);
        }
        let (step, parts) = if one { (len, 1) } else { cut(len) };
        let part = |i: u64| (start + i * step, (start + (i + 1) * step).min(end));
        if parts > 1 {
            // Resolved once here, so the ranges don't each follow the redirect.
            let url = self.target.lock().expect("target lock").clone();
            if url == self.url {
                self.renew(&url)?;
            }
        }
        let next = AtomicU64::new(0);
        let received = AtomicU64::new(0);
        let stop = AtomicBool::new(false);
        let (next, received, stop) = (&next, &received, &stop);
        let (tx, rx) = mpsc::channel::<Result<u64>>();
        std::thread::scope(|scope| {
            for _ in 0..parts.min(CONNECTIONS as u64) {
                let tx = tx.clone();
                scope.spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= parts {
                            break;
                        }
                        let (a, b) = part(i);
                        match self.range(a, b, sink, received, stop) {
                            Ok(true) => {
                                let _ = tx.send(Ok(i));
                            }
                            Ok(false) => break,
                            Err(e) => {
                                stop.store(true, Ordering::Relaxed);
                                let _ = tx.send(Err(e));
                                break;
                            }
                        }
                    }
                });
            }
            drop(tx);
            let mut done = BTreeSet::new();
            let mut in_order = 0;
            let mut failure = None;
            let mut stopped = false;
            loop {
                match rx.recv_timeout(TICK) {
                    Ok(Ok(i)) => {
                        done.insert(i);
                        while failure.is_none() && done.remove(&in_order) {
                            let (a, b) = part(in_order);
                            match ready(a, b) {
                                Ok(()) => in_order += 1,
                                Err(e) => {
                                    stop.store(true, Ordering::Relaxed);
                                    failure = Some(e);
                                }
                            }
                        }
                    }
                    Ok(Err(e)) => {
                        failure.get_or_insert(e);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                progress(received.load(Ordering::Relaxed));
                if !stopped && failure.is_none() && !go() {
                    stopped = true;
                    stop.store(true, Ordering::Relaxed);
                }
            }
            match failure {
                Some(e) => Err(e),
                None if stopped => Ok(false),
                None if in_order == parts => Ok(true),
                None => Err(Error::new(Code::Network, "a byte range went missing")),
            }
        })
    }

    /// One range, tried again where it broke off. `Ok(false)` when stopped.
    fn range(
        &self,
        start: u64,
        end: u64,
        sink: &dyn Sink,
        received: &AtomicU64,
        stop: &AtomicBool,
    ) -> Result<bool> {
        let mut at = start;
        let mut failures = 0;
        let mut renewals = 0;
        loop {
            let url = self.target.lock().expect("target lock").clone();
            let before = at;
            match self.stream(&url, &mut at, end, sink, received, stop) {
                Ok(()) => return Ok(true),
                Err(Failure::Stopped) => return Ok(false),
                Err(Failure::Expired(message)) if renewals < ATTEMPTS => {
                    renewals += 1;
                    self.note(start, end, at, &message);
                    self.renew(&url)?;
                }
                Err(Failure::Expired(message)) => return Err(Error::new(Code::Network, message)),
                Err(Failure::Retry(message, after)) => {
                    if at == before {
                        failures += 1;
                    }
                    if failures >= ATTEMPTS {
                        return Err(Error::new(Code::Network, message));
                    }
                    // The address may be a signed one: only what follows it.
                    self.note(start, end, at, message.strip_prefix(&format!("{url}: ")).unwrap_or(&message));
                    let backoff = Duration::from_millis(500 << failures.saturating_sub(1).min(4));
                    std::thread::sleep(after.unwrap_or(backoff).min(RETRY_AFTER_MAX));
                }
                Err(Failure::Final(e)) => return Err(e),
            }
        }
    }

    /// Resolves the redirect again after `refused` was refused, unless
    /// another range has done so already.
    fn renew(&self, refused: &str) -> Result<()> {
        let mut target = self.target.lock().expect("target lock");
        if *target == refused {
            *target = first_byte(&self.agent, &self.url)?.0;
        }
        Ok(())
    }

    /// Asks `url` for `[at, end)` and writes what comes at its place,
    /// moving `at` along.
    fn stream(
        &self,
        url: &str,
        at: &mut u64,
        end: u64,
        sink: &dyn Sink,
        received: &AtomicU64,
        stop: &AtomicBool,
    ) -> std::result::Result<(), Failure> {
        let (offset, last) = (*at, end - 1);
        let len = end - offset;
        let deadline = self.timeout + Duration::from_secs(len.div_ceil(MIN_RATE));
        let mut response = self
            .agent
            .get(url)
            .header("Range", format!("bytes={offset}-{last}"))
            .header("Accept-Encoding", "identity")
            .config()
            .timeout_per_call(Some(deadline))
            .http_status_as_error(false)
            .build()
            .call()
            .map_err(Failure::from)?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let status = response.status().as_u16();
        if status == 429 || status >= 500 {
            let after = header("Retry-After")
                .and_then(|v| v.trim().parse().ok())
                .map(Duration::from_secs);
            return Err(Failure::Retry(format!("{url}: HTTP {status}"), after));
        }
        if matches!(status, 401 | 403 | 410) && url != self.url {
            return Err(Failure::Expired(format!("the download address was refused (HTTP {status})")));
        }
        if status == 404 {
            return Err(Failure::Final(Error::new(Code::NotFound, format!("{} is not there (HTTP 404)", self.url))));
        }
        let reply = Reply {
            status,
            content_range: header("Content-Range"),
            content_encoding: header("Content-Encoding"),
            version: header("ETag").or_else(|| header("Last-Modified")),
        };
        reply
            .check(offset, last, self.size, &mut self.version.lock().expect("version lock"))
            .map_err(Failure::Final)?;
        let mut body = response.body_mut().as_reader().take(len);
        let mut buffer = vec![0u8; 256 << 10];
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(Failure::Stopped);
            }
            let n = match body.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(Failure::Retry(e.to_string(), None)),
            };
            sink.put(*at, &buffer[..n]).map_err(|e| Failure::Final(e.into()))?;
            *at += n as u64;
            received.fetch_add(n as u64, Ordering::Relaxed);
            DOWNLOADED.fetch_add(n as u64, Ordering::Relaxed);
        }
        if *at < end {
            return Err(Failure::Retry("the connection closed before the range was complete".into(), None));
        }
        Ok(())
    }
}

/// How many ranges a download of `len` bytes is cut into.
pub fn ranges_of(len: u64) -> u64 {
    cut(len).1
}

/// How a stretch of `len` bytes is cut: the range size and the number of
/// ranges, about `PART` bytes each (from glu's segmenting).
fn cut(len: u64) -> (u64, u64) {
    if len < PARALLEL_FROM {
        return (len, 1);
    }
    let parts = ((len + PART / 2) / PART).max(1);
    let step = len.div_ceil(parts);
    (step, len.div_ceil(step))
}

/// Asks for the first byte of `url`, following its redirects: where they
/// led, and the file's size.
fn first_byte(agent: &ureq::Agent, url: &str) -> Result<(String, u64)> {
    let response = agent
        .get(url)
        .header("Range", "bytes=0-0")
        .header("Accept-Encoding", "identity")
        .call()
        .map_err(|e| match e {
            ureq::Error::StatusCode(404) => Error::new(Code::NotFound, format!("{url} is not there (HTTP 404)")),
            e => Error::new(Code::Network, e.to_string()),
        })?;
    let size = response
        .headers()
        .get("Content-Range")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes 0-0/"))
        .and_then(|n| n.parse().ok())
        .filter(|_| response.status().as_u16() == 206)
        .ok_or_else(|| Error::new(Code::Network, "server does not support byte ranges"))?;
    Ok((response.get_uri().to_string(), size))
}

/// Where the ranges of a read go.
trait Sink: Sync {
    fn put(&self, offset: u64, data: &[u8]) -> std::io::Result<()>;
}

impl Sink for File {
    fn put(&self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        write_at(self, data, offset)
    }
}

/// A read into memory, starting at `base` of the file.
struct Memory {
    base: u64,
    bytes: Mutex<Vec<u8>>,
}

impl Sink for Memory {
    fn put(&self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        let at = (offset - self.base) as usize;
        self.bytes.lock().expect("memory lock")[at..at + data.len()].copy_from_slice(data);
        Ok(())
    }
}

#[cfg(unix)]
fn write_at(file: &File, data: &[u8], offset: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, data, offset)
}

#[cfg(unix)]
fn read_at(file: &File, data: &mut [u8], offset: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, data, offset)
}

#[cfg(windows)]
fn write_at(file: &File, mut data: &[u8], mut offset: u64) -> std::io::Result<()> {
    while !data.is_empty() {
        let n = std::os::windows::fs::FileExt::seek_write(file, data, offset)?;
        data = &data[n..];
        offset += n as u64;
    }
    Ok(())
}

#[cfg(windows)]
fn read_at(file: &File, mut data: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    while !data.is_empty() {
        let n = std::os::windows::fs::FileExt::seek_read(file, data, offset)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        data = &mut data[n..];
        offset += n as u64;
    }
    Ok(())
}

impl Http {
    /// One request for several ranges. `None` when the server answers with
    /// anything but a multipart response: its body is not read.
    fn request_ranges(
        &mut self,
        ranges: &[(u64, usize)],
    ) -> std::result::Result<Option<Vec<Vec<u8>>>, Failure> {
        let wanted: Vec<String> = ranges
            .iter()
            .map(|&(offset, len)| format!("{offset}-{}", offset + len as u64 - 1))
            .collect();
        let bytes: usize = ranges.iter().map(|r| r.1).sum();
        let limit = bytes + PART_OVERHEAD * (ranges.len() + 1);
        let deadline = self.timeout + Duration::from_secs((limit as u64).div_ceil(MIN_RATE));
        let mut response = self
            .agent
            .get(&self.url)
            .header("Range", format!("bytes={}", wanted.join(",")))
            .header("Accept-Encoding", "identity")
            .config()
            .timeout_per_call(Some(deadline))
            .build()
            .call()
            .map_err(Failure::from)?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let boundary = header("Content-Type").and_then(|t| boundary(&t));
        let (Some(boundary), 206, None | Some("identity")) = (
            boundary,
            response.status().as_u16(),
            header("Content-Encoding").as_deref(),
        ) else {
            return Ok(None);
        };
        let version = header("ETag").or_else(|| header("Last-Modified"));
        {
            let mut seen = self.version.lock().expect("version lock");
            match (&*seen, version) {
                (Some(first), Some(now)) if *first != now => {
                    return Err(Failure::Final(Error::new(
                        Code::Network,
                        "remote file changed while reading it",
                    )))
                }
                (None, Some(now)) => *seen = Some(now),
                _ => {}
            }
        }
        let mut body = Vec::with_capacity(limit);
        response
            .body_mut()
            .as_reader()
            .take(limit as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|e| Failure::Retry(e.to_string(), None))?;
        DOWNLOADED.fetch_add(body.len() as u64, Ordering::Relaxed);
        if body.len() > limit {
            return Err(Failure::Final(Error::new(
                Code::Network,
                "multipart range response is too large",
            )));
        }
        parts(&body, &boundary, ranges, self.size)
            .map(Some)
            .map_err(Failure::Final)
    }
}

/// The boundary of a `multipart/byteranges` content type.
fn boundary(content_type: &str) -> Option<String> {
    let mut fields = content_type.split(';').map(str::trim);
    if !fields.next()?.eq_ignore_ascii_case("multipart/byteranges") {
        return None;
    }
    let value = fields.find_map(|f| {
        let (name, value) = f.split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("boundary")
            .then_some(value)
    })?;
    let value = value.trim().trim_matches('"');
    let allowed = |c: char| c.is_ascii_alphanumeric() || "'()+_,./:=? -".contains(c);
    ((1..=70).contains(&value.len()) && value.chars().all(allowed)).then(|| value.to_owned())
}

/// The bytes of each asked range from a multipart body, in the order asked.
/// Every part must be one of the ranges, whole and once; nothing else is
/// taken from the server's word.
fn parts(body: &[u8], boundary: &str, ranges: &[(u64, usize)], size: u64) -> Result<Vec<Vec<u8>>> {
    let bad = |what: &'static str| Error::new(Code::Network, what);
    let marker = format!("--{boundary}").into_bytes();
    let mut found: Vec<Option<Vec<u8>>> = vec![None; ranges.len()];
    let mut at = if body.starts_with(b"\r\n") { 2 } else { 0 };
    loop {
        if !body[at..].starts_with(&marker) {
            return Err(bad("multipart range response has no closing boundary"));
        }
        at += marker.len();
        if body[at..].starts_with(b"--") {
            break;
        }
        if !body[at..].starts_with(b"\r\n") {
            return Err(bad("invalid multipart separator"));
        }
        at += 2;
        let window = &body[at..body.len().min(at + PART_OVERHEAD)];
        let end = window
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| bad("invalid multipart headers"))?;
        let headers =
            std::str::from_utf8(&window[..end]).map_err(|_| bad("invalid multipart headers"))?;
        let mut content_range = headers.lines().filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("Content-Range")
                .then(|| value.trim())
        });
        let (Some(value), None) = (content_range.next(), content_range.next()) else {
            return Err(bad("multipart part without one Content-Range"));
        };
        let parsed = value.strip_prefix("bytes ").and_then(|v| {
            let (span, total) = v.split_once('/')?;
            let (first, last) = span.split_once('-')?;
            Some((
                first.parse::<u64>().ok()?,
                last.parse::<u64>().ok()?,
                total.parse::<u64>().ok()?,
            ))
        });
        let Some((first, last, total)) = parsed else {
            return Err(bad("invalid multipart Content-Range"));
        };
        let index = ranges
            .iter()
            .position(|&(offset, len)| offset == first && offset + len as u64 - 1 == last)
            .filter(|&i| total == size && found[i].is_none())
            .ok_or_else(|| bad("server returned a byte range that was not asked for"))?;
        at += end + 4;
        let len = ranges[index].1;
        let data = body
            .get(at..at + len)
            .ok_or_else(|| bad("truncated multipart part"))?;
        found[index] = Some(data.to_vec());
        at += len;
        if !body[at..].starts_with(b"\r\n") {
            return Err(bad("truncated multipart part"));
        }
        at += 2;
    }
    found
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| bad("multipart range response misses a range"))
}

#[track_caller]
pub fn agent(url: &str, timeout: Duration) -> Result<ureq::Agent> {
    crate::guard::refuse(&format!("reading {url}"))?;
    // The tests serve files over plain HTTP from this machine.
    let local_test = cfg!(test) && url.starts_with("http://127.0.0.1:");
    if !url.starts_with("https://") && !local_test {
        return Err(Error::new(
            Code::InvalidInput,
            "firmware URLs must use HTTPS",
        ));
    }
    let config = ureq::Agent::config_builder()
        .https_only(!local_test)
        .timeout_resolve(Some(timeout))
        .timeout_connect(Some(timeout))
        .timeout_send_request(Some(timeout))
        .timeout_recv_response(Some(timeout))
        .timeout_per_read(Some(timeout))
        .build();
    Ok(config.into())
}

impl Source for Http {
    fn size(&self) -> u64 {
        self.size
    }

    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let memory = Memory {
            base: offset,
            bytes: Mutex::new(vec![0; len]),
        };
        let go = || self.go.as_ref().is_none_or(|go| go());
        if !go() || !self.ranges(offset, offset + len as u64, false, &memory, &mut |_, _| Ok(()), &mut |_| {}, &go)? {
            return Err(no_longer_needed());
        }
        Ok(memory.bytes.into_inner().expect("memory lock"))
    }

    /// The same file over the same pool of connections.
    fn fork(&self) -> Option<Box<dyn Source + Send>> {
        Some(Box::new(Http {
            go: self.go.clone(),
            agent: self.agent.clone(),
            url: self.url.clone(),
            target: Mutex::new(self.target.lock().expect("target lock").clone()),
            size: self.size,
            timeout: self.timeout,
            version: Mutex::new(self.version.lock().expect("version lock").clone()),
            multipart: self.multipart,
            notes: Mutex::default(),
        }))
    }

    /// Several ranges per request where the server answers them in one
    /// response; one by one where it doesn't. Ranges must not overlap.
    fn read_ranges(&mut self, ranges: &[(u64, usize)]) -> Result<Vec<Vec<u8>>> {
        let inside = |&(offset, len): &(u64, usize)| {
            len > 0
                && offset
                    .checked_add(len as u64)
                    .is_some_and(|end| end <= self.size)
        };
        if !ranges.iter().all(inside) {
            return Err(Error::new(Code::Format, "read past the end of the source"));
        }
        let mut out = Vec::with_capacity(ranges.len());
        for batch in ranges.chunks(MAX_RANGES) {
            if self.go.as_ref().is_some_and(|go| !go()) {
                return Err(no_longer_needed());
            }
            if batch.len() == 1 || self.multipart == Some(false) {
                for &(offset, len) in batch {
                    out.push(self.fetch(offset, len)?);
                }
                continue;
            }
            let mut attempt = 1;
            let answer = loop {
                match self.request_ranges(batch) {
                    Ok(answer) => break answer,
                    Err(Failure::Retry(_, after)) if attempt < ATTEMPTS => {
                        let backoff = Duration::from_millis(500 << (attempt - 1));
                        std::thread::sleep(after.unwrap_or(backoff).min(RETRY_AFTER_MAX));
                        attempt += 1;
                    }
                    Err(Failure::Retry(message, _) | Failure::Expired(message)) => {
                        return Err(Error::new(Code::Network, message))
                    }
                    Err(Failure::Stopped) => return Err(Error::new(Code::Network, "stopped")),
                    Err(Failure::Final(e)) => return Err(e),
                }
            };
            self.multipart = Some(answer.is_some());
            match answer {
                Some(parts) => out.extend(parts),
                None => {
                    for &(offset, len) in batch {
                        out.push(self.fetch(offset, len)?);
                    }
                }
            }
        }
        Ok(out)
    }
}

enum Failure {
    /// Worth another try, after the wait the server asked for if it did.
    Retry(String, Option<Duration>),
    /// The resolved address was refused: its signature expired.
    Expired(String),
    Stopped,
    Final(Error),
}

impl From<ureq::Error> for Failure {
    fn from(e: ureq::Error) -> Failure {
        use ureq::Error::*;
        match e {
            StatusCode(code) if code == 429 || code >= 500 => Failure::Retry(e.to_string(), None),
            Io(_) | Timeout(_) | ConnectionFailed | HostNotFound | BodyStalled => {
                Failure::Retry(e.to_string(), None)
            }
            _ => Failure::Final(Error::new(Code::Network, e.to_string())),
        }
    }
}

/// The parts of a range response that decide whether its body can be used.
struct Reply {
    status: u16,
    content_range: Option<String>,
    content_encoding: Option<String>,
    version: Option<String>,
}

impl Reply {
    fn check(&self, offset: u64, last: u64, size: u64, seen: &mut Option<String>) -> Result<()> {
        let expected = format!("bytes {offset}-{last}/{size}");
        if self.status != 206 || self.content_range.as_deref() != Some(&expected) {
            return Err(Error::new(
                Code::Network,
                "server did not return the requested byte range",
            ));
        }
        if self
            .content_encoding
            .as_deref()
            .is_some_and(|e| e != "identity")
        {
            return Err(Error::new(
                Code::Network,
                "server compressed the byte range",
            ));
        }
        match (&*seen, &self.version) {
            (Some(first), Some(now)) if first != now => Err(Error::new(
                Code::Network,
                "remote file changed while reading it",
            )),
            (None, Some(now)) => {
                *seen = Some(now.clone());
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(status: u16, range: &str, version: &str) -> Reply {
        Reply {
            status,
            content_range: Some(range.into()),
            content_encoding: None,
            version: Some(version.into()),
        }
    }

    #[test]
    fn accepts_the_exact_range() {
        let mut seen = None;
        reply(206, "bytes 10-19/100", "\"a\"")
            .check(10, 19, 100, &mut seen)
            .unwrap();
        assert_eq!(seen.as_deref(), Some("\"a\""));
    }

    #[test]
    fn rejects_whole_file_other_range_or_size() {
        let mut seen = None;
        assert!(reply(200, "bytes 10-19/100", "a")
            .check(10, 19, 100, &mut seen)
            .is_err());
        assert!(reply(206, "bytes 10-20/100", "a")
            .check(10, 19, 100, &mut seen)
            .is_err());
        assert!(reply(206, "bytes 10-19/101", "a")
            .check(10, 19, 100, &mut seen)
            .is_err());
    }

    #[test]
    fn rejects_compression_and_a_changed_file() {
        let mut seen = Some("a".to_owned());
        let mut compressed = reply(206, "bytes 0-9/100", "a");
        compressed.content_encoding = Some("gzip".into());
        assert!(compressed.check(0, 9, 100, &mut seen).is_err());
        assert!(reply(206, "bytes 0-9/100", "b")
            .check(0, 9, 100, &mut seen)
            .is_err());
    }

    fn multipart(pieces: &[(&str, &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        for (range, data) in pieces {
            body.extend(format!("\r\n--XyZ\r\nContent-Type: application/x-zip\r\nContent-Range: bytes {range}\r\n\r\n").bytes());
            body.extend(*data);
        }
        body.extend(b"\r\n--XyZ--\r\n");
        body
    }

    #[test]
    fn reads_a_boundary() {
        assert_eq!(
            boundary("multipart/byteranges; boundary=XyZ").as_deref(),
            Some("XyZ")
        );
        assert_eq!(
            boundary("Multipart/ByteRanges;boundary=\"a b\"").as_deref(),
            Some("a b")
        );
        assert_eq!(boundary("application/zip"), None);
        assert_eq!(boundary("multipart/byteranges; boundary=a\rb"), None);
    }

    #[test]
    fn takes_multipart_parts_in_the_order_asked() {
        // Servers may send the parts in another order.
        let body = multipart(&[("20-22/100", b"cde"), ("5-6/100", b"ab")]);
        assert_eq!(
            parts(&body, "XyZ", &[(5, 2), (20, 3)], 100).unwrap(),
            [b"ab".to_vec(), b"cde".to_vec()]
        );
    }

    #[test]
    fn rejects_wrong_missing_and_repeated_parts() {
        let asked = [(5, 2), (20, 3)];
        let other = multipart(&[("5-6/100", b"ab"), ("21-23/100", b"cde")]);
        assert!(parts(&other, "XyZ", &asked, 100).is_err());
        let missing = multipart(&[("5-6/100", b"ab")]);
        assert!(parts(&missing, "XyZ", &asked, 100).is_err());
        let twice = multipart(&[
            ("5-6/100", b"ab"),
            ("5-6/100", b"ab"),
            ("20-22/100", b"cde"),
        ]);
        assert!(parts(&twice, "XyZ", &asked, 100).is_err());
        let size = multipart(&[("5-6/101", b"ab"), ("20-22/101", b"cde")]);
        assert!(parts(&size, "XyZ", &asked, 100).is_err());
        let mut cut = multipart(&[("5-6/100", b"ab"), ("20-22/100", b"cde")]);
        cut.truncate(cut.len() - 9);
        assert!(parts(&cut, "XyZ", &asked, 100).is_err());
    }

    #[test]
    fn plain_http_is_refused() {
        assert!(Http::new("http://example.com/x.ipsw", 10, Duration::from_secs(1)).is_err());
    }

    #[test]
    fn large_reads_are_cut_evenly_and_small_ones_are_not() {
        assert_eq!(cut(1), (1, 1));
        assert_eq!(cut(PARALLEL_FROM - 1), (PARALLEL_FROM - 1, 1));
        let (step, parts) = cut(765_097_446);
        assert_eq!(parts, 182);
        assert!(step * parts >= 765_097_446 && step * (parts - 1) < 765_097_446);
        // The last range is never empty.
        for len in [PARALLEL_FROM, 9 << 20, (21 << 20) + 7, 1 << 30] {
            let (step, parts) = cut(len);
            assert!(step * (parts - 1) < len && step * parts >= len, "{len}");
        }
    }

    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    /// What the test server sends back.
    struct Answer {
        status: u16,
        headers: Vec<(&'static str, String)>,
        body: Vec<u8>,
        /// Closes the connection after this much of the body.
        cut: Option<usize>,
        delay: Duration,
        /// A slow line: the body in pieces of 64 KiB, this long apart.
        trickle: Duration,
    }

    impl Answer {
        fn status(status: u16) -> Answer {
            Answer { status, headers: vec![], body: vec![], cut: None, delay: Duration::ZERO, trickle: Duration::ZERO }
        }

        /// A range of `data`, as a server that supports ranges sends it.
        fn range(data: &[u8], (first, last): (u64, u64)) -> Answer {
            Answer {
                status: 206,
                headers: vec![
                    ("Content-Range", format!("bytes {first}-{last}/{}", data.len())),
                    ("ETag", "\"v1\"".into()),
                ],
                body: data[first as usize..=last as usize].to_vec(),
                cut: None,
                delay: Duration::ZERO,
                trickle: Duration::ZERO,
            }
        }
    }

    /// A plain HTTP server on this machine, in this process; `answer`
    /// decides each reply from the path and the range asked for. Its address.
    fn serve(answer: impl Fn(&str, (u64, u64)) -> Answer + Send + Sync + 'static) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let answer = Arc::new(answer);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let answer = answer.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
                    let mut range = (0, 0);
                    loop {
                        let mut header = String::new();
                        if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
                            break;
                        }
                        let (name, value) = header.split_once(':').unwrap();
                        if name.eq_ignore_ascii_case("range") {
                            let (a, b) = value.trim().strip_prefix("bytes=").unwrap().split_once('-').unwrap();
                            range = (a.parse().unwrap(), b.parse().unwrap());
                        }
                    }
                    let a = answer(&path, range);
                    std::thread::sleep(a.delay);
                    let mut head = format!("HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n", a.status, a.body.len());
                    for (name, value) in &a.headers {
                        head += &format!("{name}: {value}\r\n");
                    }
                    head += "\r\n";
                    let body = &a.body[..a.cut.unwrap_or(a.body.len())];
                    if a.trickle.is_zero() {
                        let _ = stream.write_all(head.as_bytes()).and_then(|_| stream.write_all(body));
                        return;
                    }
                    let _ = stream.write_all(head.as_bytes());
                    for piece in body.chunks(64 << 10) {
                        if stream.write_all(piece).is_err() {
                            return;
                        }
                        std::thread::sleep(a.trickle);
                    }
                });
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    fn data(len: usize) -> Vec<u8> {
        let mut x = 0x2545_f491_4f6c_dd1du64;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as u8
            })
            .collect()
    }

    fn sha(bytes: &[u8]) -> String {
        crate::store::sha256(bytes)
    }

    const QUICK: Duration = Duration::from_secs(5);

    #[test]
    fn ranges_arriving_out_of_order_make_the_file() {
        let file = Arc::new(data((21 << 20) + 7));
        let served = file.clone();
        let base = serve(move |_, range| {
            let mut a = Answer::range(&served, range);
            // The later a range, the sooner it is answered.
            a.delay = Duration::from_millis(300 * (served.len() as u64 - range.0) / served.len() as u64);
            a
        });
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(Some(dir.path())).unwrap();
        let path = store.fetch(&format!("{base}/root"), &sha(&file), 1 << 30).unwrap();
        assert_eq!(fs_read(&path), *file);
        // Into memory too.
        let mut http = Http::probe(&format!("{base}/root"), QUICK).unwrap();
        assert_eq!(http.read_at(5, file.len() - 9).unwrap(), file[5..file.len() - 4]);
    }

    fn fs_read(path: &std::path::Path) -> Vec<u8> {
        std::fs::read(path).unwrap()
    }

    #[test]
    fn a_failed_range_is_tried_again_and_goes_on_where_it_broke_off() {
        // Three ranges: from 0, about 4.3 MiB and about 8.7 MiB.
        let file = Arc::new(data(13 << 20));
        let served = file.clone();
        let tries = Arc::new(Mutex::new(BTreeMap::<u64, usize>::new()));
        let seen = tries.clone();
        let cut = AtomicBool::new(false);
        let base = serve(move |_, range| {
            let n = {
                let mut tries = seen.lock().unwrap();
                *tries.entry(range.0).and_modify(|n| *n += 1).or_insert(1)
            };
            match (range.0, n) {
                // The second range: a server error first.
                (o, 1) if o > 0 && o < (5 << 20) => Answer::status(503),
                // The last: cut off halfway first.
                (o, 1) if o >= (5 << 20) && !cut.swap(true, Ordering::SeqCst) => {
                    let mut a = Answer::range(&served, range);
                    a.cut = Some(a.body.len() / 2);
                    a
                }
                _ => Answer::range(&served, range),
            }
        });
        let http = Http::new(&format!("{base}/root"), file.len() as u64, QUICK).unwrap();
        let out = tempfile::tempfile().unwrap();
        let mut hash = Sha256::new();
        let mut heard = vec![];
        assert!(http.download(&out, 0, &mut hash, &mut |n| heard.push(n), &|| true).unwrap());
        assert_eq!(hex(&hash.finalize()), sha(&file));
        assert!(heard.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(heard.last(), Some(&(file.len() as u64)));
        // The cut-off range went on from where it broke off.
        let tries = tries.lock().unwrap();
        assert_eq!(tries.keys().filter(|&&o| o >= (5 << 20)).count(), 2, "{tries:?}");
        assert_eq!(tries.values().filter(|&&n| n == 2).count(), 2, "{tries:?}");
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn an_expired_redirect_is_resolved_again_once() {
        let file = Arc::new(data(13 << 20));
        let served = file.clone();
        let resolved = Arc::new(AtomicUsize::new(0));
        let used = Arc::new(AtomicUsize::new(0));
        let (resolves, uses) = (resolved.clone(), used.clone());
        let base = serve(move |path, range| {
            if path == "/root" {
                let generation = resolves.fetch_add(1, Ordering::SeqCst) + 1;
                let mut a = Answer::status(302);
                a.headers.push(("Location", format!("/signed/{generation}")));
                return a;
            }
            // The first signed address expires after three requests.
            if path == "/signed/1" && uses.fetch_add(1, Ordering::SeqCst) >= 3 {
                return Answer::status(403);
            }
            Answer::range(&served, range)
        });
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(Some(dir.path())).unwrap();
        let path = store.fetch(&format!("{base}/root"), &sha(&file), 1 << 30).unwrap();
        assert_eq!(fs_read(&path), *file);
        // Once for the size, once again when it expired: not once per range.
        assert_eq!(resolved.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_wrong_hash_is_refused_and_nothing_is_kept() {
        let file = Arc::new(data(6 << 20));
        let served = file.clone();
        let base = serve(move |_, range| Answer::range(&served, range));
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(Some(dir.path())).unwrap();
        let e = store.fetch(&format!("{base}/root"), &sha(b"other"), 1 << 30).unwrap_err();
        assert_eq!(e.code, Code::Format);
        assert_eq!(std::fs::read_dir(dir.path().join("files")).unwrap().count(), 0);
        // Larger than allowed: refused before downloading.
        let e = store.fetch(&format!("{base}/root"), &sha(&file), 1 << 20).unwrap_err();
        assert_eq!(e.code, Code::TooLarge);
    }

    /// A read of a remote file that nobody needs any more ends within a
    /// moment, on a line that would take many seconds; so does its fork's
    /// on another thread; a file opened outside is read to its end. (A
    /// server that sends nothing at all holds a request for its timeout,
    /// as it does for a download.)
    #[test]
    fn a_read_nobody_needs_any_more_ends_within_a_moment() {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        let file = Arc::new(data(12 << 20));
        let served = file.clone();
        let slow = serve(move |_, range| {
            // A slow line: each range would take about 13 s.
            let mut a = Answer::range(&served, range);
            a.trickle = Duration::from_millis(200);
            a
        });
        let url = format!("{slow}/ipsw");
        let needed = Arc::new(AtomicBool::new(true));
        let go: Go = {
            let needed = needed.clone();
            Arc::new(move || needed.load(SeqCst))
        };
        let (mut inside, mut fork) = while_needed(go.clone(), || {
            let http = Http::new(&url, file.len() as u64, QUICK).unwrap();
            let fork = http.fork().unwrap();
            (http, fork)
        });
        // Opened after the scope: no predicate.
        let mut outside = Http::new(&url, file.len() as u64, QUICK).unwrap();
        let stopper = {
            let needed = needed.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                needed.store(false, SeqCst);
            })
        };
        let started = std::time::Instant::now();
        let forked = std::thread::spawn(move || fork.fetch(0, 9 << 20).map(drop));
        // A long stretch in ranges, and a short one in one request.
        let long = inside.fetch(0, 9 << 20).map(drop);
        let short = inside.fetch(0, 4096).map(drop);
        let took = started.elapsed();
        stopper.join().unwrap();
        for ended in [long, short, forked.join().unwrap()] {
            assert!(stopped(&ended.unwrap_err()));
        }
        assert!(took < Duration::from_millis(1300), "ended after {took:?}");
        // Several ranges asked at once: not asked at all any more.
        assert!(stopped(&inside.read_ranges(&[(0, 16), (64, 16)]).unwrap_err()));
        // Nor is a server asked for a file's size.
        let asked = while_needed(go, || Http::probe(&url, QUICK).map(drop));
        assert!(stopped(&asked.unwrap_err()));
        // The scope is over: this thread opens files as ever.
        assert!(needed_here().is_none());
        assert_eq!(outside.fetch(0, 4096).unwrap(), file[..4096]);
    }

    #[test]
    fn a_stopped_download_keeps_what_is_in_order_and_goes_on_from_there() {
        let file = Arc::new(data(17 << 20));
        let served = file.clone();
        let base = serve(move |_, range| {
            let mut a = Answer::range(&served, range);
            // The first range is slow, so it is stopped with later ones in.
            if range.0 == 0 {
                a.delay = Duration::from_millis(400);
            }
            a
        });
        let http = Http::new(&format!("{base}/root"), file.len() as u64, QUICK).unwrap();
        let out = tempfile::tempfile().unwrap();
        let mut hash = Sha256::new();
        let started = std::time::Instant::now();
        let go = || started.elapsed() < Duration::from_millis(200);
        assert!(!http.download(&out, 0, &mut hash, &mut |_| {}, &go).unwrap());
        // Nothing was in order yet: nothing is kept.
        assert_eq!(out.metadata().unwrap().len(), 0);
        let mut hash = Sha256::new();
        assert!(http.download(&out, 0, &mut hash, &mut |_| {}, &|| true).unwrap());
        assert_eq!(hex(&hash.finalize()), sha(&file));
    }

    use crate::pinned::{self, Pin};

    /// A pinned download of `file` from `base` into `dir`; what it said.
    fn pinned_fetch(
        base: &str,
        file: &[u8],
        dir: &std::path::Path,
        go: &dyn Fn(&[String]) -> bool,
    ) -> (Result<Option<pinned::Fetched>>, Vec<String>, Vec<u64>) {
        let said = Mutex::new(Vec::new());
        let mut heard = vec![];
        let (url, sha) = (format!("{base}/root"), sha(file));
        let pin = Pin { url: &url, bytes: file.len() as u64, sha256: &sha };
        let got = pinned::fetch(&pin, dir, QUICK, &mut |n| heard.push(n), &|| go(&said.lock().unwrap()), &|line| {
            said.lock().unwrap().push(line.to_owned())
        });
        (got, said.into_inner().unwrap(), heard)
    }

    fn names(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// A server whose ranges of the file are wrong in one place while the
    /// file asked for whole is right (`whole_is_right`) or wrong too.
    fn serve_broken_ranges(file: &Arc<Vec<u8>>, whole_is_right: bool, whole_delay: Duration) -> String {
        let good = file.clone();
        let mut bad = file.to_vec();
        bad[5 << 20..6 << 20].fill(0);
        let last = file.len() as u64 - 1;
        serve(move |_, range| match range {
            (0, l) if l == last && whole_is_right => {
                let mut a = Answer::range(&good, range);
                a.delay = whole_delay;
                a
            }
            _ => Answer::range(&bad, range),
        })
    }

    #[test]
    fn a_download_that_does_not_match_is_fetched_again_in_one_request() {
        let file = Arc::new(data(9 << 20));
        let base = serve_broken_ranges(&file, true, Duration::ZERO);
        let dir = tempfile::tempdir().unwrap();
        let (got, said, heard) = pinned_fetch(&base, &file, dir.path(), &|_| true);
        let got = got.unwrap().unwrap();
        assert_eq!(fs_read(&got.path), *file);
        // Both copies came over the network, and the bytes in end at the file's size.
        assert_eq!((got.fetched, got.kept), (2 * file.len() as u64, 0));
        assert_eq!(heard.last(), Some(&(file.len() as u64)));
        // Only the file is left: no partial one, none set aside, no lock.
        assert_eq!(names(dir.path()), [sha(&file)]);
        let said = said.join("\n");
        assert!(said.contains("the release expects") && said.contains("fetching it again in one request"), "{said}");
        assert!(said.contains("differed in 1 stretch") && said.contains(&format!("{}+{}: ", 5 << 20, 1 << 20)), "{said}");
        assert!(said.contains("zeros"), "{said}");
        // There now: taken as it is, nothing fetched.
        let (again, said, _) = pinned_fetch(&base, &file, dir.path(), &|_| true);
        assert_eq!((again.unwrap().unwrap().fetched, said.len()), (0, 0));
    }

    #[test]
    fn a_download_that_does_not_match_twice_is_refused_and_nothing_is_kept() {
        let file = Arc::new(data(9 << 20));
        let base = serve_broken_ranges(&file, false, Duration::ZERO);
        let dir = tempfile::tempdir().unwrap();
        let (got, said, _) = pinned_fetch(&base, &file, dir.path(), &|_| true);
        let e = got.err().unwrap();
        assert_eq!(e.code, Code::Format);
        assert!(e.message.contains("SHA-256 is ") && e.message.contains(&format!("the release expects {}", sha(&file))), "{}", e.message);
        assert_eq!(names(dir.path()), [String::new(); 0]);
        assert!(said.iter().any(|l| l.contains("fetching it again")), "{said:?}");
    }

    #[test]
    fn a_broken_partial_file_does_not_spoil_the_download() {
        let file = Arc::new(data(9 << 20));
        let served = file.clone();
        let base = serve(move |_, range| Answer::range(&served, range));
        let dir = tempfile::tempdir().unwrap();
        // An earlier run left the first 3 MiB, one byte of them wrong.
        let mut left = file[..3 << 20].to_vec();
        left[1 << 20] ^= 0xff;
        std::fs::write(dir.path().join(format!("{}.partial", sha(&file))), &left).unwrap();
        let (got, said, _) = pinned_fetch(&base, &file, dir.path(), &|_| true);
        let got = got.unwrap().unwrap();
        assert_eq!(fs_read(&got.path), *file);
        assert_eq!((got.fetched, got.kept), ((6 << 20) + file.len() as u64, 3 << 20));
        assert_eq!(names(dir.path()), [sha(&file)]);
        let said = said.join("\n");
        assert!(said.contains(&format!("{} bytes kept from before", 3 << 20)), "{said}");
        assert!(said.contains(&format!("{}+{}: 1 bytes differ, other content", 1 << 20, 1 << 20)), "{said}");
    }

    #[test]
    fn the_second_fetch_can_be_stopped() {
        let file = Arc::new(data(9 << 20));
        let base = serve_broken_ranges(&file, true, Duration::from_millis(600));
        let dir = tempfile::tempdir().unwrap();
        // Told to stop once the second fetch has begun.
        let go = |said: &[String]| !said.iter().any(|l| l.contains("fetching it again"));
        let (got, _, _) = pinned_fetch(&base, &file, dir.path(), &go);
        assert!(got.unwrap().is_none());
        assert_eq!(names(dir.path()), [String::new(); 0]);
        // Asked again later, it is fetched.
        let (got, _, _) = pinned_fetch(&base, &file, dir.path(), &|_| true);
        assert_eq!(fs_read(&got.unwrap().unwrap().path), *file);
    }

    #[test]
    fn two_downloads_of_one_file_do_not_share_its_partial_file() {
        // Two orchards at once (two processes; here two threads, whose locks
        // exclude each other the same way): the second waits and takes the
        // first's file. Before, it emptied the partial file the first was
        // writing and both failed their checksum.
        let file = Arc::new(data(13 << 20));
        let served = file.clone();
        let requests = Arc::new(AtomicUsize::new(0));
        let count = requests.clone();
        let base = serve(move |_, range| {
            count.fetch_add(1, Ordering::SeqCst);
            let mut a = Answer::range(&served, range);
            a.delay = Duration::from_millis(150);
            a
        });
        let dir = tempfile::tempdir().unwrap();
        let started: Vec<_> = (0..2)
            .map(|_| {
                let (base, file, dir) = (base.clone(), file.clone(), dir.path().to_owned());
                std::thread::spawn(move || {
                    let (got, said, _) = pinned_fetch(&base, &file, &dir, &|_| true);
                    (got.unwrap().unwrap(), said)
                })
            })
            .collect();
        let both: Vec<_> = started.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(fs_read(&both[0].0.path), *file);
        // One of them fetched it, the other waited and fetched nothing.
        let fetched: Vec<u64> = both.iter().map(|(got, _)| got.fetched).collect();
        assert!(fetched == [file.len() as u64, 0] || fetched == [0, file.len() as u64], "{fetched:?}");
        assert!(both.iter().any(|(_, said)| said.iter().any(|l| l.contains("another orchard is downloading it"))));
        // The address resolved once and each range asked for once.
        assert_eq!(requests.load(Ordering::SeqCst) as u64, 1 + ranges_of(file.len() as u64));
        assert_eq!(names(dir.path()), [sha(&file)]);
    }

    /// The record beside a partial file of `file`: that its first `upto`
    /// bytes are those of `stated`.
    fn record(file: &[u8], upto: usize, stated: &[u8]) -> String {
        format!("orchard-partial-1 {:020} {} {upto:020} {}\n", file.len(), sha(file), sha(&stated[..upto]))
    }

    /// Where the partial file of `file` and its record are in `dir`.
    fn partial_of(dir: &std::path::Path, file: &[u8]) -> (std::path::PathBuf, std::path::PathBuf) {
        (dir.join(format!("{}.partial", sha(file))), dir.join(format!("{}.partial.upto", sha(file))))
    }

    /// What a download of `file` leaves when its process is killed: the
    /// partial file at its full length, the first 5 MiB in, a hole of 4 MiB
    /// after them, and what follows in again (ranges come in any order).
    fn killed(file: &[u8]) -> Vec<u8> {
        let mut left = file.to_vec();
        left[5 << 20..9 << 20].fill(0);
        left
    }

    /// A server of `file`, each answer after `delay`, that notes the lowest
    /// byte a range began at and counts the requests.
    fn serve_noting(file: &Arc<Vec<u8>>, delay: Duration) -> (String, Arc<AtomicU64>, Arc<AtomicUsize>) {
        let served = file.clone();
        let (lowest, requests) = (Arc::new(AtomicU64::new(u64::MAX)), Arc::new(AtomicUsize::new(0)));
        let (low, count) = (lowest.clone(), requests.clone());
        let base = serve(move |_, range| {
            count.fetch_add(1, Ordering::SeqCst);
            // Byte 0 alone is the request that resolves the address.
            if range != (0, 0) {
                low.fetch_min(range.0, Ordering::SeqCst);
            }
            let mut a = Answer::range(&served, range);
            a.delay = delay;
            a
        });
        (base, lowest, requests)
    }

    /// A server of `file` whose ranges from 8 MiB on wait until the test
    /// sets the returned flag (at most 30 s), however slow the machine is.
    fn serve_late_from_8(file: &Arc<Vec<u8>>) -> (String, Arc<AtomicBool>) {
        let served = file.clone();
        let release = Arc::new(AtomicBool::new(false));
        let released = release.clone();
        let base = serve(move |_, range| {
            if range.0 >= 8 << 20 {
                let since = std::time::Instant::now();
                while !released.load(Ordering::SeqCst) && since.elapsed() < Duration::from_secs(30) {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            Answer::range(&served, range)
        });
        (base, release)
    }

    #[test]
    fn a_killed_download_goes_on_from_what_its_record_proves() {
        let file = Arc::new(data(13 << 20));
        let (base, lowest, _) = serve_noting(&file, Duration::ZERO);
        let dir = tempfile::tempdir().unwrap();
        let (partial, upto) = partial_of(dir.path(), &file);
        std::fs::write(&partial, killed(&file)).unwrap();
        std::fs::write(&upto, record(&file, 5 << 20, &file)).unwrap();
        let (got, said, _) = pinned_fetch(&base, &file, dir.path(), &|_| true);
        let got = got.unwrap().unwrap();
        // The hole and all after it came again; nothing before it did.
        assert_eq!(fs_read(&got.path), *file);
        assert_eq!((got.fetched, got.kept), (8 << 20, 5 << 20));
        assert_eq!(lowest.load(Ordering::SeqCst), 5 << 20);
        assert!(said.join("\n").contains(&format!("{} bytes kept from before", 5 << 20)), "{said:?}");
        assert_eq!(names(dir.path()), [sha(&file)]);
    }

    #[test]
    fn a_download_leaves_a_record_that_the_next_one_goes_on_from() {
        // Four ranges of 4.25 MiB. The first two come at once, the others
        // only once both files are copied as they are, which is what a kill
        // at that moment leaves.
        let file = Arc::new(data(17 << 20));
        let (slow, release) = serve_late_from_8(&file);
        let dir = tempfile::tempdir().unwrap();
        let (partial, upto) = partial_of(dir.path(), &file);
        let running = {
            let (file, dir) = (file.clone(), dir.path().to_owned());
            std::thread::spawn(move || pinned_fetch(&slow, &file, &dir, &|_| true).0)
        };
        let started = std::time::Instant::now();
        // The record first: the partial file only ever gets ahead of it.
        let line = loop {
            match std::fs::read_to_string(&upto) {
                Ok(line) if line.ends_with('\n') => break line,
                _ => assert!(started.elapsed() < Duration::from_secs(10), "no record was written"),
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let left = fs_read(&partial);
        release.store(true, Ordering::SeqCst);
        // Not cut back: as long as the file, with the late ranges missing.
        assert_eq!(left.len(), file.len());
        assert!(left != *file);
        let at: u64 = line.split(' ').nth(3).unwrap().parse().unwrap();
        assert!(at > 0 && at < 9 << 20, "{line}");
        assert_eq!(line, record(&file, at as usize, &file));
        // The download itself ends well and leaves no record.
        assert_eq!(fs_read(&running.join().unwrap().unwrap().unwrap().path), *file);
        assert_eq!(names(dir.path()), [sha(&file)]);

        let (base, lowest, _) = serve_noting(&file, Duration::ZERO);
        let dir = tempfile::tempdir().unwrap();
        let (partial, upto) = partial_of(dir.path(), &file);
        std::fs::write(&partial, &left).unwrap();
        std::fs::write(&upto, &line).unwrap();
        let (got, _, _) = pinned_fetch(&base, &file, dir.path(), &|_| true);
        let got = got.unwrap().unwrap();
        assert_eq!(fs_read(&got.path), *file);
        assert_eq!((got.fetched, got.kept), (file.len() as u64 - at, at));
        assert_eq!(lowest.load(Ordering::SeqCst), at);
        assert_eq!(names(dir.path()), [sha(&file)]);
    }

    #[test]
    fn a_record_that_proves_nothing_starts_the_download_over() {
        let file = Arc::new(data(13 << 20));
        // Another file of the same size, and one of another size.
        let mut other = file.to_vec();
        other[0] ^= 1;
        let longer = data(14 << 20);
        let good = record(&file, 5 << 20, &file);
        // Where a record's last field, the hash of the bytes, begins.
        let hash_at = good.len() - 65;
        let earlier = record(&file, 4 << 20, &file);
        let records: Vec<(&str, Option<Vec<u8>>)> = vec![
            ("none", None),
            ("empty", Some(vec![])),
            ("garbage", Some(vec![0xa7; good.len()])),
            ("much too long", Some(vec![b'1'; 1 << 20])),
            ("cut short", Some(good.as_bytes()[..good.len() - 1].to_vec())),
            // The offset of one write and the hash of another.
            ("torn", Some([&good.as_bytes()[..hash_at], &earlier.as_bytes()[hash_at..]].concat())),
            ("beyond the file", Some(record(&longer, 14 << 20, &longer).replace(&sha(&longer), &sha(&file)).into_bytes())),
            ("of a file of another size", Some(record(&longer, 5 << 20, &longer).replace(&sha(&longer), &sha(&file)).into_bytes())),
            ("of another file", Some(record(&other, 5 << 20, &other).into_bytes())),
            ("of another file's bytes", Some(record(&file, 5 << 20, &other).into_bytes())),
            // True of the file, not of what is on disk: it reaches into the hole.
            ("ahead of the disk", Some(record(&file, 7 << 20, &file).into_bytes())),
            ("ahead of the disk, to the end", Some(record(&file, 13 << 20, &file).into_bytes())),
        ];
        for (what, record) in records {
            let (base, lowest, _) = serve_noting(&file, Duration::ZERO);
            let dir = tempfile::tempdir().unwrap();
            let (partial, upto) = partial_of(dir.path(), &file);
            std::fs::write(&partial, killed(&file)).unwrap();
            if let Some(record) = record {
                std::fs::write(&upto, record).unwrap();
            }
            let (got, said, _) = pinned_fetch(&base, &file, dir.path(), &|_| true);
            let got = got.unwrap().unwrap();
            assert_eq!(fs_read(&got.path), *file, "{what}");
            // All of it came over the network, once: nothing was kept, and
            // no checksum failed on the way.
            assert_eq!((got.fetched, got.kept), (file.len() as u64, 0), "{what}");
            assert_eq!(lowest.load(Ordering::SeqCst), 0, "{what}");
            assert!(said.is_empty(), "{what}: {said:?}");
            assert_eq!(names(dir.path()), [sha(&file)], "{what}");
        }
    }

    #[test]
    fn a_stopped_download_is_cut_back_and_needs_no_record() {
        let file = Arc::new(data(17 << 20));
        let (slow, release) = serve_late_from_8(&file);
        let dir = tempfile::tempdir().unwrap();
        let (partial, upto) = partial_of(dir.path(), &file);
        // Told to stop once a record is written (the file is there, empty,
        // from the download's start: bytes are in order once it says so).
        // The late ranges come once it was told.
        let go_on = |_: &[String]| {
            let stop = std::fs::metadata(&upto).is_ok_and(|m| m.len() > 0);
            if stop {
                release.store(true, Ordering::SeqCst);
            }
            !stop
        };
        let (got, _, _) = pinned_fetch(&slow, &file, dir.path(), &go_on);
        assert!(got.unwrap().is_none());
        let left = std::fs::metadata(&partial).unwrap().len();
        assert!(left > 0 && left < 9 << 20, "{left}");
        // Whatever the record says, all of a file that was cut back is kept.
        std::fs::write(&upto, b"nothing of use").unwrap();
        let (base, lowest, _) = serve_noting(&file, Duration::ZERO);
        let (got, _, _) = pinned_fetch(&base, &file, dir.path(), &|_| true);
        let got = got.unwrap().unwrap();
        assert_eq!(fs_read(&got.path), *file);
        assert_eq!((got.fetched, got.kept), (file.len() as u64 - left, left));
        assert_eq!(lowest.load(Ordering::SeqCst), left);
        assert_eq!(names(dir.path()), [sha(&file)]);
    }

    #[test]
    fn two_downloads_at_once_after_a_kill_share_one_record() {
        // Both find the killed download's files. One takes the lock, goes
        // on from the record and writes it anew; the other waits for the
        // finished file and reads or writes neither.
        let file = Arc::new(data(13 << 20));
        let (base, lowest, requests) = serve_noting(&file, Duration::from_millis(150));
        let dir = tempfile::tempdir().unwrap();
        let (partial, upto) = partial_of(dir.path(), &file);
        std::fs::write(&partial, killed(&file)).unwrap();
        std::fs::write(&upto, record(&file, 5 << 20, &file)).unwrap();
        let started: Vec<_> = (0..2)
            .map(|_| {
                let (base, file, dir) = (base.clone(), file.clone(), dir.path().to_owned());
                std::thread::spawn(move || {
                    let (got, said, _) = pinned_fetch(&base, &file, &dir, &|_| true);
                    (got.unwrap().unwrap(), said)
                })
            })
            .collect();
        let both: Vec<_> = started.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(fs_read(&both[0].0.path), *file);
        let mut took: Vec<(u64, u64)> = both.iter().map(|(got, _)| (got.fetched, got.kept)).collect();
        took.sort();
        assert_eq!(took, [(0, 0), (8 << 20, 5 << 20)]);
        assert!(both.iter().any(|(_, said)| said.iter().any(|l| l.contains("another orchard is downloading it"))));
        // The address resolved once and each missing range asked for once.
        assert_eq!(lowest.load(Ordering::SeqCst), 5 << 20);
        assert_eq!(requests.load(Ordering::SeqCst) as u64, 1 + ranges_of(8 << 20));
        assert_eq!(names(dir.path()), [sha(&file)]);
    }

    #[test]
    fn retried_ranges_are_noted_for_the_run_log() {
        let file = Arc::new(data(13 << 20));
        let served = file.clone();
        let failed = AtomicBool::new(false);
        let base = serve(move |_, range| match range.0 {
            o if o > (5 << 20) && !failed.swap(true, Ordering::SeqCst) => Answer::status(503),
            _ => Answer::range(&served, range),
        });
        let http = Http::new(&format!("{base}/root"), file.len() as u64, QUICK).unwrap();
        let out = tempfile::tempfile().unwrap();
        assert!(http.download(&out, 0, &mut Sha256::new(), &mut |_| {}, &|| true).unwrap());
        let notes = http.notes();
        assert_eq!(notes.len(), 1, "{notes:?}");
        // Where the range is and why, without the address it was asked at.
        assert!(notes[0].starts_with("range ") && notes[0].ends_with("HTTP 503") && !notes[0].contains("127.0.0.1"), "{notes:?}");
        assert!(http.notes().is_empty());
    }

    #[test]
    fn a_small_file_is_one_request() {
        let file = Arc::new(data(100_000));
        let served = file.clone();
        let requests = Arc::new(AtomicUsize::new(0));
        let count = requests.clone();
        let base = serve(move |_, range| {
            count.fetch_add(1, Ordering::SeqCst);
            Answer::range(&served, range)
        });
        let mut http = Http::probe(&format!("{base}/small"), QUICK).unwrap();
        assert_eq!(http.read_at(0, file.len()).unwrap(), *file);
        // The probe for the size, then the file.
        assert_eq!(requests.load(Ordering::SeqCst), 2);
    }
}

/// Fetches a release's pointer file (`latest.json`), which names its newest
/// build: again a few times when it is "not found", for up to ten seconds.
/// A new build replaces the file, and for a moment in between there is none
/// (a build of ours failed on exactly that).
pub fn pointer<T>(mut fetch: impl FnMut() -> crate::Result<T>) -> crate::Result<T> {
    let mut tries = 0;
    loop {
        match fetch() {
            Err(e) if tries < 5 && not_there(&e) => {
                tries += 1;
                std::thread::sleep(POINTER_WAIT.with(|w| w.get()));
            }
            other => return other,
        }
    }
}

/// "Not found", from either way a file is fetched here: a probe's own
/// error, or the HTTP library's text.
fn not_there(e: &crate::Error) -> bool {
    e.code == crate::Code::NotFound || e.message.contains("http status: 404")
}

thread_local! {
    /// Between two tries for a pointer file; a test sets none.
    static POINTER_WAIT: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::from_secs(2)) };
}

#[cfg(test)]
mod pointer_tests {
    use super::*;
    use crate::{Code, Error};

    #[test]
    fn a_pointer_that_is_not_there_is_fetched_again() {
        POINTER_WAIT.with(|w| w.set(std::time::Duration::ZERO));
        // Gone twice (a probe's error, then the library's text), then there.
        let mut calls = 0;
        let got = pointer(|| {
            calls += 1;
            match calls {
                1 => Err(Error::new(Code::NotFound, "https://x/latest.json is not there (HTTP 404)")),
                2 => Err(Error::new(Code::Network, "http status: 404")),
                _ => Ok(calls),
            }
        });
        assert_eq!(got.unwrap(), 3);
        // Another failure is returned at once.
        let mut calls = 0;
        let got: crate::Result<()> = pointer(|| {
            calls += 1;
            Err(Error::new(Code::Network, "timed out"))
        });
        assert!(got.is_err());
        assert_eq!(calls, 1);
        // Never there: six tries, then the error.
        let mut calls = 0;
        let got: crate::Result<()> = pointer(|| {
            calls += 1;
            Err(Error::new(Code::NotFound, "gone"))
        });
        assert_eq!((got.is_err(), calls), (true, 6));
    }
}
