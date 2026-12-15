//! Reading byte ranges of a remote file over HTTPS.
use crate::source::Source;
use crate::{Code, Error, Result};
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Tries per range. Only connection failures, 429 and 5xx are retried.
const ATTEMPTS: u32 = 3;
/// The slowest body rate a range may have, in bytes per second. A slow link
/// that keeps delivering succeeds; a stalled one fails.
const MIN_RATE: u64 = 64 * 1024;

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

/// A remote file. The caller knows its size from the catalog, so the
/// server's idea of the size is checked, not trusted.
pub struct Http {
    agent: ureq::Agent,
    url: String,
    size: u64,
    timeout: Duration,
    /// ETag or Last-Modified of the first response. A different one later
    /// means the file changed, and members would mix two versions.
    version: Option<String>,
    /// Whether the server answers several ranges in one response: unknown
    /// until the first such request.
    multipart: Option<bool>,
}

impl Http {
    /// `timeout` bounds connecting, the response headers and each body read.
    pub fn new(url: &str, size: u64, timeout: Duration) -> Result<Http> {
        Ok(Http {
            agent: agent(url, timeout)?,
            url: url.into(),
            size,
            timeout,
            version: None,
            multipart: None,
        })
    }

    /// Opens a remote file whose size is not known in advance, asking the
    /// server for it.
    pub fn probe(url: &str, timeout: Duration) -> Result<Http> {
        let agent = agent(url, timeout)?;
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
        Ok(Http {
            agent,
            url: url.into(),
            size,
            timeout,
            version: None,
            multipart: None,
        })
    }

    fn request(&mut self, offset: u64, len: usize) -> std::result::Result<Vec<u8>, Failure> {
        let last = offset + len as u64 - 1;
        let deadline = self.timeout + Duration::from_secs((len as u64).div_ceil(MIN_RATE));
        let mut response = self
            .agent
            .get(&self.url)
            .header("Range", format!("bytes={offset}-{last}"))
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
        let reply = Reply {
            status: response.status().as_u16(),
            content_range: header("Content-Range"),
            content_encoding: header("Content-Encoding"),
            version: header("ETag").or_else(|| header("Last-Modified")),
        };
        reply
            .check(offset, last, self.size, &mut self.version)
            .map_err(Failure::Final)?;
        let mut data = Vec::with_capacity(len);
        response
            .body_mut()
            .as_reader()
            .take(len as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|e| Failure::Retry(e.to_string()))?;
        DOWNLOADED.fetch_add(data.len() as u64, Ordering::Relaxed);
        if data.len() != len {
            return Err(Failure::Final(Error::new(
                Code::Network,
                "range response has the wrong length",
            )));
        }
        Ok(data)
    }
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
        match (&self.version, version) {
            (Some(first), Some(now)) if *first != now => {
                return Err(Failure::Final(Error::new(
                    Code::Network,
                    "remote file changed while reading it",
                )))
            }
            (None, Some(now)) => self.version = Some(now),
            _ => {}
        }
        let mut body = Vec::with_capacity(limit);
        response
            .body_mut()
            .as_reader()
            .take(limit as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|e| Failure::Retry(e.to_string()))?;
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

pub fn agent(url: &str, timeout: Duration) -> Result<ureq::Agent> {
    if !url.starts_with("https://") {
        return Err(Error::new(
            Code::InvalidInput,
            "firmware URLs must use HTTPS",
        ));
    }
    let config = ureq::Agent::config_builder()
        .https_only(true)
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
        if len == 0 {
            return Ok(Vec::new());
        }
        for attempt in 1.. {
            match self.request(offset, len) {
                Ok(data) => return Ok(data),
                Err(Failure::Retry(_)) if attempt < ATTEMPTS => {
                    std::thread::sleep(Duration::from_millis(500 << (attempt - 1)));
                }
                Err(Failure::Retry(message)) => return Err(Error::new(Code::Network, message)),
                Err(Failure::Final(e)) => return Err(e),
            }
        }
        unreachable!()
    }

    /// The same file over the same pool of connections.
    fn fork(&self) -> Option<Box<dyn Source + Send>> {
        Some(Box::new(Http {
            agent: self.agent.clone(),
            url: self.url.clone(),
            size: self.size,
            timeout: self.timeout,
            version: self.version.clone(),
            multipart: self.multipart,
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
                    Err(Failure::Retry(_)) if attempt < ATTEMPTS => {
                        std::thread::sleep(Duration::from_millis(500 << (attempt - 1)));
                        attempt += 1;
                    }
                    Err(Failure::Retry(message)) => return Err(Error::new(Code::Network, message)),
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
    Retry(String),
    Final(Error),
}

impl From<ureq::Error> for Failure {
    fn from(e: ureq::Error) -> Failure {
        use ureq::Error::*;
        match e {
            StatusCode(code) if code == 429 || code >= 500 => Failure::Retry(e.to_string()),
            Io(_) | Timeout(_) | ConnectionFailed | HostNotFound | BodyStalled => {
                Failure::Retry(e.to_string())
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
