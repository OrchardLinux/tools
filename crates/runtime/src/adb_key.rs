//! This computer's Android debugging key, the one `adb` uses
//! (`~/.android/adbkey`), as Android's `adb_keys` has it. Made here, as adb
//! would, where adb has not run yet. Only the public half goes to the device.
use orchard_cache::{Code, Error, Result};
use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use rsa::traits::PublicKeyParts;
use rsa::{BigUint, RsaPrivateKey, RsaPublicKey};
use std::path::{Path, PathBuf};

const BYTES: usize = 256;

pub fn here() -> Result<String> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    of(&home.ok_or_else(|| Error::new(Code::NotFound, "no home directory"))?.join(".android"))
}

fn of(dir: &Path) -> Result<String> {
    let path = dir.join("adbkey");
    let bad = |e: &dyn std::fmt::Display| Error::new(Code::Format, format!("this computer's debugging key {}: {e}", path.display()));
    let key = match std::fs::read_to_string(&path) {
        Ok(pem) => RsaPrivateKey::from_pkcs8_pem(&pem).map_err(|e| bad(&e))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let key = RsaPrivateKey::new(&mut rsa::rand_core::OsRng, BYTES * 8).map_err(|e| bad(&e))?;
            let pem = key.to_pkcs8_pem(LineEnding::LF).map_err(|e| bad(&e))?;
            std::fs::create_dir_all(dir)?;
            // Readable by the user alone from the start, never over another's.
            use std::io::Write;
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            file.write_all(pem.as_bytes())?;
            file.persist_noclobber(&path).map_err(|e| Error::from(e.error))?;
            key
        }
        Err(e) => return Err(e.into()),
    };
    public(&key.to_public_key()).ok_or_else(|| bad(&"not a 2048-bit key"))
}

/// Android's RSAPublicKey: the length in words, -1/n mod 2^32, n, 2^4096 mod
/// n and the exponent, all little-endian, in Base64.
fn public(key: &RsaPublicKey) -> Option<String> {
    let n = key.n();
    if n.bits() != BYTES * 8 {
        return None;
    }
    let number = |v: &BigUint| {
        let mut bytes = v.to_bytes_le();
        bytes.resize(BYTES, 0);
        bytes
    };
    let modulus = number(n);
    let low = u32::from_le_bytes(modulus[..4].try_into().ok()?);
    // Newton's method: each round doubles the bits that are right.
    let inverse = (0..5).fold(1u32, |x, _| x.wrapping_mul(2u32.wrapping_sub(low.wrapping_mul(x))));
    let mut out = ((BYTES / 4) as u32).to_le_bytes().to_vec();
    out.extend(inverse.wrapping_neg().to_le_bytes());
    out.extend(&modulus);
    out.extend(number(&((BigUint::from(1u8) << (BYTES * 16)) % n)));
    let mut exponent = key.e().to_bytes_le();
    exponent.resize(4, 0);
    out.extend(exponent);
    Some(base64(&out))
}

fn base64(bytes: &[u8]) -> String {
    const SET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for part in bytes.chunks(3) {
        let v = part.iter().fold(0u32, |v, b| v << 8 | u32::from(*b)) << (8 * (3 - part.len()));
        for i in 0..4 {
            out.push(if i <= part.len() { SET[(v >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_made_once_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let android = dir.path().join(".android");
        let first = of(&android).unwrap();
        assert_eq!(first.len(), 700);
        assert_eq!(of(&android).unwrap(), first);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(android.join("adbkey")).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    /// Against adb itself: `adb keygen FILE` makes FILE and FILE.pub.
    #[test]
    #[ignore = "needs adb"]
    fn the_same_as_adb_writes() {
        let dir = tempfile::tempdir().unwrap();
        assert!(std::process::Command::new("adb").arg("keygen").arg(dir.path().join("adbkey")).status().unwrap().success());
        let theirs = std::fs::read_to_string(dir.path().join("adbkey.pub")).unwrap();
        assert_eq!(theirs.split(' ').next().unwrap().trim(), of(dir.path()).unwrap());
    }
}
