//! Pair records and this computer's SystemBUID, kept in the user's own
//! files instead of usbmuxd's /var/lib/lockdown: `$XDG_DATA_HOME/orchard/
//! lockdown` (else `~/.local/share/orchard/lockdown`), one `<UDID>.plist`
//! per device and `SystemConfiguration.plist` for the BUID, the layout
//! usbmuxd uses. Only the user can read them (0700 directory, 0600 files):
//! a record holds the private keys the device trusts.
use plist::{Dictionary, Value};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub struct Store {
    dir: PathBuf,
}

/// The store's place for this user.
pub fn default_dir() -> Option<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
    Some(data.join("orchard/lockdown"))
}

/// Whether `id` can name a record file: a UDID's digits and dashes only.
fn valid(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what.to_owned())
}

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        Store { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The record of the device `id` as it is stored (an XML property list),
    /// under the UDID as given, in upper or in lower case.
    pub fn read(&self, id: &str) -> Option<Vec<u8>> {
        if !valid(id) {
            return None;
        }
        [id.to_owned(), id.to_ascii_uppercase(), id.to_ascii_lowercase()].iter().find_map(|n| std::fs::read(self.dir.join(format!("{n}.plist"))).ok())
    }

    /// Keeps `record` (a property list dictionary, any encoding) for `id`.
    pub fn save(&self, id: &str, record: &[u8]) -> io::Result<()> {
        if !valid(id) {
            return Err(bad("not a device id"));
        }
        let dict = Value::from_reader(io::Cursor::new(record)).ok().and_then(Value::into_dictionary).ok_or_else(|| bad("not a pair record"))?;
        self.write(&format!("{id}.plist"), &dict)
    }

    pub fn delete(&self, id: &str) -> io::Result<()> {
        if !valid(id) {
            return Err(bad("not a device id"));
        }
        for n in [id.to_owned(), id.to_ascii_uppercase(), id.to_ascii_lowercase()] {
            match std::fs::remove_file(self.dir.join(format!("{n}.plist"))) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    /// This computer's SystemBUID, made once: what lockdown knows the host
    /// by, in every pair record.
    pub fn buid(&self) -> io::Result<String> {
        let path = self.dir.join("SystemConfiguration.plist");
        if let Some(b) = Value::from_file(&path).ok().and_then(Value::into_dictionary).and_then(|d| d.get("SystemBUID")?.as_string().map(str::to_owned)) {
            return Ok(b);
        }
        let buid = uuid()?;
        let mut d = Dictionary::new();
        d.insert("SystemBUID".into(), buid.clone().into());
        self.write("SystemConfiguration.plist", &d)?;
        Ok(buid)
    }

    fn write(&self, name: &str, dict: &Dictionary) -> io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))?;
        let mut xml = Vec::new();
        Value::Dictionary(dict.clone()).to_writer_xml(&mut xml).map_err(io::Error::other)?;
        let tmp = self.dir.join(format!(".{name}.{}", std::process::id()));
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(&xml)?;
        f.sync_all()?;
        std::fs::rename(&tmp, self.dir.join(name))
    }
}

/// A random UUID (version 4), upper case, as usbmuxd writes BUIDs.
pub fn uuid() -> io::Result<String> {
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02X}")).collect();
    Ok(format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_are_kept_privately_by_udid() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("lockdown"));
        assert_eq!(store.read("00008020-001234560A12802E"), None);
        let mut d = Dictionary::new();
        d.insert("HostID".into(), "H".into());
        let mut bin = Vec::new();
        Value::Dictionary(d).to_writer_binary(&mut bin).unwrap();
        store.save("00008020-001234560A12802E", &bin).unwrap();
        let back = Value::from_reader(io::Cursor::new(store.read("00008020-001234560a12802e").unwrap())).unwrap();
        assert_eq!(back.as_dictionary().unwrap().get("HostID").and_then(Value::as_string), Some("H"));
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(store.dir()), 0o700);
        assert_eq!(mode(&store.dir().join("00008020-001234560A12802E.plist")), 0o600);
        assert!(store.save("../evil", &bin).is_err());
        assert!(store.save("abc", b"not a plist").is_err());
        store.delete("00008020-001234560A12802E").unwrap();
        assert_eq!(store.read("00008020-001234560A12802E"), None);
    }

    #[test]
    fn the_buid_is_made_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().to_owned());
        let first = store.buid().unwrap();
        assert_eq!(first.len(), 36);
        assert_eq!(first, first.to_ascii_uppercase());
        assert_eq!(store.buid().unwrap(), first);
    }
}
