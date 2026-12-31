//! An install into a disk file on this computer instead of the device's own
//! storage (`install --disk`, orchard's `docs/live-root.md`). The install
//! system attaches the file over USB (`orchard-disk-usb` and
//! `orchard_usb::disk`) and installs onto it as onto its own storage; this
//! module names and makes the file and serves it while the install runs.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What to do when the disk file's name is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clash {
    /// Ask (the flow's `DiskExists`), and wait for the answer.
    Ask,
    /// Erase the one there and install onto a fresh one in its place.
    Replace,
    /// Make a second one beside it: `-2`, then `-3` …
    Another,
}

/// The disk file an install goes into.
#[derive(Debug, Clone)]
pub struct DiskFile {
    /// Where; None: `<distribution>-<board>.img` in the disks folder.
    pub file: Option<PathBuf>,
    pub clash: Clash,
    /// The answers to `DiskExists`, when `clash` is `Ask`.
    pub answers: Option<Arc<Mutex<Receiver<Clash>>>>,
}

/// Orchard's disks folder: the user's own data, so not in the cache.
pub fn folder() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Orchard/disks")
    } else {
        std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share")).join("orchard/disks")
    }
}

/// `Omarchy A` → `omarchy-a`.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// The default file for a distribution on a board.
pub fn default_path(distribution: &str, board: &str) -> PathBuf {
    folder().join(format!("{}-{}.img", slug(distribution), slug(board)))
}

/// The first free name beside `path`: `name-2.img`, `name-3.img` …
pub fn another(path: &Path) -> PathBuf {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let extension = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..).map(|n| path.with_file_name(format!("{stem}-{n}{extension}"))).find(|p| !p.exists()).expect("a free name")
}

/// How large a new disk file is: ORCHARD_DISK_GB, else 32. Sparse: it takes
/// only what is written.
pub fn size() -> u64 {
    let gb = std::env::var("ORCHARD_DISK_GB").ok().and_then(|s| s.trim().parse::<u64>().ok()).filter(|g| (4..=4096).contains(g));
    gb.unwrap_or(32) * 1_000_000_000 / 4096 * 4096
}

/// A new disk file at `path` of `bytes` (whole 4 KiB blocks) with an empty
/// GPT, replacing what is there. Made beside it and moved into place, so a
/// half-made file never has the name.
pub fn create(path: &Path, bytes: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let fresh = dir.join(format!(".{name}.new-{}", std::process::id()));
    let made = (|| {
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&fresh)?;
        file.set_len(bytes)?;
        let mut guid = [0u8; 16];
        getrandom::fill(&mut guid).map_err(|e| std::io::Error::other(e.to_string()))?;
        guid[7] = (guid[7] & 0x0f) | 0x40;
        guid[8] = (guid[8] & 0x3f) | 0x80;
        let table = orchard_formats::gpt::empty(4096, bytes / 4096, guid).map_err(|e| std::io::Error::other(e.0))?;
        for (at, data) in table {
            file.write_all_at(&data, at)?;
        }
        file.sync_all()?;
        std::fs::rename(&fresh, path)
    })();
    if made.is_err() {
        let _ = std::fs::remove_file(&fresh);
    }
    made
}

/// How many disk files [`serve`] serves now.
static SERVING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether this run still serves a disk file to a device: after an install
/// into one, the system started from it until it shuts down.
pub fn serving() -> bool {
    SERVING.load(Ordering::SeqCst) > 0
}

/// Serves the disk file to the device on `usb` until `stop` is set, the
/// device lets it go, or refuses it (said on `refused`). A dropped link is
/// opened again: the device sends again what it still owes.
pub fn serve(usb: orchard_usb::Device, path: PathBuf, stop: Arc<AtomicBool>, refused: std::sync::mpsc::Sender<orchard_usb::disk::Status>) -> std::thread::JoinHandle<()> {
    SERVING.fetch_add(1, Ordering::SeqCst);
    std::thread::spawn(move || {
        struct Served;
        impl Drop for Served {
            fn drop(&mut self) {
                SERVING.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let _served = Served;
        let disk = match orchard_usb::disk::Disk::open(&path) {
            Ok(disk) => disk,
            Err(e) => return orchard_cache::note!("disk: {e}"),
        };
        // The link is down since it was last said so: one line in the run's
        // log when it is lost, and one when the disk is served again (it is
        // tried twice a second meanwhile). Nothing of it is the terminal's.
        let lost = std::cell::Cell::new(false);
        while !stop.load(Ordering::SeqCst) {
            let served_again = || {
                if lost.replace(false) {
                    orchard_cache::note!("disk: {} is served again", path.display());
                }
            };
            match orchard_usb::disk::serve_told(&usb, &disk, &served_again) {
                orchard_usb::disk::End::Detached => return orchard_cache::note!("disk: the device let {} go", path.display()),
                orchard_usb::disk::End::Refused(status) => {
                    orchard_cache::note!("disk: the device refused {}: {status:?}", path.display());
                    let _ = refused.send(status);
                    return;
                }
                orchard_usb::disk::End::Lost(e) => {
                    if !lost.replace(true) {
                        orchard_cache::note!("disk: the link to {} is lost: {e} (trying again)", path.display());
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        }
    })
}

/// One boot entry of a disk file (`loader/entries/*.conf` on its boot partition).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Entry {
    /// The file's name without `.conf`.
    pub id: String,
    pub title: String,
    pub linux: String,
    pub initrds: Vec<String>,
    pub devicetree: String,
    pub options: String,
}

/// What a disk file's boot partition says.
#[derive(Debug, Clone, Default)]
pub struct Boot {
    /// orchard/disk.json: which device and system it was made for.
    pub record: Option<serde_json::Value>,
    pub entries: Vec<Entry>,
    /// loader.conf's `default`, a pattern with `*`.
    pub default: Option<String>,
}

fn invalid(path: &Path, what: impl std::fmt::Display) -> orchard_cache::Error {
    orchard_cache::Error::new(orchard_cache::Code::Format, format!("{}: {what}", path.display()))
}

/// The boot partition of the disk file at `path`, opened.
fn with_boot<T>(path: &Path, then: impl FnOnce(&orchard_formats::fat32_read::Volume) -> orchard_cache::Result<T>) -> orchard_cache::Result<T> {
    use orchard_formats::gpt;
    use std::os::unix::fs::FileExt;
    let file = std::fs::File::open(path).map_err(|e| invalid(path, e))?;
    let (sector, header) = [4096u64, 512]
        .iter()
        .find_map(|&sector| {
            let mut header = vec![0u8; sector as usize];
            file.read_exact_at(&mut header, sector).ok()?;
            gpt::entries_of(&header).ok().map(|_| (sector, header))
        })
        .ok_or_else(|| invalid(path, "no GPT"))?;
    let (at, count) = gpt::entries_of(&header).map_err(|e| invalid(path, e.0))?;
    let mut entries = vec![0u8; count as usize * 128];
    file.read_exact_at(&mut entries, at * sector).map_err(|e| invalid(path, e))?;
    let table = gpt::parse(&header, &entries).map_err(|e| invalid(path, e.0))?;
    let boot = table
        .partitions
        .iter()
        .find(|p| gpt::guid_text(&p.kind) == orchard_boards::install_plan::XBOOTLDR)
        .ok_or_else(|| invalid(path, "no boot partition: nothing was installed into it"))?;
    let start = boot.first * sector;
    let end = (boot.last + 1) * sector;
    let read = move |offset: u64, out: &mut [u8]| -> std::io::Result<()> {
        if start + offset + out.len() as u64 > end {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "past the boot partition"));
        }
        file.read_exact_at(out, start + offset)
    };
    let volume = orchard_formats::fat32_read::Volume::open(&read).map_err(|e| invalid(path, e.0))?;
    then(&volume)
}

fn entry(id: &str, text: &str) -> Entry {
    let mut e = Entry { id: id.to_owned(), ..Entry::default() };
    for line in text.lines() {
        let line = line.trim();
        let (key, value) = line.split_once(char::is_whitespace).map(|(k, v)| (k, v.trim())).unwrap_or((line, ""));
        match key {
            "title" => e.title = value.to_owned(),
            "linux" => e.linux = value.to_owned(),
            "initrd" => e.initrds.push(value.to_owned()),
            "devicetree" => e.devicetree = value.to_owned(),
            "options" => e.options = if e.options.is_empty() { value.to_owned() } else { format!("{} {value}", e.options) },
            _ => {}
        }
    }
    e
}

/// What the boot partition of the disk file at `path` holds.
pub fn boot(path: &Path) -> orchard_cache::Result<Boot> {
    with_boot(path, |volume| {
        let text = |p: &str| -> orchard_cache::Result<Option<String>> {
            Ok(volume.file(p).map_err(|e| invalid(path, e.0))?.map(|d| String::from_utf8_lossy(&d).into_owned()))
        };
        let record = text("orchard/disk.json")?.and_then(|t| serde_json::from_str(&t).ok());
        let default = text("loader/loader.conf")?.and_then(|t| {
            t.lines().find_map(|l| l.trim().strip_prefix("default").map(|v| v.trim().to_owned())).filter(|v| !v.is_empty())
        });
        let mut entries = Vec::new();
        for name in volume.names("loader/entries").map_err(|e| invalid(path, e.0))? {
            let Some(id) = name.strip_suffix(".conf") else { continue };
            if let Some(t) = text(&format!("loader/entries/{name}"))? {
                let e = entry(id, &t);
                if !e.linux.is_empty() {
                    entries.push(e);
                }
            }
        }
        // Newest first, as the boot loader sorts them.
        entries.sort_by(|a, b| b.id.cmp(&a.id));
        Ok(Boot { record, entries, default })
    })
}

/// Whether `id` matches a loader.conf pattern (`*` for any run of characters).
fn matches(pattern: &str, id: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == id;
    }
    let mut rest = id;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            let Some(r) = rest.strip_prefix(part) else { return false };
            rest = r;
        } else if i + 1 == parts.len() {
            return rest.ends_with(part);
        } else {
            let Some(at) = rest.find(part) else { return false };
            rest = &rest[at + part.len()..];
        }
    }
    true
}

impl Boot {
    /// The entry that starts: `wanted` by id, else loader.conf's default, else the newest.
    pub fn chosen(&self, wanted: Option<&str>) -> Option<&Entry> {
        if let Some(id) = wanted {
            return self.entries.iter().find(|e| e.id == id);
        }
        self.default
            .as_deref()
            .and_then(|pattern| self.entries.iter().find(|e| matches(pattern, &e.id)))
            .or_else(|| self.entries.first())
    }

    /// The ECID it was made for, as a number.
    pub fn ecid(&self) -> Option<u64> {
        self.record.as_ref()?.get("ecid")?.as_str().and_then(|e| u64::from_str_radix(e, 16).ok())
    }
}

/// The system's boot splash beside the entry's kernel (`/TOKEN/VERSION/splash`,
/// orchard's boot contract), if the entry has one.
pub fn entry_splash(path: &Path, entry: &Entry) -> orchard_cache::Result<Option<Vec<u8>>> {
    let dir = entry.linux.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let splash = if dir.is_empty() { "splash".to_owned() } else { format!("{dir}/splash") };
    with_boot(path, |volume| volume.file(&splash).map_err(|e| invalid(path, e.0)))
}

/// The files an entry names, read from the disk file's boot partition:
/// (kernel, the initrds one after another, the device tree).
pub fn entry_files(path: &Path, entry: &Entry) -> orchard_cache::Result<(Vec<u8>, Vec<u8>, Vec<u8>)> {
    with_boot(path, |volume| {
        let read = |p: &str| -> orchard_cache::Result<Vec<u8>> {
            volume.file(p).map_err(|e| invalid(path, e.0))?.ok_or_else(|| invalid(path, format!("the boot entry {} names {p}, which isn't there", entry.id)))
        };
        let kernel = read(&entry.linux)?;
        let mut initrd = Vec::new();
        for i in &entry.initrds {
            initrd.resize(initrd.len().next_multiple_of(4), 0);
            initrd.extend_from_slice(&read(i)?);
        }
        let tree = match entry.devicetree.as_str() {
            "" => return Err(invalid(path, format!("the boot entry {} names no device tree", entry.id))),
            p => read(p)?,
        };
        Ok((kernel, initrd, tree))
    })
}

/// How serving a running system's disk goes, for the one who shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Serving {
    /// The device with the disk program is there and has the disk.
    Connected,
    /// The link went; waiting for the device to come back.
    Waiting,
}

/// The connected device with `ecid` that has the disk interface, if any.
fn device_with(ecid: u64) -> Option<orchard_usb::Device> {
    let same = |d: &orchard_usb::Device| d.identity.ecid.as_deref().and_then(|e| u64::from_str_radix(e, 16).ok()) == Some(ecid);
    orchard_usb::list().ok()?.into_iter().find(|d| d.mode == orchard_usb::Mode::Linux && same(d))
}

/// Serves the disk file at `path` to the device with `ecid` until its
/// system lets the disk go (a clean shutdown) or `stop` is set: through
/// every dropped link and replug, at any port. Refusals end it.
pub fn serve_running(ecid: u64, path: &Path, stop: &AtomicBool, said: &dyn Fn(Serving)) -> orchard_cache::Result<()> {
    let disk = orchard_usb::disk::Disk::open(path).map_err(|e| invalid(path, e))?;
    let mut last: Option<Serving> = None;
    let mut tell = |now: Serving| {
        if last.as_ref() != Some(&now) {
            said(now.clone());
            last = Some(now);
        }
    };
    while !stop.load(Ordering::SeqCst) {
        let Some(usb) = device_with(ecid) else {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        tell(Serving::Connected);
        match orchard_usb::disk::serve(&usb, &disk) {
            orchard_usb::disk::End::Detached => return Ok(()),
            orchard_usb::disk::End::Refused(status) => {
                return Err(orchard_cache::Error::new(orchard_cache::Code::Refused, format!("the device refused the disk file: {status:?}")));
            }
            orchard_usb::disk::End::Lost(e) => {
                // No disk interface yet: the system is still starting its USB.
                // A stall: the device asked for a new session, the link is there.
                if !matches!(e.kind, orchard_usb::Kind::Unsupported | orchard_usb::Kind::Stall) {
                    tell(Serving::Waiting);
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
    Ok(())
}

/// Keeps this computer from idle sleep while it serves a running system's
/// disk (a sleeping computer takes the system's disk away), until dropped.
/// macOS: a power assertion; Linux: systemd-inhibit, where there is one.
/// Without either the system still runs; the computer may sleep.
pub struct Awake {
    #[cfg(target_os = "macos")]
    assertion: Option<u32>,
    #[cfg(not(target_os = "macos"))]
    inhibitor: Option<std::process::Child>,
}

#[cfg(target_os = "macos")]
mod power {
    use std::ffi::{c_char, c_void, CString};
    pub type CFStringRef = *const c_void;
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(alloc: *const c_void, text: *const c_char, encoding: u32) -> CFStringRef;
        fn CFRelease(object: *const c_void);
    }
    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOPMAssertionCreateWithName(kind: CFStringRef, level: u32, name: CFStringRef, id: *mut u32) -> i32;
        pub fn IOPMAssertionRelease(id: u32) -> i32;
    }
    const UTF8: u32 = 0x0800_0100;
    const ON: u32 = 255;

    fn string(text: &str) -> CFStringRef {
        let text = CString::new(text).unwrap_or_default();
        // SAFETY: a NUL-terminated string; the result is released by the caller.
        unsafe { CFStringCreateWithCString(std::ptr::null(), text.as_ptr(), UTF8) }
    }

    pub fn hold(why: &str) -> Option<u32> {
        let (kind, name) = (string("PreventUserIdleSystemSleep"), string(why));
        let mut id = 0u32;
        // SAFETY: both strings are valid CFStrings, released right after.
        let result = unsafe { IOPMAssertionCreateWithName(kind, ON, name, &mut id) };
        unsafe {
            CFRelease(kind);
            CFRelease(name);
        }
        (result == 0).then_some(id)
    }
}

/// The inhibitor, if it still holds a moment after it started: one that
/// ends at once (no logind, refused by polkit) holds nothing, and what it
/// said goes to the log.
#[cfg(not(target_os = "macos"))]
fn holding(mut child: std::process::Child) -> Option<std::process::Child> {
    let until = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while std::time::Instant::now() < until {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut said = String::new();
                if let Some(mut pipe) = child.stderr.take() {
                    use std::io::Read;
                    let _ = pipe.read_to_string(&mut said);
                }
                eprintln!("awake: systemd-inhibit ended at once ({status}): this computer may sleep: {}", said.trim());
                return None;
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(_) => break,
        }
    }
    // Holding. Its stderr stays open: closing it could end it at its next word.
    Some(child)
}

impl Awake {
    pub fn hold(why: &str) -> Awake {
        #[cfg(target_os = "macos")]
        {
            let assertion = power::hold(why);
            if assertion.is_none() {
                eprintln!("awake: macOS refused the power assertion: this computer may sleep");
            }
            Awake { assertion }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let started = std::process::Command::new("systemd-inhibit")
                .args(["--what=idle:sleep", "--who=orchard", &format!("--why={why}"), "--mode=block", "sleep", "infinity"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .spawn();
            let inhibitor = match started {
                Ok(child) => holding(child),
                Err(e) => {
                    eprintln!("awake: systemd-inhibit could not start ({e}): this computer may sleep");
                    None
                }
            };
            Awake { inhibitor }
        }
    }

    /// Whether this computer is kept awake.
    pub fn held(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.assertion.is_some()
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.inhibitor.is_some()
        }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(id) = self.assertion.take() {
            // SAFETY: an assertion this created.
            unsafe { power::IOPMAssertionRelease(id) };
        }
        #[cfg(not(target_os = "macos"))]
        if let Some(mut child) = self.inhibitor.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_is_read_as_the_boot_loader_reads_it() {
        let e = entry("omarchy-a-1a2b3c4d-7.3.0", "title Omarchy A\nlinux /omarchy-a-1a2b3c4d/7.3.0/vmlinuz\ninitrd /omarchy-a-1a2b3c4d/7.3.0/initrd\ndevicetree /omarchy-a-1a2b3c4d/7.3.0/j71b.dtb\noptions root=PARTUUID=x rw\n");
        assert_eq!((e.title.as_str(), e.initrds.len(), e.options.as_str()), ("Omarchy A", 1, "root=PARTUUID=x rw"));
        let boot = Boot {
            record: Some(serde_json::json!({"ecid": "11223344556677"})),
            entries: vec![entry("omarchy-a-1a2b3c4d-7.3.1", "linux /k"), entry("other-7.0", "linux /k")],
            default: Some("other-*".into()),
        };
        assert_eq!(boot.chosen(None).unwrap().id, "other-7.0");
        assert_eq!(boot.chosen(Some("omarchy-a-1a2b3c4d-7.3.1")).unwrap().id, "omarchy-a-1a2b3c4d-7.3.1");
        assert_eq!(boot.ecid(), Some(0x11223344556677));
        assert!(matches("omarchy-a-*", "omarchy-a-1-7") && !matches("omarchy-a-*", "other"));
    }

    /// A disk file as an install leaves it: a boot partition with entries,
    /// read back the way `launch --disk` reads it.
    #[test]
    fn a_disk_files_boot_partition_gives_its_record_and_entries() {
        use orchard_formats::{fat32, gpt};
        use std::os::unix::fs::FileExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("omarchy-a-j71b.img");
        create(&path, 1 << 30).unwrap();
        let file = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let read_table = |lba: u64| {
            let mut header = vec![0u8; 4096];
            file.read_exact_at(&mut header, lba * 4096).unwrap();
            let (at, count) = gpt::entries_of(&header).unwrap();
            let mut entries = vec![0u8; count as usize * 128];
            file.read_exact_at(&mut entries, at * 4096).unwrap();
            gpt::parse(&header, &entries).unwrap()
        };
        let total = (1u64 << 30) / 4096;
        let (primary, backup) = (read_table(1), read_table(total - 1));
        let blocks = 70_000u64;
        let new = gpt::New { kind: gpt::guid_bytes(orchard_boards::install_plan::XBOOTLDR).unwrap(), guid: [3; 16], first: 6, blocks, name: "BOOT".into() };
        let changed = gpt::change(&primary, &backup, &[], &[new]).unwrap();
        file.write_all_at(&changed.primary_header, 4096).unwrap();
        file.write_all_at(&changed.entries, 2 * 4096).unwrap();
        file.write_all_at(&changed.entries, backup.entries_lba * 4096).unwrap();
        file.write_all_at(&changed.backup_header, (total - 1) * 4096).unwrap();
        let conf = b"title Omarchy A\nlinux /omarchy-a-1/7.3.0/vmlinuz\ninitrd /omarchy-a-1/7.3.0/initrd\ndevicetree /omarchy-a-1/7.3.0/j71b.dtb\noptions root=PARTUUID=x rw\n";
        let files = [
            fat32::File { path: "loader/loader.conf", data: b"default omarchy-a-*\n" },
            fat32::File { path: "loader/entries/omarchy-a-1-7.3.0.conf", data: conf },
            fat32::File { path: "omarchy-a-1/7.3.0/vmlinuz", data: b"KERNEL" },
            fat32::File { path: "omarchy-a-1/7.3.0/initrd", data: b"STAGE1" },
            fat32::File { path: "omarchy-a-1/7.3.0/j71b.dtb", data: b"TREE" },
            fat32::File { path: "orchard/disk.json", data: br#"{"board": "j71b", "distribution": "Omarchy A", "ecid": "11223344556677"}"# },
        ];
        for (at, data) in fat32::build(blocks, 4096, 1, b"BOOT       ", &files, fat32::Stamp::new(2026, 11, 30, 0, 0)).unwrap() {
            file.write_all_at(&data, 6 * 4096 + at).unwrap();
        }
        let boot = boot(&path).unwrap();
        assert_eq!(boot.ecid(), Some(0x11223344556677));
        let chosen = boot.chosen(None).unwrap();
        assert_eq!(chosen.options, "root=PARTUUID=x rw");
        assert_eq!(entry_files(&path, chosen).unwrap(), (b"KERNEL".to_vec(), b"STAGE1".to_vec(), b"TREE".to_vec()));
    }

    #[test]
    fn the_default_name_is_the_distribution_and_board() {
        assert_eq!(default_path("Omarchy A", "j71b").file_name().unwrap(), "omarchy-a-j71b.img");
        assert_eq!(slug(" Minimal  Linux! "), "minimal-linux");
    }

    #[test]
    fn another_disk_takes_the_first_free_number() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("omarchy-a-j71b.img");
        std::fs::write(&first, b"").unwrap();
        assert_eq!(another(&first).file_name().unwrap(), "omarchy-a-j71b-2.img");
        std::fs::write(dir.path().join("omarchy-a-j71b-2.img"), b"").unwrap();
        assert_eq!(another(&first).file_name().unwrap(), "omarchy-a-j71b-3.img");
    }

    #[test]
    fn a_new_disk_file_is_sparse_with_an_empty_table_the_server_takes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("disks/test.img");
        create(&path, 1 << 30).unwrap();
        let disk = orchard_usb::disk::Disk::open(&path).unwrap();
        assert_eq!(disk.size, 1 << 30);
        use std::os::unix::fs::MetadataExt;
        assert!(std::fs::metadata(&path).unwrap().blocks() * 512 < 1 << 20, "sparse");
        // Replacing makes a new one: another disk id.
        create(&path, 1 << 30).unwrap();
        assert_ne!(orchard_usb::disk::Disk::open(&path).unwrap().id, disk.id);
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "nothing left beside it");
    }
}
