//! The certificates of a pair record: what this computer gives a device
//! running iOS when the user taps Trust (lockdown's `Pair` request), and
//! keeps to start sessions with it later. usbmuxd's preflight makes them
//! on Linux; without usbmuxd orchard makes them itself.
//!
//! As libimobiledevice's pair records have them (and devices take):
//! - a root certificate, self-signed, a CA (basicConstraints CA:TRUE);
//! - the host's certificate, signed by the root;
//! - the device's certificate, for the public key the device gives
//!   (`DevicePublicKey`, PKCS#1 PEM), signed by the root;
//! - RSA 2048 keys, SHA-256 signatures, ten years of validity, empty
//!   subject and issuer names; the certificates and private keys as PEM.
//!
//! The DER is written here: three fixed-shape certificates don't need an
//! X.509 library. RSA keys come from the `rsa` crate: ring, which the TLS
//! uses, can't make RSA keys.
use orchard_cache::{Code, Error, Result};
use plist::{Dictionary, Value};
use rsa::pkcs1::{DecodeRsaPublicKey, EncodeRsaPrivateKey};
use rsa::pkcs8::EncodePublicKey;
use rsa::signature::{SignatureEncoding, Signer};
use rsa::{RsaPrivateKey, RsaPublicKey};
use sha2::{Digest, Sha256};

/// The key size of the root's and the host's keys.
pub const BITS: usize = 2048;

fn fail(what: impl Into<String>) -> Error {
    Error::new(Code::Network, what.into())
}

mod der {
    pub fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let n = content.len();
        if n < 0x80 {
            out.push(n as u8);
        } else {
            let bytes: Vec<u8> = n.to_be_bytes().into_iter().skip_while(|b| *b == 0).collect();
            out.push(0x80 | bytes.len() as u8);
            out.extend(bytes);
        }
        out.extend(content);
        out
    }
    pub fn seq(parts: &[&[u8]]) -> Vec<u8> {
        tlv(0x30, &parts.concat())
    }
    /// A small non-negative INTEGER.
    pub fn int(n: u64) -> Vec<u8> {
        let mut bytes: Vec<u8> = n.to_be_bytes().into_iter().skip_while(|b| *b == 0).collect();
        if bytes.first().is_none_or(|b| b & 0x80 != 0) {
            bytes.insert(0, 0);
        }
        tlv(0x02, &bytes)
    }
    pub fn bits(content: &[u8]) -> Vec<u8> {
        tlv(0x03, &[&[0u8][..], content].concat())
    }
    pub fn octets(content: &[u8]) -> Vec<u8> {
        tlv(0x04, content)
    }
    pub fn explicit(n: u8, content: &[u8]) -> Vec<u8> {
        tlv(0xa0 | n, content)
    }
    /// UTCTime until 2049, GeneralizedTime from 2050 (RFC 5280 4.1.2.5).
    pub fn time(unix: u64) -> Vec<u8> {
        let days = (unix / 86_400) as i64;
        let secs = unix % 86_400;
        // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        let rest = format!("{month:02}{day:02}{:02}{:02}{:02}Z", secs / 3600, secs / 60 % 60, secs % 60);
        if year < 2050 {
            tlv(0x17, format!("{:02}{rest}", year % 100).as_bytes())
        } else {
            tlv(0x18, format!("{year:04}{rest}").as_bytes())
        }
    }
}

/// sha256WithRSAEncryption, with its NULL parameters.
const SHA256_RSA: &[u8] = &[0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b, 0x05, 0x00];
const BASIC_CONSTRAINTS: &[u8] = &[0x06, 0x03, 0x55, 0x1d, 0x13];
const KEY_USAGE: &[u8] = &[0x06, 0x03, 0x55, 0x1d, 0x0f];
const SUBJECT_KEY_ID: &[u8] = &[0x06, 0x03, 0x55, 0x1d, 0x0e];
const TRUE: &[u8] = &[0x01, 0x01, 0xff];
const TEN_YEARS: u64 = 10 * 365 * 86_400;

fn extension(oid: &[u8], critical: bool, value: &[u8]) -> Vec<u8> {
    der::seq(&[oid, if critical { TRUE } else { &[] }, &der::octets(value)])
}

/// A certificate for `spki` (a DER SubjectPublicKeyInfo), signed by `signer`.
fn certificate(serial: u64, spki: &[u8], ca: bool, signer: &RsaPrivateKey, now: u64) -> Result<Vec<u8>> {
    let name = der::seq(&[]);
    let validity = der::seq(&[&der::time(now), &der::time(now + TEN_YEARS)]);
    // The key's id: the first 160 bits of SHA-256 over the whole
    // SubjectPublicKeyInfo (RFC 7093, method 4's spirit).
    let key_id = der::octets(&Sha256::digest(spki)[..20]);
    let mut extensions = vec![extension(BASIC_CONSTRAINTS, true, &der::seq(if ca { &[TRUE] } else { &[] }))];
    if !ca {
        // digitalSignature and keyEncipherment.
        extensions.push(extension(KEY_USAGE, true, &[0x03, 0x02, 0x05, 0xa0]));
    }
    extensions.push(extension(SUBJECT_KEY_ID, false, &key_id));
    let extensions: Vec<&[u8]> = extensions.iter().map(Vec::as_slice).collect();
    let tbs = der::seq(&[
        &der::explicit(0, &der::int(2)),
        &der::int(serial),
        SHA256_RSA,
        &name,
        &validity,
        &name,
        spki,
        &der::explicit(3, &der::seq(&extensions)),
    ]);
    let key = rsa::pkcs1v15::SigningKey::<Sha256>::new(signer.clone());
    let signature = key.try_sign(&tbs).map_err(|e| fail(format!("signing a pair record certificate: {e}")))?;
    Ok(der::seq(&[&tbs, SHA256_RSA, &der::bits(&signature.to_vec())]))
}

fn base64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= c.len() { A[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

fn pem(label: &str, der: &[u8]) -> Vec<u8> {
    let body = base64(der);
    let lines: Vec<&str> = body.as_bytes().chunks(64).map(|l| std::str::from_utf8(l).unwrap()).collect();
    format!("-----BEGIN {label}-----\n{}\n-----END {label}-----\n", lines.join("\n")).into_bytes()
}

fn key(bits: usize) -> Result<RsaPrivateKey> {
    RsaPrivateKey::new(&mut rsa::rand_core::OsRng, bits).map_err(|e| fail(format!("making a key: {e}")))
}

fn private_pem(key: &RsaPrivateKey) -> Result<Vec<u8>> {
    Ok(key.to_pkcs1_pem(rsa::pkcs1::LineEnding::LF).map_err(|e| fail(e.to_string()))?.as_bytes().to_vec())
}

fn spki(key: &RsaPublicKey) -> Result<Vec<u8>> {
    Ok(key.to_public_key_der().map_err(|e| fail(e.to_string()))?.as_bytes().to_vec())
}

/// A whole pair record for the device whose public key is
/// `device_public_key` (its `DevicePublicKey`, PEM): the keys under the
/// names lockdown and usbmuxd use. EscrowBag and WiFiMACAddress join it
/// once the device accepted.
pub fn record(device_public_key: &[u8], system_buid: &str, host_id: &str, bits: usize) -> Result<Dictionary> {
    let text = std::str::from_utf8(device_public_key).map_err(|_| fail("the device's public key is not PEM"))?;
    let device = RsaPublicKey::from_pkcs1_pem(text.trim()).map_err(|e| fail(format!("the device's public key can't be read: {e}")))?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let root = key(bits)?;
    let host = key(bits)?;
    let root_cert = certificate(1, &spki(&root.to_public_key())?, true, &root, now)?;
    let host_cert = certificate(2, &spki(&host.to_public_key())?, false, &root, now)?;
    let device_cert = certificate(3, &spki(&device)?, false, &root, now)?;
    let mut d = Dictionary::new();
    d.insert("DeviceCertificate".into(), Value::Data(pem("CERTIFICATE", &device_cert)));
    d.insert("HostCertificate".into(), Value::Data(pem("CERTIFICATE", &host_cert)));
    d.insert("RootCertificate".into(), Value::Data(pem("CERTIFICATE", &root_cert)));
    d.insert("HostPrivateKey".into(), Value::Data(private_pem(&host)?));
    d.insert("RootPrivateKey".into(), Value::Data(private_pem(&root)?));
    d.insert("HostID".into(), host_id.into());
    d.insert("SystemBUID".into(), system_buid.into());
    Ok(d)
}

/// What the Pair request sends of a record: the certificates and ids,
/// never the private keys.
pub fn for_device(record: &Dictionary) -> Dictionary {
    let mut d = Dictionary::new();
    for k in ["DeviceCertificate", "HostCertificate", "RootCertificate", "HostID", "SystemBUID"] {
        if let Some(v) = record.get(k) {
            d.insert(k.into(), v.clone());
        }
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::pkcs1::EncodeRsaPublicKey;
    use rsa::signature::Verifier;

    #[test]
    fn base64_and_der_basics() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(der::int(0), [2, 1, 0]);
        assert_eq!(der::int(128), [2, 2, 0, 128]);
        assert_eq!(der::tlv(4, &[0; 200])[..3], [4, 0x81, 200]);
        assert_eq!(der::tlv(4, &[0; 300])[..4], [4, 0x82, 1, 44]);
        assert_eq!(der::time(0), der::tlv(0x17, b"700101000000Z"));
        assert_eq!(der::time(1_766_016_000), der::tlv(0x17, b"251218000000Z"));
        assert_eq!(der::time(2_524_608_000), der::tlv(0x18, b"20500101000000Z"));
    }

    /// The record's certificates parse as X.509 with webpki (strict DER),
    /// the root as a trust anchor; each is signed by the root, and the
    /// device's carries the device's own key. Small keys: making 2048-bit
    /// ones takes long in a debug build.
    #[test]
    fn a_record_carries_certificates_signed_by_its_root() {
        let device_key = key(1024).unwrap();
        let device_pem = device_key.to_public_key().to_pkcs1_pem(rsa::pkcs1::LineEnding::LF).unwrap();
        let r = record(device_pem.as_bytes(), "BUID", "HOST", 1024).unwrap();
        use rustls::pki_types::pem::PemObject;
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};
        let cert = |k: &str| CertificateDer::from_pem_slice(r.get(k).and_then(Value::as_data).unwrap()).unwrap().as_ref().to_vec();
        let root_key = rsa::RsaPrivateKey::from_pkcs1_pem(std::str::from_utf8(r.get("RootPrivateKey").and_then(Value::as_data).unwrap()).unwrap()).unwrap();
        assert!(PrivateKeyDer::from_pem_slice(r.get("HostPrivateKey").and_then(Value::as_data).unwrap()).is_ok());
        let verify = rsa::pkcs1v15::VerifyingKey::<Sha256>::new(root_key.to_public_key());
        let root = CertificateDer::from(cert("RootCertificate"));
        webpki::anchor_from_trusted_cert(&root).unwrap();
        for name in ["HostCertificate", "DeviceCertificate"] {
            let c = CertificateDer::from(cert(name));
            webpki::EndEntityCert::try_from(&c).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        for name in ["RootCertificate", "HostCertificate", "DeviceCertificate"] {
            let c = cert(name);
            // Certificate ::= SEQUENCE { tbs, algorithm, BIT STRING signature }
            let (tbs, rest) = split(&c[header(&c)..]);
            let (alg, sig) = split(rest);
            assert_eq!(alg, SHA256_RSA, "{name}");
            let sig = &sig[header(sig) + 1..];
            verify.verify(tbs, &rsa::pkcs1v15::Signature::try_from(sig).unwrap()).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        let device_spki = spki(&device_key.to_public_key()).unwrap();
        assert!(cert("DeviceCertificate").windows(device_spki.len()).any(|w| w == device_spki), "the device's own key");
        assert_eq!(r.get("HostID").and_then(Value::as_string), Some("HOST"));
        let sent = for_device(&r);
        assert!(sent.get("HostPrivateKey").is_none() && sent.get("RootPrivateKey").is_none());
        assert_eq!(sent.len(), 5);
        assert!(record(b"nonsense", "B", "H", 1024).is_err());
    }

    use rsa::pkcs1::DecodeRsaPrivateKey;

    /// The length of a DER element's header.
    fn header(d: &[u8]) -> usize {
        if d[1] & 0x80 == 0 {
            2
        } else {
            2 + (d[1] & 0x7f) as usize
        }
    }

    /// The first element of `d` and what follows it.
    fn split(d: &[u8]) -> (&[u8], &[u8]) {
        let h = header(d);
        let len = if d[1] & 0x80 == 0 { d[1] as usize } else { d[2..h].iter().fold(0usize, |n, b| n << 8 | *b as usize) };
        d.split_at(h + len)
    }
}
