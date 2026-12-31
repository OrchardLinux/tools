//! What the iPad says about a split, each time the installer finds it
//! running iPadOS (installer-app.pen note `g72vG`): the helper's copy of the
//! split's record (`Media/Orchard/split.json`, companion/PROTOCOL.md) over
//! AFC, whether a helper listens on its port, and the iPad's panic reports,
//! which go into the run log whether anything went wrong or not. The flow
//! decides from the answer ([`orchard_flow::resume::judge`]); this computer
//! keeps nothing of it.
use crate::{afc, companion, lockdown, usbmux};
use orchard_flow::resume::{judge, Seen};
use orchard_flow::{CopyRoute, SplitCheck, SplitRecord};
use serde::Deserialize;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

/// The copy, relative to the media folder AFC serves.
pub const COPY: &str = "Orchard/split.json";

/// The copy as the helper writes it (companion/Helper/SplitCopy.swift).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Copy {
    pub status: String,
    pub approved_apfs_bytes: i64,
    pub splittable_bytes: i64,
    #[serde(default)]
    pub started_from_bytes: i64,
    pub apfs_bytes: i64,
    #[serde(default)]
    pub step: Option<CopyStep>,
    #[serde(default)]
    pub step_started_at: f64,
    #[serde(default)]
    pub restarts: u32,
    #[serde(default)]
    pub boot: String,
    #[serde(default)]
    pub route: Option<String>,
    #[serde(default)]
    pub written_at: f64,
    /// Stopped by a restart the helper counted when it started again.
    #[serde(default)]
    pub interrupted: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct CopyStep {
    pub number: u32,
    pub planned: u32,
    pub from_bytes: i64,
    pub target_bytes: i64,
}

impl Copy {
    pub fn parse(bytes: &[u8]) -> Option<Copy> {
        serde_json::from_slice(bytes).ok()
    }

    pub fn record(&self) -> SplitRecord {
        let b = |v: i64| v.max(0) as u64;
        SplitRecord {
            running: self.status == "running",
            interrupted: self.interrupted == Some(true) && self.status == "stopped",
            approved_apfs_bytes: b(self.approved_apfs_bytes),
            splittable_bytes: b(self.splittable_bytes),
            apfs_bytes: b(self.apfs_bytes),
            step: self.step.as_ref().map(|s| (s.number, s.planned, b(s.from_bytes), b(s.target_bytes))),
            restarts: self.restarts,
            route: self.route.as_deref().and_then(CopyRoute::parse),
        }
    }
}

/// What the run saw of the device before this check.
#[derive(Debug, Clone, Copy, Default)]
pub struct Watched {
    /// This run watched the split with the device on USB the whole time.
    pub stayed: bool,
    /// It dropped off USB during this run's split.
    pub detached: bool,
}

/// Whether something listens on the helper's port: tried a few times over
/// some seconds, since a helper starting with the iPad takes a moment.
fn helper_listens(socket: &Path, udid: &str, tries: u32) -> bool {
    for i in 0..tries {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(1500));
        }
        if usbmux::connect(socket, udid, companion::PORT).is_ok() {
            return true;
        }
    }
    false
}

/// The panic reports already copied into this run's logs.
static SAVED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The newest panic report's time (Unix seconds), and the reports copied
/// into `logs` and the run log (once each per run; left on the iPad).
fn panics(socket: &Path, udid: &str, logs: &Path) -> Option<u64> {
    let mut reports = match afc::crash_reports(socket, udid) {
        Ok(r) => r,
        Err(e) => {
            orchard_cache::note!("split check: crash reports: {e}");
            return None;
        }
    };
    let names: Vec<String> = reports.list("/").ok()?.into_iter().filter(|n| afc::is_panic(n)).collect();
    let mut dated: Vec<(u64, String)> = names.into_iter().filter_map(|n| reports.info(&n).ok().map(|i| (i.modified, n))).collect();
    dated.sort();
    // The three newest: older ones belong to other stories.
    for (_, name) in dated.iter().rev().take(3) {
        if SAVED.lock().map(|s| s.contains(name)).unwrap_or(true) {
            continue;
        }
        if let Ok(text) = reports.read(name, 4 << 20) {
            let _ = std::fs::create_dir_all(logs);
            let _ = std::fs::write(logs.join(format!("ipad-{name}")), &text);
            orchard_cache::runlog::line("ipad", &format!("panic report {name} ({} bytes):\n{}", text.len(), String::from_utf8_lossy(&text[..text.len().min(64 << 10)])));
            if let Ok(mut saved) = SAVED.lock() {
                saved.push(name.clone());
            }
        }
    }
    dated.last().map(|(t, _)| *t)
}

/// Reads what the iPad with this UDID says about a split.
pub fn check(socket: &Path, udid: &str, logs: &Path, watched: Watched) -> SplitCheck {
    let mut seen = Seen { stayed: watched.stayed, detached: watched.detached, ..Seen::default() };
    let mut copy = None;
    match afc::media(socket, udid).and_then(|mut media| media.read(COPY, 1 << 16)) {
        Ok(bytes) => match Copy::parse(&bytes) {
            Some(c) => {
                orchard_cache::note!("split check: the iPad's copy: {}", String::from_utf8_lossy(&bytes).trim());
                seen.copy = Some(c.record());
                copy = Some(c);
            }
            None => orchard_cache::note!("split check: the iPad's copy can't be read: {}", String::from_utf8_lossy(&bytes).trim()),
        },
        Err(e) if e.code == orchard_cache::Code::NotFound && e.message.contains("no such file") => seen.absent = true,
        Err(e) if lockdown::is_locked(&e) => seen.locked = true,
        Err(e) => orchard_cache::note!("split check: {e}"),
    }
    if seen.locked {
        return judge(&seen);
    }
    let running = seen.copy.as_ref().is_some_and(|c| c.running);
    seen.helper = helper_listens(socket, udid, if running { 4 } else { 1 });
    // The panic reports are evidence only for a split under way; otherwise
    // they are copied into the log after the answer, which Continue waits for.
    if running {
        let newest = panics(socket, udid, logs);
        if let (Some(newest), Some(copy)) = (newest, &copy) {
            seen.panic_after_copy = newest as f64 > copy.written_at;
        }
    } else {
        let (udid, logs) = (udid.to_owned(), logs.to_owned());
        std::thread::spawn(move || {
            let _ = panics(Path::new(usbmux::SOCKET), &udid, &logs);
        });
    }
    let verdict = judge(&seen);
    orchard_cache::note!(
        "split check: helper {}, stayed {}, detached {}, panic after the copy {}: {verdict:?}",
        seen.helper, seen.stayed, seen.detached, seen.panic_after_copy
    );
    verdict
}

/// The check under way: a newer sighting of the device ends an older one.
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Checks the iPad with this UDID on a thread of its own and tells the flow
/// ([`orchard_flow::Event::SplitChecked`]). While it is locked since it
/// started, it asks again until it is unlocked; while a split runs, it looks
/// again now and then (a split whose helper this computer can't reach, as
/// after checkra1n's session was left: its end is read from the copy). Ends
/// once the device is gone or seen anew.
pub fn spawn(udid: String, logs: std::path::PathBuf, watched: Watched, events: std::sync::mpsc::Sender<orchard_flow::Event>) {
    use std::sync::atomic::Ordering;
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        let socket = Path::new(usbmux::SOCKET);
        let current = || GENERATION.load(Ordering::SeqCst) == generation;
        let here = || usbmux::devices(socket).is_ok_and(|d| d.iter().any(|d| d.udid.replace('-', "") == udid.to_ascii_lowercase().replace('-', "")));
        let started = std::time::Instant::now();
        let mut last: Option<SplitCheck> = None;
        loop {
            let verdict = check(socket, &udid, &logs, watched);
            if !current() {
                return;
            }
            if last.as_ref() != Some(&verdict) {
                last = Some(verdict.clone());
                if events.send(orchard_flow::Event::SplitChecked(verdict.clone())).is_err() {
                    return;
                }
            }
            let again = match verdict {
                SplitCheck::Locked => Duration::from_secs(3),
                SplitCheck::Running(_) => Duration::from_secs(15),
                _ => return,
            };
            if started.elapsed() > Duration::from_secs(6 * 3600) {
                return;
            }
            std::thread::sleep(again);
            if !current() || !here() {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As companion/Helper/SplitCopy.swift writes it (sorted keys).
    const FIXTURE: &str = r#"{"apfs_bytes":59000000000,"approved_apfs_bytes":32000000000,"boot":"6E1F2A44-0F1B-4C8E-9C0A-1B2C3D4E5F60","operation":"9B1D7A5E-2C3F-4E5A-8B6C-7D8E9F0A1B2C","restarts":1,"route":"palera1n","splittable_bytes":64000000000,"started_from_bytes":63300000000,"status":"running","step":{"from_bytes":59000000000,"number":34,"planned":196,"target_bytes":58900000000},"step_started_at":1796000000.5,"version":1,"written_at":1796000000.6}
"#;

    #[test]
    fn the_helpers_copy_reads_as_the_flows_record() {
        let copy = Copy::parse(FIXTURE.as_bytes()).unwrap();
        let record = copy.record();
        assert!(record.running);
        assert_eq!(record.omarchy_gb(), 32);
        assert_eq!(record.ipados_gb(), 59);
        assert_eq!(record.restarts, 1);
        assert_eq!(record.route, Some(CopyRoute::Palera1n));
        assert_eq!(record.step_text().as_deref(), Some("restarted twice during APFS shrink step 34 of 196 (59 GB to 58.9 GB)"));
        assert!(record.stops());
        // A copy without a step (a split at the size it has) and without a route.
        let plain = r#"{"apfs_bytes":52000000000,"approved_apfs_bytes":52000000000,"splittable_bytes":64000000000,"status":"completed","restarts":0}"#;
        let record = Copy::parse(plain.as_bytes()).unwrap().record();
        assert!(!record.running && record.step.is_none() && record.route.is_none());
        assert!(Copy::parse(b"not json").is_none());
    }

    #[test]
    fn the_copy_and_a_panic_report_come_over_afc() {
        use std::collections::BTreeMap;
        let mut files = BTreeMap::new();
        files.insert(COPY.to_owned(), (FIXTURE.as_bytes().to_vec(), 1_796_000_000));
        let mut media = afc::Afc::new(afc::tests::serve(files));
        let copy = Copy::parse(&media.read(COPY, 1 << 16).unwrap()).unwrap();
        assert_eq!(copy.written_at, 1_796_000_000.6);
        let mut reports = BTreeMap::new();
        reports.insert("panic-full-2026-11-25-214340.000.ips".to_owned(), (b"{\"bug_type\":\"210\"}\n{\"panicString\":\"watchdog timeout\"}".to_vec(), 1_796_000_090));
        reports.insert("JetsamEvent-2026-11-25-214340.ips".to_owned(), (b"{}".to_vec(), 1_796_000_095));
        let mut afc = afc::Afc::new(afc::tests::serve(reports));
        let panics: Vec<String> = afc.list("/").unwrap().into_iter().filter(|n| afc::is_panic(n)).collect();
        assert_eq!(panics, vec!["panic-full-2026-11-25-214340.000.ips".to_owned()]);
        let newest = afc.info(&panics[0]).unwrap().modified;
        // Newer than the copy: evidence of a restart during the step.
        assert!(newest as f64 > copy.written_at);
        assert!(String::from_utf8(afc.read(&panics[0], 1 << 20).unwrap()).unwrap().contains("watchdog timeout"));
    }
}
