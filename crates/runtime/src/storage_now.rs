//! What a device says of its storage while it runs a system of its own:
//! read only, before anything restarts. The install system reads the real
//! layout again, and only that one is ever written to.
use crate::install::flow_layout;
use crate::{lockdown, usbmux};
use orchard_boards::install_plan::Layout as Gpt;
use orchard_cache::{Code, Error, Result};
use orchard_device::select::Selector;
use orchard_flow::Layout;
use serde_json::{json, Value};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const GB: u64 = 1_000_000_000;
/// A gap smaller than this is alignment, no room.
const GAP: u64 = 1 << 20;
const APFS: &str = "7c3457ef-0000-11aa-aa11-00306543ecac";
/// What a running Linux is asked: its partitions, without root.
const LIST: &str = "lsblk -J -b -o NAME,TYPE,START,SIZE,PARTTYPE,PARTLABEL,PARTUUID,FSTYPE,LABEL,LOG-SEC";

/// The storage of the device at `device`, which runs our Linux and lets this
/// computer in.
pub fn of_linux(cache: &Path, device: &Selector) -> Result<Layout> {
    let argv = orchard_remote::connect(cache, &orchard_remote::Reach { device: device.clone(), ..Default::default() })?;
    let ssh = |e: std::io::Error| Error::new(Code::NotFound, e.to_string()).context("ssh");
    let mut child = Command::new(&argv[0]).args(&argv[1..]).arg(LIST).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(ssh)?;
    let until = Instant::now() + Duration::from_secs(10);
    while child.try_wait().map_err(ssh)?.is_none() {
        if Instant::now() > until {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::new(Code::Timeout, "the system didn't list its partitions"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let output = child.wait_with_output().map_err(ssh)?;
    if !output.status.success() {
        return Err(Error::new(Code::Unsupported, "the system can't list its partitions"));
    }
    from_lsblk(&output.stdout).ok_or_else(|| Error::new(Code::Format, "the system's list of partitions says too little"))
}

/// The storage as `lsblk` lists it: the disk with iOS's container. None
/// where the list lacks what the plan needs (a kind, a start).
fn from_lsblk(list: &[u8]) -> Option<Layout> {
    let list: Value = serde_json::from_slice(list).ok()?;
    // Older ones print numbers as text.
    let number = |v: &Value| v.as_u64().or_else(|| v.as_str()?.trim().parse().ok());
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let kind = |p: &Value| p["parttype"].as_str().unwrap_or_default().to_ascii_lowercase();
    let disk = list["blockdevices"].as_array()?.iter().find(|d| d["type"] == "disk" && d["children"].as_array().is_some_and(|c| c.iter().any(|p| kind(p) == APFS)))?;
    let (bytes, sector) = (number(&disk["size"])?, number(&disk["log-sec"]).filter(|s| *s > 0)?);
    let mut parts = Vec::new();
    for p in disk["children"].as_array()?.iter().filter(|p| p["type"] == "part") {
        let name = p["name"].as_str()?;
        let digits = name.len() - name.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        // The kernel counts a start in 512 bytes whatever the sector is.
        let (start, size) = (number(&p["start"])? * 512, number(&p["size"])?);
        if kind(p).is_empty() {
            return None;
        }
        parts.push((start, size, json!({
            "number": name[name.len() - digits..].parse::<u64>().ok()?, "start": start / sector, "blocks": size / sector,
            "name": text(&p["partlabel"]).unwrap_or_default(), "type": kind(p), "partuuid": text(&p["partuuid"]).unwrap_or_default(),
            "fs": text(&p["fstype"]), "label": text(&p["label"]),
        })));
    }
    parts.sort_by_key(|(start, ..)| *start);
    let mut free = Vec::new();
    // The table itself takes six sectors of 4 KiB at both ends.
    let table = 6 * 4096;
    let mut at = table;
    for (start, size) in parts.iter().map(|(start, size, _)| (*start, *size)).chain([(bytes.saturating_sub(table), 0)]) {
        if start.saturating_sub(at) >= GAP {
            free.push(json!({"start": at / sector, "blocks": (start - at) / sector}));
        }
        at = at.max(start + size);
    }
    let gpt = Gpt::from_inspect(&json!({
        "disk": {"path": format!("/dev/{}", disk["name"].as_str()?), "sector": sector, "bytes": bytes, "table_sha256": ""},
        "partitions": parts.into_iter().map(|(.., part)| part).collect::<Vec<_>>(),
        "free": free,
    }))
    .ok()?;
    Some(flow_layout(&gpt))
}

/// The GB that seem to be free after iOS, by its total alone: None where the
/// total is a whole flash's (or nothing was said). Only a hint, never what
/// an install goes by: Apple documents none of these values.
pub fn seems_free(total: u64) -> Option<u32> {
    let flash = [8u64, 16, 32, 64, 128, 256, 512, 1000, 2000].into_iter().map(|gb| gb * GB).find(|flash| total <= flash + flash / 20)?;
    // A whole one says a few percent less than its name.
    (total < flash - flash / 14).then(|| ((flash - total) / GB) as u32)
}

/// [`seems_free`] of the device with this UDID, where it trusts this
/// computer already: it isn't asked to.
pub fn free_beside_ios(udid: &str) -> Option<u32> {
    let socket = Path::new(usbmux::SOCKET);
    usbmux::pair_record(socket, udid).ok()?;
    let total = lockdown::disk_total(socket, udid).inspect_err(|e| orchard_cache::note!("iOS's storage: {e}")).ok()??;
    orchard_cache::note!("iOS's storage: TotalDiskCapacity {total}");
    seems_free(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "b921b045-1df0-41c3-af44-4c6f280d3fae";
    const BOOT: &str = "bc13c2ff-59e6-4262-a352-b275fd6f7172";

    fn list(parts: &[(u64, &str, u64, u64, &str)]) -> Vec<u8> {
        let parts: Vec<Value> = parts
            .iter()
            .map(|(n, kind, start, size, label)| json!({"name": format!("nvme0n1p{n}"), "type": "part", "start": start * GB / 512, "size": size * GB, "parttype": kind, "partlabel": label, "partuuid": "u", "fstype": null, "label": null, "log-sec": 4096}))
            .collect();
        json!({"blockdevices": [
            {"name": "nvme0n2", "type": "disk", "start": null, "size": 1 << 20, "log-sec": 4096},
            {"name": "nvme0n1", "type": "disk", "start": null, "size": 64 * GB, "log-sec": 4096, "children": parts}
        ]}).to_string().into_bytes()
    }

    #[test]
    fn a_running_linux_lists_what_an_install_replaces() {
        let layout = from_lsblk(&list(&[(1, APFS, 0, 32, "Container"), (2, BOOT, 32, 1, "boot"), (3, ROOT, 33, 31, "Debian")])).unwrap();
        assert_eq!((layout.total_gb, layout.ipados_gb), (64, 32));
        assert_eq!(layout.erased().iter().map(|p| p.gb).collect::<Vec<_>>(), [31]);
        assert_eq!(layout.goes.unwrap().boot, Some(0));
        // Free space beside a small system is where the new one goes.
        let layout = from_lsblk(&list(&[(1, APFS, 0, 32, "Container"), (2, BOOT, 32, 1, "boot"), (3, ROOT, 33, 8, "Debian")])).unwrap();
        assert!(layout.erased().is_empty());
    }

    #[test]
    fn a_list_that_says_too_little_is_no_layout() {
        // No kinds (nothing filled them in), no iOS, no list.
        assert_eq!(from_lsblk(&list(&[(1, APFS, 0, 32, ""), (2, "", 32, 32, "")])), None);
        assert_eq!(from_lsblk(&list(&[(1, ROOT, 0, 32, "")])), None);
        assert_eq!(from_lsblk(b"lsblk: unknown column"), None);
    }

    #[test]
    fn a_whole_flash_says_nothing_about_room() {
        for total in [63_989_493_760u64, 127_989_493_760, 31_989_469_184, 255_989_469_184] {
            assert_eq!(seems_free(total), None, "{total}");
        }
        assert_eq!(seems_free(96 * GB), Some(32));
        assert_eq!(seems_free(28 * GB), Some(4));
    }
}
