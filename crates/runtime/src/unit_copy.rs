//! Copies the phone's own firmware files (a recipe's `unit` section) from
//! its iOS volumes over the install system's `Read` request, before the plan
//! changes anything: the APFS and HFS+ readers run here, on raw blocks of the
//! phone's partitions, which the install system reads and sends unchanged.
use orchard_boards::data::apfs::{Container, DirEntry, EntryKind};
use orchard_boards::install_plan::Layout;
use orchard_boards::unit_firmware::{self, Unit, Volumes};
use orchard_cache::source::Source;
use orchard_cache::{Code, Error, Result};
use orchard_formats::hfs;

/// Reads `bytes` bytes at `offset` of partition `number`, at most
/// `orchard_usb::install::READ_MAX` at a time.
pub type ReadBlocks<'a> = dyn FnMut(u64, u64, usize) -> Result<Vec<u8>> + 'a;

/// One partition of the phone's disk as a source of bytes.
struct Partition<'a, 'b> {
    number: u64,
    size: u64,
    read: &'a mut ReadBlocks<'b>,
}

impl Source for Partition<'_, '_> {
    fn size(&self) -> u64 {
        self.size
    }

    fn fetch(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let want = (len - out.len()).min(orchard_usb::install::READ_MAX);
            let part = (self.read)(self.number, offset + out.len() as u64, want)?;
            if part.len() != want {
                return Err(Error::new(Code::Io, "the install system read another length"));
            }
            out.extend(part);
        }
        Ok(out)
    }
}

impl hfs::Disk for Partition<'_, '_> {
    fn size(&self) -> u64 {
        self.size
    }

    fn read(&mut self, offset: u64, len: usize) -> orchard_formats::Result<Vec<u8>> {
        self.fetch(offset, len).map_err(|e| {
            orchard_cache::note!("unit copy: partition {}: {e}", self.number);
            orchard_formats::Error("the install system did not read the partition")
        })
    }
}

/// An iOS before APFS: each partition is one HFS+ volume, and a recipe names
/// it by the partition's name (`System`).
struct HfsVolume<'a, 'b> {
    name: &'a str,
    volume: hfs::Volume<Partition<'a, 'b>>,
}

impl HfsVolume<'_, '_> {
    fn named(&self, volume: &str) -> Result<()> {
        if volume == self.name {
            return Ok(());
        }
        Err(Error::new(Code::NotFound, format!("{} is not the volume {volume}", self.name)))
    }
}

impl Volumes for HfsVolume<'_, '_> {
    fn list(&mut self, volume: &str, path: &str) -> Result<Vec<DirEntry>> {
        self.named(volume)?;
        let kind = |listed| match listed {
            hfs::Listed::Folder => EntryKind::Directory,
            hfs::Listed::File => EntryKind::File,
            hfs::Listed::Symlink => EntryKind::Symlink,
        };
        Ok(self.volume.list(path)?.into_iter().map(|(name, listed)| DirEntry { name, inode: 0, kind: kind(listed) }).collect())
    }

    fn read(&mut self, volume: &str, path: &str, limit: u64) -> Result<Vec<u8>> {
        self.named(volume)?;
        if self.volume.file_size(path)? > limit {
            return Err(Error::new(Code::TooLarge, format!("{path} is larger than {limit} bytes")));
        }
        Ok(self.volume.read(path)?)
    }
}

/// What was copied from iOS, and what was not.
#[derive(Debug, Default)]
pub struct Copied {
    pub files: Vec<(String, Vec<u8>)>,
    /// (directory, why each partition doesn't have its files)
    pub missing: Vec<(String, String)>,
}

/// The unit outputs: each directory's made from the files of the first APFS
/// partition that holds every one of them, or of the HFS+ partition its inputs
/// name, or left out as a whole.
pub fn copy(layout: &Layout, unit: &Unit, read: &mut ReadBlocks<'_>) -> Result<Copied> {
    let mut copied = Copied::default();
    let mut wanted: Vec<(String, Unit, Vec<String>)> =
        unit.groups().into_iter().map(|(dir, group)| (dir, group, Vec::new())).collect();
    let mut any = false;
    for p in layout.partitions.iter().filter(|p| p.fs.as_deref() == Some("apfs")) {
        any = true;
        if wanted.is_empty() {
            break;
        }
        let source = Partition { number: p.number, size: p.blocks * layout.disk.sector, read: &mut *read };
        let mut container = match Container::open(source) {
            Ok(container) => container,
            Err(e) => {
                for (_, _, why) in &mut wanted {
                    why.push(format!("partition {}: {e}", p.number));
                }
                continue;
            }
        };
        for (dir, group, mut why) in std::mem::take(&mut wanted) {
            let made = unit_firmware::read_inputs(&group, &mut container)
                .and_then(|inputs| unit_firmware::build(&group, &inputs));
            match made {
                Ok(files) => copied.files.extend(files),
                Err(e) => {
                    why.push(format!("partition {}: {e}", p.number));
                    wanted.push((dir, group, why));
                }
            }
        }
    }
    for p in layout.partitions.iter().filter(|p| p.fs.as_deref() != Some("apfs")) {
        for (dir, group, mut why) in std::mem::take(&mut wanted) {
            if !group.inputs.values().any(|input| input.volume == p.name) {
                wanted.push((dir, group, why));
                continue;
            }
            any = true;
            let source = Partition { number: p.number, size: p.blocks * layout.disk.sector, read: &mut *read };
            let made = hfs::Volume::open(source, 0)
                .map_err(Error::from)
                .and_then(|volume| unit_firmware::read_inputs(&group, &mut HfsVolume { name: &p.name, volume }))
                .and_then(|inputs| unit_firmware::build(&group, &inputs));
            match made {
                Ok(files) => copied.files.extend(files),
                Err(e) => {
                    why.push(format!("partition {}: {e}", p.number));
                    wanted.push((dir, group, why));
                }
            }
        }
    }
    if !any {
        return Err(Error::new(Code::NotFound, "the disk has no APFS partition, and none these files are on"));
    }
    copied.missing = wanted.into_iter().map(|(dir, _, why)| (dir, why.join("; "))).collect();
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_formats::hfs_write;
    use serde_json::json;

    fn layout(partitions: serde_json::Value) -> Layout {
        Layout::from_inspect(&json!({
            "disk": {"path": "/dev/nvme0n1", "sector": 4096, "first": 6, "last": 1000, "bytes": 4_096_000, "table_sha256": "00"},
            "partitions": partitions,
            "free": []
        }))
        .unwrap()
    }

    fn unit() -> Unit {
        unit_firmware::parse(
            r#"{"unit": {"inputs": {"t": {"volume": "Preboot", "active": true, "path": "t"}},
                "outputs": [{"destination": "lib/firmware/t", "steps": [{"step": "copy@1", "input": "t"}]}]}}"#,
        )
        .unwrap()
        .unwrap()
    }

    fn part(number: u64, fs: Option<&str>) -> serde_json::Value {
        json!({"number": number, "start": 6 + number * 100, "blocks": 100, "name": "p", "type": "00000000-0000-0000-0000-000000000000",
               "partuuid": format!("00000000-0000-0000-0000-00000000000{number}"), "fs": fs})
    }

    #[test]
    fn reads_only_apfs_partitions_in_pieces_the_receiver_takes() {
        let mut asked = Vec::new();
        let layout = layout(json!([part(1, Some("apfs")), part(2, Some("ext4")), part(3, None)]));
        let copied = copy(&layout, &unit(), &mut |number, offset, bytes| {
            asked.push((number, offset, bytes));
            Ok(vec![0; bytes])
        })
        .unwrap();
        assert!(copied.files.is_empty());
        let [(dir, why)] = copied.missing.as_slice() else { panic!("{:?}", copied.missing) };
        assert_eq!(dir, "lib/firmware");
        assert!(why.contains("partition 1"), "{why}");
        assert!(!asked.is_empty() && asked.iter().all(|&(n, _, b)| n == 1 && b <= orchard_usb::install::READ_MAX));
    }

    /// An iOS before APFS: System is HFS+, found by its partition's name.
    #[test]
    fn copies_from_the_hfs_partition_the_recipe_names() {
        let meta = |mode| hfs::Meta { mode, ..hfs::Meta::default() };
        let folder = |path: &str| hfs::Entry { path: path.into(), meta: meta(0o40755), kind: hfs::Kind::Folder };
        let entries = [
            folder("/"),
            folder("/fw"),
            hfs::Entry { path: "/fw/rpm.mbn".into(), meta: meta(0o100644), kind: hfs::Kind::File(b"modem".to_vec()) },
        ];
        let options = hfs_write::Options { name: "Test".into(), block_size: 4096, created: 1, modified: 2, finder: [0; 32], min_size: 0, slack: 0 };
        let image = hfs_write::write(&entries, &options).unwrap();
        let unit = unit_firmware::parse(
            r#"{"unit": {"inputs": {"r": {"volume": "System", "path": "fw/rpm.mbn"}},
                "outputs": [{"destination": "lib/firmware/r", "steps": [{"step": "copy@1", "input": "r"}]}]}}"#,
        )
        .unwrap()
        .unwrap();
        let mut system = part(1, None);
        system["name"] = json!("System");
        system["blocks"] = json!(image.len().div_ceil(4096));
        let layout = layout(json!([system, part(2, None)]));
        let copied = copy(&layout, &unit, &mut |number, offset, bytes| {
            assert_eq!(number, 1);
            let mut out = image[offset as usize..].iter().copied().take(bytes).collect::<Vec<_>>();
            out.resize(bytes, 0);
            Ok(out)
        })
        .unwrap();
        assert_eq!(copied.files, [("lib/firmware/r".to_owned(), b"modem".to_vec())]);
        assert!(copied.missing.is_empty());
    }

    #[test]
    fn a_disk_without_apfs_or_a_failing_read_is_an_error() {
        let none = layout(json!([part(2, Some("ext4"))]));
        assert!(copy(&none, &unit(), &mut |_, _, b| Ok(vec![0; b])).is_err());
        let apfs = layout(json!([part(1, Some("apfs"))]));
        let cable = copy(&apfs, &unit(), &mut |_, _, _| Err(Error::new(Code::Io, "cable"))).unwrap();
        assert!(cable.files.is_empty() && cable.missing[0].1.contains("cable"));
        let short = copy(&apfs, &unit(), &mut |_, _, _| Ok(vec![0; 3])).unwrap();
        assert!(short.files.is_empty() && short.missing[0].1.contains("another length"));
    }
}
