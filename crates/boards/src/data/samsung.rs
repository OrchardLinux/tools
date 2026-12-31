//! A Samsung firmware, read from Samsung's own firmware server (FUS) without
//! downloading it whole: a session signs its requests, asks for one pinned
//! version by model and region, and reads byte ranges of the encrypted file,
//! decrypting each on its own (AES-ECB). The bytes go no further than this
//! machine; what a recipe makes from them is checked against its pins.
//!
//! FUS signs with Samsung's white-box tables, which orchard doesn't carry:
//! they are procured like firmware, from the one public package that holds
//! them (samloader-fus on crates.io), pinned by hash and cached.
use orchard_cache::source::Source;
use orchard_cache::store::{Key, Store};
use orchard_cache::{Code, Context, Error, Result};
use orchard_formats::samsung_fus as fus;
use std::io::Read;
use std::time::Duration;

const SERVER: &str = "https://neofussvr.sslcs.cdngc.net/";
const INFORM: &str = "NF_SmartDownloadBinaryInform.do";
const INIT: &str = "NF_SmartDownloadBinaryInitForMass.do";
const NONCE: &str = "NF_SmartDownloadGenerateNonce.do";
/// Samsung serves the files over plain HTTP only; what is read is checked
/// against the recipe's pins.
const DOWNLOAD: &str = "http://cloud-neofussvr.samsungmobile.com/NF_SmartDownloadBinaryForMass.do";
/// The client FUS expects.
const USER_AGENT: &str = "SMART 2.0";

/// The package with the white-box tables, and the tables in it.
const TABLES_PACKAGE: &str =
    "https://static.crates.io/crates/samloader-fus/samloader-fus-1.2.0.crate";
const TABLES_PACKAGE_SHA256: &str =
    "de90c22cdafb4e3417cc9e747c70c29a8c6b4ab7816b50bf9f10aca8d3f7d4bd";
const TABLES_MEMBER: &str = "samloader-fus-1.2.0/src/auth_param.dat";
const TABLES_SHA256: &str = "6f969176bbe3eca193b51509313ca45d32366cf1825a907f04fde5b64d3f35b4";
const TABLES_PACKAGE_MAX: u64 = 4 << 20;
/// Tries per range that bring nothing.
const ATTEMPTS: u32 = 3;

/// A pinned firmware as a recipe names it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    /// Such as `SM-G900F`.
    pub model: String,
    /// Such as `DBT`.
    pub region: String,
    /// `PDA/CSC/MODEM/PDA`, as FUS names it, such as
    /// `G900FXXU1CRA2/G900FDBT1CRB1/G900FXXU1CQK3/G900FXXU1CRA2`.
    pub version: String,
    /// The encrypted file's name on the server, as `BinaryInform` gives it.
    pub file: String,
    /// The decrypted file's size: the ZIP archive's.
    pub bytes: u64,
}

/// Samsung's white-box tables, from the cache or their pinned package.
pub fn tables(store: &Store) -> Result<Vec<u8>> {
    let key = Key::Sha256(TABLES_SHA256.into());
    if let Some(bytes) = store.get(&key)? {
        return Ok(bytes);
    }
    // crates.io's CDN ignores ranges, so the small package comes in one GET.
    let agent = orchard_cache::http::agent(TABLES_PACKAGE, Duration::from_secs(60))?;
    let mut gz = Vec::new();
    agent
        .get(TABLES_PACKAGE)
        .call()
        .map_err(|e| Error::new(Code::Network, e.to_string()).context(TABLES_PACKAGE))?
        .body_mut()
        .as_reader()
        .take(TABLES_PACKAGE_MAX)
        .read_to_end(&mut gz)
        .map_err(|e| Error::new(Code::Network, e.to_string()).context(TABLES_PACKAGE))?;
    orchard_cache::http::count(gz.len());
    let actual = orchard_cache::store::sha256(&gz);
    if actual != TABLES_PACKAGE_SHA256 {
        return Err(Error::new(
            Code::Format,
            format!("SHA-256 is {actual}, expected {TABLES_PACKAGE_SHA256}"),
        )
        .context(TABLES_PACKAGE));
    }
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(&gz[..])
        .take(TABLES_PACKAGE_MAX * 4)
        .read_to_end(&mut tar)
        .map_err(|e| Error::new(Code::Format, e.to_string()).context(TABLES_PACKAGE))?;
    let archive = orchard_formats::tar::read(&tar).map_err(format)?;
    let file = archive
        .files
        .iter()
        .find(|f| f.path == TABLES_MEMBER)
        .ok_or_else(|| Error::new(Code::NotFound, "no white-box tables in the package"))?;
    store.put(&key, file.data)?;
    Ok(file.data.to_vec())
}

/// A signed session with FUS.
struct Session {
    agent: ureq::Agent,
    tables: Vec<u8>,
    nonce: String,
    signature: String,
    cookies: Vec<(String, String)>,
}

impl Session {
    fn open(tables: Vec<u8>, timeout: Duration) -> Result<Session> {
        orchard_cache::guard::refuse("reading Samsung's firmware server")?;
        let config = ureq::Agent::config_builder()
            .timeout_resolve(Some(timeout))
            .timeout_connect(Some(timeout))
            .timeout_send_request(Some(timeout))
            .timeout_recv_response(Some(timeout))
            .timeout_per_read(Some(timeout))
            .http_status_as_error(false)
            .build();
        let mut session = Session {
            agent: config.into(),
            tables,
            nonce: String::new(),
            signature: String::new(),
            cookies: Vec::new(),
        };
        session.post(NONCE, String::new())?;
        if session.nonce.is_empty() {
            return Err(Error::new(Code::Network, "FUS sent no nonce"));
        }
        Ok(session)
    }

    fn authorization(&self) -> String {
        fus::authorization(&self.nonce, &self.signature)
    }

    fn cookie(&self) -> Option<String> {
        (!self.cookies.is_empty()).then(|| {
            self.cookies
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; ")
        })
    }

    fn post(&mut self, path: &str, body: String) -> Result<String> {
        let url = format!("{SERVER}{path}");
        let mut request = self
            .agent
            .post(&url)
            .header("User-Agent", USER_AGENT)
            .header("Authorization", self.authorization());
        if let Some(cookie) = self.cookie() {
            request = request.header("Cookie", cookie);
        }
        let mut response = request
            .send(body)
            .map_err(|e| Error::new(Code::Network, e.to_string()).context(&url))?;
        if let Some(nonce) = response
            .headers()
            .get("NONCE")
            .and_then(|v| v.to_str().ok())
            .filter(|n| !n.is_empty())
        {
            if nonce != self.nonce {
                self.nonce = nonce.to_owned();
                self.signature = fus::signature(&self.tables, nonce).map_err(format)?;
            }
        }
        for value in response.headers().get_all("Set-Cookie") {
            let pair = value.to_str().unwrap_or_default().split(';').next();
            if let Some((name, value)) = pair.and_then(|p| p.split_once('=')) {
                self.cookies.retain(|(k, _)| k != name.trim());
                self.cookies
                    .push((name.trim().to_owned(), value.trim().to_owned()));
            }
        }
        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|e| Error::new(Code::Network, e.to_string()).context(&url))?;
        if status != 200 {
            return Err(Error::new(Code::Network, format!("HTTP {status}")).context(&url));
        }
        Ok(text)
    }

    fn inform(&mut self, model: &str, region: &str, version: &str) -> Result<fus::Inform> {
        let body = fus::binary_inform(model, region, version, &self.nonce);
        let answer = self.post(INFORM, body)?;
        fus::parse_inform(&answer)
            .map_err(format)
            .context(format!("{model} {region} {version}"))
    }
}

fn format(e: orchard_formats::Error) -> Error {
    Error::new(Code::Format, e.to_string())
}

/// The decrypted firmware archive, read in ranges.
pub struct FusFile {
    session: Session,
    url: String,
    key: [u8; 16],
    /// The encrypted file's size.
    encrypted: u64,
    /// The decrypted bytes' size, without the last block's padding.
    size: u64,
    timeout: Duration,
    /// Model, region and version, to open a new session when the server
    /// ends this one (it does after some minutes: HTTP 401).
    firmware: (String, String, String),
    expired: std::cell::Cell<bool>,
}

impl FusFile {
    /// Opens the pinned firmware: the server must name the pinned file, and
    /// the decrypted size must be the pinned size.
    pub fn open(store: &Store, pin: &Pin, timeout: Duration) -> Result<FusFile> {
        let mut session = Session::open(tables(store)?, timeout)?;
        let inform = session.inform(&pin.model, &pin.region, &pin.version)?;
        if inform.name != pin.file {
            return Err(Error::new(
                Code::Format,
                format!(
                    "FUS names the file {}, the recipe pins {}",
                    inform.name, pin.file
                ),
            ));
        }
        let file = FusFile::start(
            session,
            &inform,
            (pin.model.clone(), pin.region.clone(), pin.version.clone()),
            timeout,
        )?;
        if file.size != pin.bytes {
            return Err(Error::new(
                Code::Format,
                format!(
                    "FUS's file holds {} bytes, the recipe pins {}",
                    file.size, pin.bytes
                ),
            ));
        }
        Ok(file)
    }

    /// Opens whatever file FUS names for a version, to measure it: a pin's
    /// file name and size come from here.
    pub fn measure(
        store: &Store,
        model: &str,
        region: &str,
        version: &str,
        timeout: Duration,
    ) -> Result<FusFile> {
        let mut session = Session::open(tables(store)?, timeout)?;
        let inform = session.inform(model, region, version)?;
        let firmware = (model.to_owned(), region.to_owned(), version.to_owned());
        FusFile::start(session, &inform, firmware, timeout)
    }

    fn start(
        mut session: Session,
        inform: &fus::Inform,
        firmware: (String, String, String),
        timeout: Duration,
    ) -> Result<FusFile> {
        let body = fus::binary_init(inform, &session.nonce);
        fus::status(&session.post(INIT, body)?).map_err(format)?;
        let encrypted = inform.size;
        if encrypted == 0 || encrypted % 16 != 0 {
            return Err(Error::new(
                Code::Format,
                "FUS's file is not whole AES blocks",
            ));
        }
        let mut file = FusFile {
            session,
            url: format!("{DOWNLOAD}?file={}{}", inform.path, inform.name),
            key: inform.key,
            encrypted,
            size: encrypted,
            timeout,
            firmware,
            expired: std::cell::Cell::new(false),
        };
        let last = file.blocks(encrypted - 16, 16)?;
        let pad = fus::padding(&last[..].try_into().expect("16 bytes")).map_err(format)?;
        file.size = encrypted - pad as u64;
        Ok(file)
    }

    pub fn name(&self) -> &str {
        self.url.rsplit('/').next().unwrap_or_default()
    }

    /// Decrypted bytes `[offset, offset + len)`, both multiples of 16.
    fn blocks(&mut self, offset: u64, len: u64) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len as usize);
        let mut attempt = 0;
        while (out.len() as u64) < len {
            let at = offset + out.len() as u64;
            match self.get(at, offset + len, &mut out) {
                Ok(()) => {}
                Err(_) if self.expired.replace(false) && attempt + 1 < ATTEMPTS => {
                    attempt += 1;
                    self.renew()?;
                    out.truncate(out.len() / 16 * 16);
                }
                Err(_) if attempt + 1 < ATTEMPTS => {
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(500 << attempt));
                    // A partial block is fetched again.
                    out.truncate(out.len() / 16 * 16);
                }
                Err(e) => return Err(e),
            }
        }
        fus::decrypt_blocks(&self.key, &mut out).map_err(format)?;
        Ok(out)
    }

    /// A new session for the same file, when the server ended the last.
    fn renew(&mut self) -> Result<()> {
        let tables = std::mem::take(&mut self.session.tables);
        let mut session = Session::open(tables, self.timeout)?;
        let (model, region, version) = &self.firmware;
        let inform = session.inform(model, region, version)?;
        if format!("{DOWNLOAD}?file={}{}", inform.path, inform.name) != self.url
            || inform.key != self.key
        {
            return Err(Error::new(
                Code::Format,
                "FUS names another file for the version in a new session",
            ));
        }
        let body = fus::binary_init(&inform, &session.nonce);
        fus::status(&session.post(INIT, body)?).map_err(format)?;
        self.session = session;
        Ok(())
    }

    fn get(&mut self, at: u64, end: u64, out: &mut Vec<u8>) -> Result<()> {
        let mut response = self.request(at, Some(end))?;
        let before = out.len();
        response
            .body_mut()
            .as_reader()
            .take(end - at)
            .read_to_end(out)
            .map_err(|e| Error::new(Code::Network, e.to_string()))?;
        orchard_cache::http::count(out.len() - before);
        if (out.len() - before) as u64 != end - at {
            return Err(Error::new(Code::Network, "FUS sent fewer bytes than asked"));
        }
        Ok(())
    }

    fn request(&self, at: u64, end: Option<u64>) -> Result<ureq::http::Response<ureq::Body>> {
        let range = match end {
            Some(end) => format!("bytes={at}-{}", end - 1),
            None => format!("bytes={at}-"),
        };
        let mut request = self.session.agent.get(&self.url);
        if let Some(cookie) = self.session.cookie() {
            request = request.header("Cookie", cookie);
        }
        let response = request
            .header("User-Agent", USER_AGENT)
            .header("Authorization", self.session.authorization())
            .header("Range", range)
            .header("Accept-Encoding", "identity")
            .config()
            .timeout_per_call(
                end.map(|end| self.timeout + Duration::from_secs((end - at).div_ceil(64 << 10))),
            )
            .build()
            .call()
            .map_err(|e| Error::new(Code::Network, e.to_string()))?;
        let status = response.status().as_u16();
        if status == 401 {
            self.expired.set(true);
        }
        if status != 206 {
            return Err(Error::new(
                Code::Network,
                format!("FUS answered a range with HTTP {status}"),
            ));
        }
        Ok(response)
    }

    /// The decrypted bytes from `offset` to the end, in one request, for a
    /// pass over a compressed member that can't be read at random.
    pub fn stream(&self, offset: u64) -> Result<impl Read + '_> {
        let start = offset / 16 * 16;
        let response = self.request(start, None)?;
        Ok(Decrypting {
            body: response.into_body().into_reader(),
            key: self.key,
            block: [0; 16],
            filled: 0,
            ready: Vec::new(),
            at: 0,
            skip: (offset - start) as usize,
            left: self.size.saturating_sub(offset),
        })
    }
}

impl Source for FusFile {
    fn size(&self) -> u64 {
        self.size
    }

    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let start = offset / 16 * 16;
        let end = (offset + len as u64).div_ceil(16) * 16;
        let end = end.min(self.encrypted);
        let bytes = self.blocks(start, end - start)?;
        let from = (offset - start) as usize;
        Ok(bytes[from..from + len].to_vec())
    }
}

/// The decrypted stream of one response.
struct Decrypting<R> {
    body: R,
    key: [u8; 16],
    block: [u8; 16],
    filled: usize,
    ready: Vec<u8>,
    /// How much of `ready` was given.
    at: usize,
    /// Bytes of the first block before the offset asked for.
    skip: usize,
    /// Decrypted bytes still to give, padding excluded.
    left: u64,
}

impl<R: Read> Read for Decrypting<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.at == self.ready.len() && self.left > 0 {
            let mut raw = vec![0u8; 256 << 10];
            let n = self.body.read(&mut raw)?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "FUS stream ended early",
                ));
            }
            orchard_cache::http::count(n);
            let mut data = Vec::with_capacity(n + 16);
            data.extend_from_slice(&self.block[..self.filled]);
            data.extend_from_slice(&raw[..n]);
            let whole = data.len() / 16 * 16;
            self.filled = data.len() - whole;
            self.block[..self.filled].copy_from_slice(&data[whole..]);
            data.truncate(whole);
            fus::decrypt_blocks(&self.key, &mut data)
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            let mut data = data.split_off(self.skip.min(data.len()));
            self.skip = 0;
            data.truncate(data.len().min(self.left as usize));
            self.left -= data.len() as u64;
            self.ready = data;
            self.at = 0;
        }
        let n = buf.len().min(self.ready.len() - self.at);
        buf[..n].copy_from_slice(&self.ready[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}
