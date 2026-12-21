//! A stand-in on this computer for the server xtool gets its device tokens
//! from, so the Apple ID sign-in works.
//!
//! xtool signs in to Apple as a made-up Mac. A third-party server makes
//! that Mac's device tokens and also says how the Mac describes itself
//! (`/v3/client_info`); xtool sends that description to Apple unchanged.
//! The server describes a Mac on macOS 10.12.6, and Apple's sign-in
//! answers such a client with HTTP 503 (seen 2026-12-21 with xtool
//! 2.0.0-beta.5; the same with SideStore and AltStore, SideStore#1745 and
//! AltStore#1903, whose users found the cure used here: a current macOS
//! version in the description, everything else as the server gives it).
//!
//! xtool has no setting for the description, only one for the server's
//! address (`XTL_OMNISETTE_URL`). So this listens on 127.0.0.1, passes
//! every request on to the server xtool has built in, and changes that one
//! value in that one answer. What passes through is the made-up Mac's
//! token traffic. The Apple ID, its password, the two-factor code and
//! Apple's session never go to that server (xtool's
//! `OmnisetteADIProvider.swift`), so they never come through here either:
//! xtool sends them to Apple itself.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// The server xtool 2.0.0-beta.5 has built in (`OmnisetteADIProvider`'s
/// default). A newer xtool may name another: check with every new pin.
const SERVER: &str = "ani.sidestore.io";

/// The macOS the made-up Mac says it runs, in the form Apple's sign-in
/// takes ("Mac OS X", not "macOS": SideStore#1745).
const SYSTEM: &str = "Mac OS X;26.6;25F84";

/// How long one connection may stay silent before it is closed.
const QUIET: Duration = Duration::from_secs(120);

/// The address to give xtool as its token server, with the stand-in
/// started behind it (once per program). None when it can't be started or
/// the person named a server themselves: xtool then asks its own.
pub fn address() -> Option<&'static str> {
    static ADDRESS: OnceLock<Option<String>> = OnceLock::new();
    ADDRESS
        .get_or_init(|| {
            if std::env::var_os("XTL_OMNISETTE_URL").is_some() {
                return None;
            }
            let listener = TcpListener::bind("127.0.0.1:0").ok()?;
            let port = listener.local_addr().ok()?.port();
            let tls = tls()?;
            std::thread::Builder::new()
                .name("xtool-tokens".into())
                .spawn(move || {
                    for client in listener.incoming().flatten() {
                        let tls = tls.clone();
                        let _ = std::thread::Builder::new().name("xtool-tokens-one".into()).spawn(move || {
                            if let Err(e) = serve(client, &tls) {
                                orchard_cache::runlog::line("xtool", &format!("token stand-in: {e}"));
                            }
                        });
                    }
                })
                .ok()?;
            orchard_cache::runlog::line("xtool", &format!("token stand-in on 127.0.0.1:{port}, passing on to {SERVER}"));
            Some(format!("http://127.0.0.1:{port}"))
        })
        .as_deref()
}

fn tls() -> Option<Arc<rustls::ClientConfig>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().ok()?.with_root_certificates(roots).with_no_client_auth();
    Some(Arc::new(config))
}

/// `description` with its macOS version made current: the
/// `<Mac OS X;10.12.6;16G29>` (or `<macOS;…>`) part becomes [`SYSTEM`];
/// the model and the rest stay. Unchanged when it has no such part.
fn current(description: &str) -> String {
    for start in ["<Mac OS X;", "<macOS;"] {
        if let Some(at) = description.find(start) {
            if let Some(end) = description[at..].find('>') {
                return format!("{}<{SYSTEM}>{}", &description[..at], &description[at + end + 1..]);
            }
        }
    }
    description.to_owned()
}

/// The answer to `/v3/client_info`, with the description made current.
fn client_info(answer: &[u8]) -> Option<Vec<u8>> {
    let mut answer: serde_json::Value = serde_json::from_slice(answer).ok()?;
    let description = answer.get("client_info")?.as_str()?.to_owned();
    answer["client_info"] = current(&description).into();
    serde_json::to_vec(&answer).ok()
}

/// A request's head for the server: its Host is the server's, and a
/// request that isn't a WebSocket upgrade asks for the connection to be
/// closed after the answer, so each request comes through here by itself.
fn head_for_server(head: &str) -> (String, bool) {
    let mut lines = head.split("\r\n").filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or_default();
    let rest: Vec<&str> = lines.collect();
    let name = |l: &str| l.split(':').next().unwrap_or_default().trim().to_ascii_lowercase();
    let upgrade = rest.iter().any(|l| name(l) == "upgrade");
    let mut out = vec![first.to_owned()];
    for line in rest {
        match name(line).as_str() {
            "host" => out.push(format!("Host: {SERVER}")),
            "connection" if !upgrade => {}
            _ => out.push(line.to_owned()),
        }
    }
    if !upgrade {
        out.push("Connection: close".into());
    }
    (out.join("\r\n") + "\r\n\r\n", upgrade)
}

fn serve(mut client: TcpStream, tls: &Arc<rustls::ClientConfig>) -> std::io::Result<()> {
    let other = |e: String| std::io::Error::other(e);
    client.set_read_timeout(Some(QUIET))?;
    // The head, and what of the body came with it.
    let mut got = Vec::new();
    let end = loop {
        if let Some(at) = got.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        let mut some = [0u8; 4096];
        let n = client.read(&mut some)?;
        if n == 0 || got.len() > 64 * 1024 {
            return Ok(());
        }
        got.extend_from_slice(&some[..n]);
    };
    let head = String::from_utf8_lossy(&got[..end]).into_owned();
    let path = head.split(' ').nth(1).unwrap_or_default().split('?').next().unwrap_or_default().to_owned();
    if path.ends_with("/v3/client_info") {
        let agent: ureq::Agent = ureq::Agent::config_builder().https_only(true).timeout_global(Some(Duration::from_secs(30))).build().into();
        let mut answer = agent.get(format!("https://{SERVER}/v3/client_info")).call().map_err(|e| other(format!("{SERVER}: {e}")))?;
        let body = answer.body_mut().read_to_vec().map_err(|e| other(format!("{SERVER}: {e}")))?;
        let body = client_info(&body).ok_or_else(|| other(format!("{SERVER} gave no client description")))?;
        client.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes())?;
        return client.write_all(&body);
    }
    // Everything else as it is, both ways, until either side closes.
    let (head, _) = head_for_server(&head);
    let name = rustls::pki_types::ServerName::try_from(SERVER).map_err(|e| other(e.to_string()))?;
    let session = rustls::ClientConnection::new(tls.clone(), name).map_err(|e| other(e.to_string()))?;
    let socket = TcpStream::connect((SERVER, 443))?;
    socket.set_read_timeout(Some(QUIET))?;
    let mut server = rustls::StreamOwned::new(session, socket);
    server.write_all(head.as_bytes())?;
    server.write_all(&got[end..])?;
    server.flush()?;
    // One thread, taking turns: short waits on each side.
    let turn = Duration::from_millis(20);
    client.set_read_timeout(Some(turn))?;
    server.sock.set_read_timeout(Some(turn))?;
    let waiting = |e: &std::io::Error| matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut);
    let mut some = [0u8; 16 * 1024];
    let mut last = Instant::now();
    loop {
        match client.read(&mut some) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                server.write_all(&some[..n])?;
                server.flush()?;
                last = Instant::now();
            }
            Err(e) if waiting(&e) => {}
            Err(e) => return Err(e),
        }
        match server.read(&mut some) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                client.write_all(&some[..n])?;
                last = Instant::now();
            }
            Err(e) if waiting(&e) => {}
            // The server closed without TLS's goodbye: the answer is through.
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        }
        if last.elapsed() > QUIET {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_macos_version_of_the_description_changes() {
        assert_eq!(current("<MacBookPro13,3> <Mac OS X;10.12.6;16G29> <com.apple.AuthKit/1 (com.apple.akd/1.0)>"), "<MacBookPro13,3> <Mac OS X;26.6;25F84> <com.apple.AuthKit/1 (com.apple.akd/1.0)>");
        assert_eq!(current("<Mac15,7> <macOS;27.0;26A5378j> <com.apple.AuthKit/1 (com.apple.akd/1.0)>"), "<Mac15,7> <Mac OS X;26.6;25F84> <com.apple.AuthKit/1 (com.apple.akd/1.0)>");
        assert_eq!(current("<PC> <Windows;6.2(0,0);9200> <x>"), "<PC> <Windows;6.2(0,0);9200> <x>");
        let answer = client_info(br#"{"client_info":"<MacBookPro13,3> <Mac OS X;10.12.6;16G29> <a>","user_agent":"akd/1.0 CFNetwork/811.5.4 Darwin/16.7.0"}"#).unwrap();
        let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(answer["client_info"], "<MacBookPro13,3> <Mac OS X;26.6;25F84> <a>");
        assert_eq!(answer["user_agent"], "akd/1.0 CFNetwork/811.5.4 Darwin/16.7.0");
        assert!(client_info(b"{}").is_none() && client_info(b"not json").is_none());
    }

    /// xtool gets its tokens through the stand-in, with the description
    /// made current. Needs the network and xtool: run with
    /// ORCHARD_XTOOL=<path to the xtool executable>.
    #[test]
    fn xtool_gets_its_tokens_through_the_stand_in() {
        let Ok(xtool) = std::env::var("ORCHARD_XTOOL") else { return };
        let address = address().expect("the stand-in starts");
        let ran = std::process::Command::new(xtool).args(["ds", "anisette"]).env("XTL_CLI", "1").env("XTL_OMNISETTE_URL", address).output().unwrap();
        let said = String::from_utf8_lossy(&ran.stdout).into_owned() + &String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "{said}");
        assert!(said.contains("X-Apple-I-MD-M: ") && said.contains(&format!("<{SYSTEM}>")), "{said}");
    }

    /// A first sign-in sets the made-up Mac up over a WebSocket: the
    /// server's first message comes through the stand-in. Needs the
    /// network: run with ORCHARD_XTOOL set, as the test above.
    #[test]
    fn the_servers_websocket_comes_through_the_stand_in() {
        if std::env::var_os("ORCHARD_XTOOL").is_none() {
            return;
        }
        let address = address().expect("the stand-in starts").trim_start_matches("http://");
        let mut socket = TcpStream::connect(address).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        socket.write_all(format!("GET /v3/provisioning_session HTTP/1.1\r\nHost: {address}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").as_bytes()).unwrap();
        let mut got = Vec::new();
        let mut some = [0u8; 4096];
        while !String::from_utf8_lossy(&got).contains("GiveIdentifier") {
            let n = socket.read(&mut some).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&got)));
            assert!(n > 0, "{}", String::from_utf8_lossy(&got));
            got.extend_from_slice(&some[..n]);
        }
        assert!(got.starts_with(b"HTTP/1.1 101"), "{}", String::from_utf8_lossy(&got));
    }

    #[test]
    fn a_request_goes_on_under_the_servers_name_and_alone() {
        let (head, upgrade) = head_for_server("POST /v3/get_headers HTTP/1.1\r\nHost: 127.0.0.1:5000\r\nConnection: keep-alive\r\nContent-Length: 12\r\n\r\n");
        assert!(!upgrade);
        assert_eq!(head, "POST /v3/get_headers HTTP/1.1\r\nHost: ani.sidestore.io\r\nContent-Length: 12\r\nConnection: close\r\n\r\n");
        let (head, upgrade) = head_for_server("GET /v3/provisioning_session HTTP/1.1\r\nHost: 127.0.0.1:5000\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n");
        assert!(upgrade);
        assert_eq!(head, "GET /v3/provisioning_session HTTP/1.1\r\nHost: ani.sidestore.io\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n");
    }
}
