//! Experimental: `orchard ramdisk-shell`, commands for the program in Apple's
//! restore ramdisk (ramdisk/orchard-ramdisk) over usbmux, with the token of
//! the last `orchard run --apple-ramdisk --ramdisk-program` boot.
//!
//! Each line runs a program on the device (`exec`), looked up in the
//! ramdisk's folders and in /mnt10, the program's folder in RAM. Built in:
//! `put LOCAL REMOTE`, `get REMOTE LOCAL`, `log`, `snapshot`, `prepare`,
//! `spacemap`, `resize BYTES` (writes: Apple's APFSContainerResize),
//! `restart`, `ping`, `status`, `request JSON` (any request), `exit`.
use crate::args::Global;
use crate::output::Output;
use orchard_cache::store::Store;
use orchard_cache::{Code, Context, Error, Result};
use orchard_runtime::companion::Client;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Where `orchard run` keeps the last ramdisk boot's token.
pub fn token_file(store: &Store) -> PathBuf {
    store.dir().join("ramdisk-token")
}

const CHUNK: usize = 512 << 10;

pub fn run(global: &Global, line: &[String]) -> Result<Output> {
    let store = Store::open(global.cache.as_deref())?;
    let token = std::fs::read_to_string(token_file(&store))
        .map_err(|_| Error::new(Code::NotFound, "no ramdisk boot's token").hint("boot with orchard run --apple-ramdisk --ramdisk-program FILE"))?;
    let socket = Path::new(orchard_runtime::usbmux::SOCKET);
    let udid = orchard_runtime::usbmux::devices(socket)?
        .into_iter()
        .find(|d| d.usb)
        .ok_or_else(|| Error::new(Code::NoDevice, "usbmuxd doesn't see a device on USB"))?
        .udid;
    let (mut client, hello) = Client::connect_port(socket, &udid, orchard_boards::ramdisk::PROBE_PORT, token.trim())?;
    client.answer_within(Duration::from_secs(600))?;
    if !line.is_empty() {
        let code = one(&mut client, &line.join(" "))?;
        std::process::exit(code);
    }
    eprintln!("{} in Apple's restore ramdisk. put LOCAL REMOTE, get REMOTE LOCAL, log, snapshot, prepare, exit.", hello.machine);
    let stdin = std::io::stdin();
    loop {
        eprint!("ramdisk# ");
        std::io::stderr().flush().ok();
        let mut text = String::new();
        if stdin.lock().read_line(&mut text)? == 0 {
            break;
        }
        match text.trim() {
            "" => continue,
            "exit" | "quit" => break,
            command => {
                if let Err(e) = one(&mut client, command) {
                    eprintln!("error: {}", e.message);
                }
            }
        }
    }
    std::process::exit(0)
}

/// Runs one command line; the program's exit status (0 for the built-ins).
fn one(client: &mut Client, command: &str) -> Result<i32> {
    // Any request of the program's protocol, as JSON: the line as it is,
    // since its quotes are the JSON's own.
    if let Some(body) = request_of(command) {
        let body: Value = serde_json::from_str(body).map_err(|e| Error::new(Code::InvalidInput, format!("not JSON: {e}")))?;
        return print_json(client.call(body)?);
    }
    let words = split(command)?;
    match words.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["put", local, remote] => {
            let bytes = std::fs::read(local).context(local)?;
            let mode = std::fs::metadata(local).map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777).unwrap_or(0o644);
            for (i, piece) in bytes.chunks(CHUNK).enumerate() {
                let data = b64_encode(piece);
                client.call(json!({"put": {"path": remote, "data": data, "append": i > 0, "mode": mode}}))?;
            }
            if bytes.is_empty() {
                client.call(json!({"put": {"path": remote, "data": "", "mode": mode}}))?;
            }
            eprintln!("{} bytes to {remote}", bytes.len());
            Ok(0)
        }
        ["get", remote, local] => {
            let mut out = Vec::new();
            loop {
                let answer = client.call(json!({"get": {"path": remote, "offset": out.len(), "length": 1 << 20}}))?;
                let piece = b64_decode(answer["data"].as_str().unwrap_or_default())
                    .ok_or_else(|| Error::new(Code::Format, "the program's data is not base64"))?;
                let size = answer["size"].as_u64().unwrap_or(0) as usize;
                out.extend(piece.iter());
                if piece.is_empty() || out.len() >= size {
                    break;
                }
            }
            std::fs::write(local, &out).context(local)?;
            eprintln!("{} bytes to {local}", out.len());
            Ok(0)
        }
        ["log"] => {
            print!("{}", client.log()?);
            Ok(0)
        }
        // The kernel's own log and a folder's entries; both read only.
        ["kernel"] => {
            print!("{}", client.call(json!({"kernel": {}}))?["text"].as_str().unwrap_or_default());
            Ok(0)
        }
        ["list", path] => {
            print!("{}", client.call(json!({"list": {"path": path}}))?["text"].as_str().unwrap_or_default());
            Ok(0)
        }
        ["snapshot"] => print_json(client.call(json!({"snapshot": {}}))?),
        ["prepare"] => print_json(client.call(json!({"prepare": {}}))?),
        ["spacemap"] => print_json(client.call(json!({"spacemap": {}}))?),
        // Every APFS volume the kernel has and what the disk says of the
        // container's; changes nothing.
        ["volumes"] => print_json(client.call(json!({"volumes": {}}))?),
        // Out of the ramdisk into iOS; refused while a resize runs.
        ["restart"] => print_json(client.call(json!({"restart": {}}))?),
        ["ping"] => print_json(client.call(json!({"ping": {}}))?),
        ["status"] => print_json(client.call(json!({"status": {}}))?),
        ["resize", bytes] => {
            let bytes: i64 = bytes.parse().map_err(|_| Error::new(Code::InvalidInput, "resize takes a size in bytes"))?;
            print_json(client.call(json!({"resize": {"bytes": bytes}}))?)
        }
        _ => {
            let answer = client.call(json!({"exec": {"argv": words, "timeout": 300}}))?;
            print!("{}", answer["output"].as_str().unwrap_or_default());
            std::io::stdout().flush().ok();
            let status = answer["status"].as_i64().unwrap_or(-1) as i32;
            if status != 0 {
                eprintln!("[exit {status}]");
            }
            Ok(status)
        }
    }
}

/// The JSON of a `request JSON` line.
fn request_of(command: &str) -> Option<&str> {
    let rest = command.trim_start().strip_prefix("request")?;
    rest.starts_with([' ', '\t']).then(|| rest.trim())
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let v = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= chunk.len() { B64[(v >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

fn b64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut v, mut bits) = (0u32, 0);
    for c in text.bytes().filter(|&c| c != b'=') {
        v = (v << 6) | B64.iter().position(|&b| b == c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((v >> bits) as u8);
        }
    }
    Some(out)
}

fn print_json(value: Value) -> Result<i32> {
    println!("{}", serde_json::to_string_pretty(&value).unwrap_or_default());
    Ok(0)
}

/// Words, with "double" or 'single' quotes keeping spaces and \ escaping.
fn split(line: &str) -> Result<Vec<String>> {
    let (mut words, mut word, mut quote, mut any) = (Vec::new(), String::new(), None, false);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, ' ' | '\t') => {
                if any {
                    words.push(std::mem::take(&mut word));
                    any = false;
                }
            }
            (None, '"' | '\'') => {
                quote = Some(c);
                any = true;
            }
            (Some(q), c) if c == q => quote = None,
            (Some('\''), c) => word.push(c),
            (_, '\\') => {
                word.push(chars.next().unwrap_or('\\'));
                any = true;
            }
            (_, c) => {
                word.push(c);
                any = true;
            }
        }
    }
    if quote.is_some() {
        return Err(Error::new(Code::InvalidInput, "unclosed quote"));
    }
    if any {
        words.push(word);
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::split;

    #[test]
    fn base64_round_trips() {
        for data in [&b""[..], b"f", b"fo", b"foo", b"foob", &[0xff, 0, 0x80, 7]] {
            assert_eq!(super::b64_decode(&super::b64_encode(data)).unwrap(), data);
        }
        assert_eq!(super::b64_encode(b"foo"), "Zm9v");
    }

    /// A request's JSON keeps its quotes, which the words of a line lose.
    #[test]
    fn a_request_is_the_line_as_it_is() {
        assert_eq!(super::request_of(r#"request {"restart":{}}"#), Some(r#"{"restart":{}}"#));
        assert_eq!(super::request_of(r#"  request  {"log": {}} "#), Some(r#"{"log": {}}"#));
        assert_eq!((super::request_of("requests x"), super::request_of("restart")), (None, None));
    }

    #[test]
    fn splits_like_a_shell() {
        assert_eq!(split(r#"mount_apfs -o ro "/dev/disk1 s1" 'a b' c\ d"#).unwrap(), ["mount_apfs", "-o", "ro", "/dev/disk1 s1", "a b", "c d"]);
        assert!(split("echo \"open").is_err());
    }
}
