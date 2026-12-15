//! The HFS+ volume of an old firmware's system image, read through a
//! source: only what holds the files read is fetched. The 32-bit boards'
//! restore images have one; newer ones are APFS ([`super::apfs`]).
use orchard_cache::source::Source;
use orchard_cache::{Code, Error, Result};
use orchard_formats::apfs::{DirEntry, EntryKind};
use orchard_formats::hfs::{self, Listed};
use std::cell::RefCell;
use std::rc::Rc;

/// The source as the HFS+ reader sees it. That reader's errors are plain
/// words, so why a read failed (the network, say) is kept here for the
/// caller.
struct Disk<S> {
    source: S,
    failed: Rc<RefCell<Option<Error>>>,
}

impl<S: Source> hfs::Disk for Disk<S> {
    fn size(&self) -> u64 {
        self.source.size()
    }

    fn read(&mut self, offset: u64, len: usize) -> orchard_formats::Result<Vec<u8>> {
        self.source.read_at(offset, len).map_err(|e| {
            *self.failed.borrow_mut() = Some(e);
            orchard_formats::Error("could not read the disk image")
        })
    }
}

pub struct Volume<S> {
    volume: hfs::Volume<Disk<S>>,
    failed: Rc<RefCell<Option<Error>>>,
}

/// The reader's result, or the read error behind it.
fn checked<T>(failed: &RefCell<Option<Error>>, result: orchard_formats::Result<T>) -> Result<T> {
    match (result, failed.borrow_mut().take()) {
        (Err(_), Some(cause)) => Err(cause),
        (result, _) => Ok(result?),
    }
}

impl<S: Source> Volume<S> {
    /// Opens the volume that starts `base` bytes into `source`.
    pub fn open(source: S, base: u64) -> Result<Volume<S>> {
        let failed = Rc::new(RefCell::new(None));
        let disk = Disk {
            source,
            failed: failed.clone(),
        };
        let volume = checked(&failed, hfs::Volume::open(disk, base))?;
        Ok(Volume { volume, failed })
    }

    /// A whole file, decompressed if the filesystem compressed it, refusing
    /// files larger than `limit`.
    pub fn read(&mut self, path: &str, limit: u64) -> Result<Vec<u8>> {
        if checked(&self.failed, self.volume.file_size(path))? > limit {
            return Err(Error::new(
                Code::TooLarge,
                format!("larger than {limit} bytes"),
            ));
        }
        checked(&self.failed, self.volume.read(path))
    }

    /// Part of a file: only the blocks holding it are fetched.
    pub fn read_range(&mut self, path: &str, offset: u64, bytes: u64) -> Result<Vec<u8>> {
        let file = checked(&self.failed, self.volume.file(path))?;
        checked(&self.failed, self.volume.read_file(&file, offset, bytes))
    }

    pub fn list(&mut self, path: &str) -> Result<Vec<DirEntry>> {
        let entries = checked(&self.failed, self.volume.list(path))?;
        Ok(entries
            .into_iter()
            .map(|(name, kind)| DirEntry {
                name,
                inode: 0,
                kind: match kind {
                    Listed::Folder => EntryKind::Directory,
                    Listed::File => EntryKind::File,
                    Listed::Symlink => EntryKind::Symlink,
                },
            })
            .collect())
    }

    /// Files of the volume, each a source that reads only what holds the
    /// parts read from it.
    pub fn open_files(mut self, paths: &[&str]) -> Result<Vec<OpenFile<S>>> {
        let files = paths
            .iter()
            .map(|path| checked(&self.failed, self.volume.file(path)))
            .collect::<Result<Vec<_>>>()?;
        let volume = Rc::new(RefCell::new(self));
        Ok(files
            .into_iter()
            .map(|file| OpenFile {
                volume: volume.clone(),
                file,
            })
            .collect())
    }
}

/// A file of a volume that several such files share, read as a source of
/// its own: see [`Volume::open_files`].
pub struct OpenFile<S> {
    volume: Rc<RefCell<Volume<S>>>,
    file: hfs::File,
}

impl<S: Source> Source for OpenFile<S> {
    fn size(&self) -> u64 {
        self.file.size()
    }

    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let mut volume = self.volume.borrow_mut();
        let volume = &mut *volume;
        checked(
            &volume.failed,
            volume.volume.read_file(&self.file, offset, len as u64),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_formats::hfs::{Entry, Kind, Meta};
    use orchard_formats::hfs_write::{write, Options};

    pub(crate) fn volume(files: &[(&str, &[u8])]) -> Vec<u8> {
        let meta = Meta {
            mode: 0o644,
            ..Meta::default()
        };
        let mut entries = vec![Entry {
            path: "/".into(),
            meta,
            kind: Kind::Folder,
        }];
        let mut folders = std::collections::BTreeSet::new();
        for (path, data) in files {
            let mut at = 0;
            while let Some(slash) = path[at + 1..].find('/') {
                at += slash + 1;
                folders.insert(path[..at].to_owned());
            }
            entries.push(Entry {
                path: (*path).into(),
                meta,
                kind: Kind::File(data.to_vec()),
            });
        }
        entries.extend(folders.into_iter().map(|path| Entry {
            path,
            meta,
            kind: Kind::Folder,
        }));
        let options = Options {
            name: "System".into(),
            block_size: 4096,
            created: 1,
            modified: 2,
            finder: [0; 32],
            min_size: 0,
            slack: 0,
        };
        write(&entries, &options).unwrap()
    }

    /// Fails every read past a limit, like a connection that went away.
    struct Failing(Vec<u8>, u64);

    impl Source for Failing {
        fn size(&self) -> u64 {
            self.0.len() as u64
        }
        fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
            if offset + len as u64 > self.1 {
                return Err(Error::new(Code::Network, "connection lost"));
            }
            self.0.fetch(offset, len)
        }
    }

    #[test]
    fn reads_lists_and_opens_files() {
        let big: Vec<u8> = (0..50_000u32).map(|i| (i % 253) as u8).collect();
        let disk = volume(&[("/usr/share/a.bin", b"firmware"), ("/usr/big", &big)]);
        let mut hfs = Volume::open(disk.clone(), 0).unwrap();
        assert_eq!(hfs.read("/usr/share/a.bin", 8).unwrap(), b"firmware");
        assert_eq!(
            hfs.read("/usr/share/a.bin", 7).unwrap_err().code,
            Code::TooLarge
        );
        assert_eq!(
            hfs.read_range("/usr/big", 40_000, 100).unwrap(),
            big[40_000..40_100]
        );
        let names: Vec<String> = hfs
            .list("/usr")
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names.len(), 2);
        assert!(names.contains(&"share".to_owned()) && names.contains(&"big".to_owned()));
        let mut files = hfs.open_files(&["/usr/big", "usr/share/a.bin"]).unwrap();
        assert_eq!(files[0].size(), 50_000);
        assert_eq!(files[0].read_at(49_990, 10).unwrap(), big[49_990..]);
        assert_eq!(files[1].read_at(4, 4).unwrap(), b"ware");
    }

    #[test]
    fn a_failed_read_keeps_its_cause() {
        let disk = volume(&[("/a", &[7; 20_000])]);
        // Nothing past the first blocks can be fetched: opening or the
        // first read fails, and says why.
        let e = match Volume::open(Failing(disk, 8192), 0) {
            Ok(mut hfs) => hfs.read("/a", 1 << 20).unwrap_err(),
            Err(e) => e,
        };
        assert_eq!(
            (e.code, e.message.as_str()),
            (Code::Network, "connection lost")
        );
    }
}
