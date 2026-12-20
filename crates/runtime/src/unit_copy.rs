//! Copies the phone's own firmware files (a recipe's `unit` section) from
//! its iOS volumes over the install system's `Read` request, before the plan
//! changes anything: the APFS reader runs here, on raw blocks of the phone's
//! APFS partitions, which the install system reads and sends unchanged.
use orchard_boards::data::apfs::Container;
use orchard_boards::install_plan::Layout;
use orchard_boards::unit_firmware::{self, Unit};
use orchard_cache::source::Source;
use orchard_cache::{Code, Error, Result};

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

/// The unit outputs, made from the files of the first APFS partition that
/// holds every one of them. The error names why each partition didn't.
pub fn copy(layout: &Layout, unit: &Unit, read: &mut ReadBlocks<'_>) -> Result<Vec<(String, Vec<u8>)>> {
    let mut why = Vec::new();
    for p in layout.partitions.iter().filter(|p| p.fs.as_deref() == Some("apfs")) {
        let source = Partition { number: p.number, size: p.blocks * layout.disk.sector, read: &mut *read };
        let found = Container::open(source).and_then(|mut container| {
            let inputs = unit_firmware::read_inputs(unit, &mut container)?;
            unit_firmware::build(unit, &inputs)
        });
        match found {
            Ok(files) => return Ok(files),
            Err(e) => why.push(format!("partition {}: {e}", p.number)),
        }
    }
    if why.is_empty() {
        return Err(Error::new(Code::NotFound, "the disk has no APFS partition"));
    }
    Err(Error::new(Code::NotFound, why.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let error = copy(&layout, &unit(), &mut |number, offset, bytes| {
            asked.push((number, offset, bytes));
            Ok(vec![0; bytes])
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("partition 1"), "{error}");
        assert!(!asked.is_empty() && asked.iter().all(|&(n, _, b)| n == 1 && b <= orchard_usb::install::READ_MAX));
    }

    #[test]
    fn a_disk_without_apfs_or_a_failing_read_is_an_error() {
        let none = layout(json!([part(2, Some("ext4"))]));
        assert!(copy(&none, &unit(), &mut |_, _, b| Ok(vec![0; b])).is_err());
        let apfs = layout(json!([part(1, Some("apfs"))]));
        let error = copy(&apfs, &unit(), &mut |_, _, _| Err(Error::new(Code::Io, "cable"))).unwrap_err();
        assert!(error.to_string().contains("cable"));
        let short = copy(&apfs, &unit(), &mut |_, _, _| Ok(vec![0; 3])).unwrap_err();
        assert!(short.to_string().contains("another length"));
    }
}
