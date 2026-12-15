//! Which unit an ECID belongs to. The boot ROM, iBoot and the install system
//! name the ECID; m1n1 and the Orchard Linux systems name the unit id (12 hex
//! digits made from the serial number). The install system's serial carries
//! both, and so does any device this computer has seen with both: that pair
//! is kept, so `--ecid` also finds the device in m1n1 and in its systems.
use orchard_usb::Device;
use std::collections::BTreeMap;
use std::path::PathBuf;

fn file() -> Option<PathBuf> {
    orchard_cache::store::default_dir().ok().map(|dir| dir.join("units.json"))
}

fn load() -> BTreeMap<String, String> {
    file()
        .and_then(|f| std::fs::read(f).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// The unit id this computer has seen with `ecid` (normalized), if any.
pub fn unit_of(ecid: &str) -> Option<String> {
    load().get(ecid).cloned()
}

/// Keeps every ECID and unit pair among `devices`.
pub fn learn(devices: &[Device]) {
    let pairs: Vec<(String, String)> = devices
        .iter()
        .filter_map(|d| Some((crate::select::normalize_ecid(d.identity.ecid.as_deref()?), d.identity.unit.clone()?)))
        .collect();
    if pairs.is_empty() {
        return;
    }
    let mut known = load();
    let before = known.clone();
    known.extend(pairs);
    if known == before {
        return;
    }
    if let Some(file) = file() {
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let temp = file.with_extension("json.tmp");
        if std::fs::write(&temp, serde_json::to_vec_pretty(&known).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(temp, file);
        }
    }
}
