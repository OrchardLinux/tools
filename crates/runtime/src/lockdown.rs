//! What a device running iOS or iPadOS says about itself before it trusts
//! this computer: its lockdown service (port 62078, through usbmux) answers
//! a few values without pairing. The installer asks for the model and the
//! ECID, to recognise a device that was plugged in running iPadOS instead
//! of in DFU mode (screen 1.2).
//!
//! lockdown's framing: a 4-byte big-endian length, then an XML property list.
use crate::usbmux;
use orchard_cache::{Code, Error, Result};
use plist::{Dictionary, Value};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

const PORT: u16 = 62078;
const MAX_MESSAGE: u32 = 1 << 20;

/// What the device answered; a value it keeps to itself is None.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answers {
    /// Lowercase hex without padding.
    pub ecid: Option<String>,
    /// e.g. iPad7,5.
    pub product: Option<String>,
    /// The iOS or iPadOS version it runs, e.g. 17.7.1.
    pub version: Option<String>,
    /// Its build, e.g. 21H216.
    pub build: Option<String>,
    /// Whether a passcode is set (`PasswordProtected`).
    pub password_protected: Option<bool>,
}

fn request<S: Read + Write>(stream: &mut S, body: Dictionary) -> Result<Dictionary> {
    let mut xml = Vec::new();
    Value::Dictionary(body).to_writer_xml(&mut xml).map_err(|e| Error::new(Code::Network, e.to_string()))?;
    stream.write_all(&(xml.len() as u32).to_be_bytes())?;
    stream.write_all(&xml)?;
    let mut len = [0u8; 4];
    stream.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len);
    if len == 0 || len > MAX_MESSAGE {
        return Err(Error::new(Code::Network, "lockdown sent an unexpected message"));
    }
    let mut reply = vec![0u8; len as usize];
    stream.read_exact(&mut reply)?;
    Value::from_reader(std::io::Cursor::new(reply))
        .ok()
        .and_then(Value::into_dictionary)
        .ok_or_else(|| Error::new(Code::Network, "lockdown's answer is not a property list"))
}

fn get<S: Read + Write>(stream: &mut S, key: &str) -> Result<Option<Value>> {
    let mut body = Dictionary::new();
    body.insert("Label".into(), "orchard-installer".into());
    body.insert("Request".into(), "GetValue".into());
    body.insert("Key".into(), key.into());
    let reply = request(stream, body)?;
    // An unpaired computer gets an Error (e.g. GetProhibited) for most keys.
    Ok(if reply.contains_key("Error") { None } else { reply.get("Value").cloned() })
}

/// Which service answers on the lockdown port of the device with this
/// UDID: `com.apple.mobile.lockdown` under iOS, `com.apple.mobile.restored`
/// in Apple's restore ramdisk.
pub fn query_type(socket: &Path, udid: &str) -> Result<String> {
    let mut stream = usbmux::connect(socket, udid, PORT)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut query = Dictionary::new();
    query.insert("Label".into(), "orchard-installer".into());
    query.insert("Request".into(), "QueryType".into());
    let kind = request(&mut stream, query)?;
    kind.get("Type")
        .and_then(Value::as_string)
        .map(str::to_owned)
        .ok_or_else(|| Error::new(Code::Network, "the lockdown port gave no type"))
}

/// Whether the device with this UDID runs Apple's restore ramdisk: there the
/// port answers as the restore service instead of lockdown.
pub fn in_restore(socket: &Path, udid: &str) -> bool {
    let kind = (|| -> Result<Dictionary> {
        let mut stream = usbmux::connect(socket, udid, PORT)?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        stream.set_write_timeout(Some(Duration::from_secs(3)))?;
        let mut query = Dictionary::new();
        query.insert("Label".into(), "orchard-installer".into());
        query.insert("Request".into(), "QueryType".into());
        request(&mut stream, query)
    })();
    kind.is_ok_and(|k| k.get("Type").and_then(Value::as_string) == Some("com.apple.mobile.restored"))
}

/// Asks the device with this UDID, through usbmuxd at `socket`.
pub fn ask(socket: &Path, udid: &str) -> Result<Answers> {
    let mut stream = usbmux::connect(socket, udid, PORT)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut query = Dictionary::new();
    query.insert("Label".into(), "orchard-installer".into());
    query.insert("Request".into(), "QueryType".into());
    let kind = request(&mut stream, query)?;
    if kind.get("Type").and_then(Value::as_string) != Some("com.apple.mobile.lockdown") {
        return Err(Error::new(Code::Network, "port 62078 is not lockdown"));
    }
    let product = get(&mut stream, "ProductType")?.and_then(|v| v.as_string().map(str::to_owned));
    let ecid = get(&mut stream, "UniqueChipID")?.and_then(|v| v.as_unsigned_integer()).map(|n| format!("{n:x}"));
    let version = get(&mut stream, "ProductVersion")?.and_then(|v| v.as_string().map(str::to_owned));
    let build = get(&mut stream, "BuildVersion")?.and_then(|v| v.as_string().map(str::to_owned));
    let password_protected = get(&mut stream, "PasswordProtected")?.and_then(|v| v.as_boolean());
    Ok(Answers { ecid, product, version, build, password_protected })
}

/// The device's own certificate, as the pair record has it, is the one it
/// must show: nothing else is asked of it. (Its key is too short for the
/// signature checks of today's TLS libraries; the connection is the cable.)
#[derive(Debug)]
struct Paired {
    device: Vec<u8>,
    schemes: Vec<rustls::SignatureScheme>,
}

impl rustls::client::danger::ServerCertVerifier for Paired {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.device.as_slice() {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("the device shows another certificate than the one it was paired with".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.schemes.clone()
    }
}

/// TLS as the computer the device trusts, with the pair record's certificates.
fn tls(record: &Dictionary) -> Result<rustls::ClientConnection> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
    let wrong = |what: &str| Error::new(Code::Network, format!("the pair record's {what} can't be used"));
    let pem = |key: &str| record.get(key).and_then(Value::as_data).map(<[u8]>::to_vec).ok_or_else(|| wrong(key));
    let host = CertificateDer::from_pem_slice(&pem("HostCertificate")?).map_err(|_| wrong("HostCertificate"))?;
    let key = PrivateKeyDer::from_pem_slice(&pem("HostPrivateKey")?).map_err(|_| wrong("HostPrivateKey"))?;
    let device = CertificateDer::from_pem_slice(&pem("DeviceCertificate")?).map_err(|_| wrong("DeviceCertificate"))?;
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let schemes = provider.signature_verification_algorithms.supported_schemes();
    let tls = |e: rustls::Error| Error::new(Code::Network, format!("TLS with the device: {e}"));
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(tls)?
        .dangerous()
        .with_custom_certificate_verifier(std::sync::Arc::new(Paired { device: device.as_ref().to_vec(), schemes }))
        .with_client_auth_cert(vec![host], key)
        .map_err(tls)?;
    config.enable_sni = false;
    let name = ServerName::try_from("lockdown.device").map_err(|_| wrong("name"))?;
    rustls::ClientConnection::new(std::sync::Arc::new(config), name).map_err(tls)
}

/// The words lockdown refuses a session with while the device is locked
/// since it started (it has a passcode and wasn't unlocked since).
const LOCKED: &str = "PasswordProtected";

/// Whether `error` is lockdown refusing a session because the device is
/// locked since it started.
pub fn is_locked(error: &Error) -> bool {
    error.code == Code::Refused && error.message.contains(LOCKED)
}

/// A session as the computer the device trusts: lockdown's StartSession
/// with the pair record's ids, then TLS with its certificates.
fn session(socket: &Path, udid: &str) -> Result<rustls::StreamOwned<rustls::ClientConnection, UnixStream>> {
    let wrong = |what: &str| Error::new(Code::Network, format!("the pair record's {what} can't be used"));
    let record = match usbmux::pair_record(socket, udid) {
        // Without usbmuxd nobody paired yet: orchard asks the device itself.
        Err(e) if e.code == Code::Refused && usbmux::is_own(socket) => {
            pair(socket, udid)?;
            usbmux::pair_record(socket, udid)?
        }
        other => other?,
    };
    let text = |key: &str| record.get(key).and_then(Value::as_string).map(str::to_owned).ok_or_else(|| wrong(key));

    let mut stream = usbmux::connect(socket, udid, PORT)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut start = Dictionary::new();
    start.insert("Label".into(), "orchard-installer".into());
    start.insert("ProtocolVersion".into(), "2".into());
    start.insert("Request".into(), "StartSession".into());
    start.insert("HostID".into(), text("HostID")?.into());
    start.insert("SystemBUID".into(), text("SystemBUID")?.into());
    let reply = request(&mut stream, start)?;
    if let Some(error) = reply.get("Error").and_then(Value::as_string) {
        // PasswordProtected: locked since it started. InvalidHostID: the
        // user took the trust back on the device; orchard's own usbmux
        // forgets the record, so the next try pairs again (usbmuxd's
        // preflight does that itself).
        if error == "InvalidHostID" && usbmux::is_own(socket) {
            let _ = usbmux::delete_pair_record(socket, udid);
        }
        return Err(Error::new(Code::Refused, format!("the device refused the session ({error})")).hint("unlock the device and tap Trust"));
    }
    if reply.get("EnableSessionSSL").and_then(Value::as_boolean) != Some(true) {
        return Err(Error::new(Code::Network, "lockdown offered no secure session"));
    }
    let mut tls = tls(&record)?;
    // Finished here: a handshake that fails must not pass for a device that
    // left on a request (enter_recovery).
    while tls.is_handshaking() {
        tls.complete_io(&mut stream).map_err(|e| Error::new(Code::Network, format!("TLS with the device: {e}")))?;
    }
    Ok(rustls::StreamOwned::new(tls, stream))
}

/// The records made for devices that haven't answered the Trust question
/// yet, by UDID: asked again, a device gets the same certificates.
static PENDING: std::sync::Mutex<Option<std::collections::HashMap<String, Dictionary>>> = std::sync::Mutex::new(None);

/// Pairs this computer with the device (lockdown's Pair request): the
/// device shows "Trust This Computer?" and answers once the user tapped
/// Trust; the record goes to usbmux (SavePairRecord). Until then it is
/// refused: PairingDialogResponsePending while the question is open,
/// PasswordProtected while the device is locked ([`is_locked`]),
/// UserDeniedPairing for Don't Trust. Asking again is safe.
pub fn pair(socket: &Path, udid: &str) -> Result<()> {
    let mut stream = usbmux::connect(socket, udid, PORT)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let pending = PENDING.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|p| p.get(udid).cloned());
    let mut record = match pending {
        Some(r) => r,
        None => {
            let key = get(&mut stream, "DevicePublicKey")?
                .and_then(|v| v.as_data().map(<[u8]>::to_vec))
                .ok_or_else(|| Error::new(Code::Network, "the device gave no public key to pair with"))?;
            let buid = usbmux::buid(socket)?;
            let host_id = orchard_usbmux_direct::store::uuid()?;
            let r = crate::pairing::record(&key, &buid, &host_id, crate::pairing::BITS)?;
            PENDING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().insert(udid.to_owned(), r.clone());
            r
        }
    };
    let mut options = Dictionary::new();
    options.insert("ExtendedPairingErrors".into(), true.into());
    let mut body = Dictionary::new();
    body.insert("Label".into(), "orchard-installer".into());
    body.insert("ProtocolVersion".into(), "2".into());
    body.insert("Request".into(), "Pair".into());
    body.insert("PairRecord".into(), Value::Dictionary(crate::pairing::for_device(&record)));
    body.insert("PairingOptions".into(), Value::Dictionary(options));
    let reply = request(&mut stream, body)?;
    if let Some(error) = reply.get("Error").and_then(Value::as_string) {
        let (what, hint) = match error {
            "PairingDialogResponsePending" => ("the device asks whether to trust this computer", "tap Trust on the device"),
            "UserDeniedPairing" => ("the device was told not to trust this computer", "unplug the device, plug it back in and tap Trust"),
            LOCKED => ("the device is locked", "unlock the device"),
            _ => ("the device didn't pair", "unlock the device and tap Trust"),
        };
        if error == "UserDeniedPairing" {
            PENDING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().remove(udid);
        }
        return Err(Error::new(Code::Refused, format!("{what} ({error})")).hint(hint));
    }
    if let Some(bag) = reply.get("EscrowBag") {
        record.insert("EscrowBag".into(), bag.clone());
    }
    if let Some(mac) = get(&mut stream, "WiFiAddress").ok().flatten() {
        record.insert("WiFiMACAddress".into(), mac);
    }
    usbmux::save_pair_record(socket, udid, &record)?;
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().remove(udid);
    orchard_cache::note!("{} lockdown: paired with {udid}", crate::install::stamp());
    Ok(())
}

/// A connection to one of the device's services (AFC, the crash reports),
/// started through a lockdown session: plain, or in TLS where the device asks
/// for it.
pub enum Service {
    Plain(UnixStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, UnixStream>>),
}

impl Read for Service {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Service::Plain(s) => s.read(buf),
            Service::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Service {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Service::Plain(s) => s.write(buf),
            Service::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Service::Plain(s) => s.flush(),
            Service::Tls(s) => s.flush(),
        }
    }
}

/// Starts the service `name` (`com.apple.afc`, …) as the computer the
/// device trusts, and connects to it. A device locked since it started
/// refuses ([`is_locked`]).
pub fn start_service(socket: &Path, udid: &str, name: &str) -> Result<Service> {
    let mut session = session(socket, udid)?;
    let mut body = Dictionary::new();
    body.insert("Label".into(), "orchard-installer".into());
    body.insert("Request".into(), "StartService".into());
    body.insert("Service".into(), name.into());
    let reply = request(&mut session, body)?;
    if let Some(error) = reply.get("Error").and_then(Value::as_string) {
        return Err(Error::new(Code::Refused, format!("the device didn't start {name} ({error})")));
    }
    let port = reply
        .get("Port")
        .and_then(Value::as_unsigned_integer)
        .and_then(|p| u16::try_from(p).ok())
        .ok_or_else(|| Error::new(Code::Network, format!("lockdown named no port for {name}")))?;
    let stream = usbmux::connect(socket, udid, port)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    if reply.get("EnableServiceSSL").and_then(Value::as_boolean) == Some(true) {
        let record = usbmux::pair_record(socket, udid)?;
        return Ok(Service::Tls(Box::new(rustls::StreamOwned::new(tls(&record)?, stream))));
    }
    Ok(Service::Plain(stream))
}

/// Sends a device running iOS into recovery mode, as the computer it
/// trusts. The device restarts; its answer may not arrive any more.
pub fn enter_recovery(socket: &Path, udid: &str) -> Result<()> {
    let mut session = session(socket, udid)?;
    let mut body = Dictionary::new();
    body.insert("Label".into(), "orchard-installer".into());
    body.insert("Request".into(), "EnterRecovery".into());
    match request(&mut session, body) {
        Ok(reply) => match reply.get("Error").and_then(Value::as_string) {
            Some(error) => Err(Error::new(Code::Refused, format!("the device did not restart into recovery mode ({error})"))),
            None => Ok(()),
        },
        // Gone before it answered: the restart.
        Err(e) if e.code == Code::Io => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    /// lockdown on one end of a socket pair: answers the model, keeps the ECID.
    fn fake(mut device: UnixStream) {
        std::thread::spawn(move || {
            let read = |s: &mut UnixStream| -> Option<Dictionary> {
                let mut len = [0u8; 4];
                s.read_exact(&mut len).ok()?;
                let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
                s.read_exact(&mut body).ok()?;
                Value::from_reader(std::io::Cursor::new(body)).ok()?.into_dictionary()
            };
            let write = |s: &mut UnixStream, d: Dictionary| {
                let mut xml = Vec::new();
                Value::Dictionary(d).to_writer_xml(&mut xml).unwrap();
                s.write_all(&(xml.len() as u32).to_be_bytes()).unwrap();
                s.write_all(&xml).unwrap();
            };
            while let Some(m) = read(&mut device) {
                let mut reply = Dictionary::new();
                match (m.get("Request").and_then(Value::as_string), m.get("Key").and_then(Value::as_string)) {
                    (Some("QueryType"), _) => drop(reply.insert("Type".into(), "com.apple.mobile.lockdown".into())),
                    (Some("GetValue"), Some("ProductType")) => drop(reply.insert("Value".into(), "iPad7,5".into())),
                    (Some("GetValue"), Some("PasswordProtected")) => drop(reply.insert("Value".into(), true.into())),
                    _ => drop(reply.insert("Error".into(), "GetProhibited".into())),
                }
                write(&mut device, reply);
            }
        });
    }

    #[test]
    fn values_the_device_keeps_come_back_as_none() {
        let (mut host, device) = UnixStream::pair().unwrap();
        fake(device);
        let mut query = Dictionary::new();
        query.insert("Request".into(), "QueryType".into());
        assert_eq!(request(&mut host, query).unwrap().get("Type").and_then(Value::as_string), Some("com.apple.mobile.lockdown"));
        assert_eq!(get(&mut host, "ProductType").unwrap().and_then(|v| v.as_string().map(str::to_owned)).as_deref(), Some("iPad7,5"));
        assert_eq!(get(&mut host, "PasswordProtected").unwrap().and_then(|v| v.as_boolean()), Some(true));
        assert!(get(&mut host, "UniqueChipID").unwrap().is_none());
    }
}
