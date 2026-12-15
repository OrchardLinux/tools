//! The iPadOS overlay that carries the installer's companion: palera1n's
//! own overlay (its embedded binpack) with the companion in place of
//! palera1n's loader app. palera1n boots iPadOS with it
//! (`palera1n -l -o overlay.dmg`).
//!
//! What changes in palera1n's overlay, as resize-apfs does it:
//! - `loader.dmg` holds only the companion's app, as `palera1nLoader.app`
//!   (the path palera1n's boot code opens);
//! - the companion's helper, its launchd job and a small entry program go
//!   into the outer image; palera1n's daemon job starts the entry program,
//!   which bootstraps the helper's job and then runs palera1n's daemon;
//! - `tvloader.dmg` holds only the companion's tvOS app, as
//!   `palera1nLoaderTV.app`: palera1n's boot code mounts `loader.dmg` on
//!   iPadOS and `tvloader.dmg` on tvOS, stops the boot for good when that
//!   image is missing, and on tvOS registers the app at that path (until it
//!   is registered), so the same overlay boots iPads and the Apple TV. A
//!   companion without a tvOS app leaves palera1n's TV loader as it is;
//! - the SSH, telnet and debug-shell jobs are disabled;
//! - palera1n's boot screen (`/usr/share/boot.jp2`, the pastel "palera1n"
//!   picture its boot code shows while iPadOS starts) is replaced by
//!   Orchard's: the black pear on white, between the two white Apple screens
//!   ([`BOOT_SCREEN`], 2732×2048 JPEG 2000 encoded like palera1n's own, shown
//!   cropped to portrait). Without the file the screen stays black;
//! - both images get new identities.
//!
//! Nothing else of palera1n's overlay is touched, and nothing here is
//! palera1n's code or the boot ROM exploit: the overlay is data palera1n
//! itself loads.
use orchard_cache::{Code, Error, Result};
use orchard_formats::hfs::{Entry, Kind, Meta, Volume};
use orchard_formats::{hfs_write, udif};
use plist::Value;

/// Where the binpack is mounted on the device.
const BINPACK: &str = "/cores/binpack";
const LOADER_APP: &str = "/palera1nLoader.app";
/// The app palera1n's boot code registers on tvOS.
const TV_LOADER_APP: &str = "/palera1nLoaderTV.app";
/// The tvOS app's folder in the built companion.
pub const TV_APP_DIR: &str = "OrchardCompanionTV.app";
const DAEMONS: &str = "/Library/LaunchDaemons";
const HELPER: &str = "/usr/libexec/orchard-companion";
const ENTRY: &str = "/usr/libexec/orchard-companion-entry";
const JOB: &str = "/Library/LaunchDaemons/org.orchardlinux.companion.plist";
const LABEL: &str = "org.orchardlinux.companion";
/// The host's secret for this boot, readable by root only.
const TOKEN: &str = "/usr/share/orchard-companion/token";
/// The system the installer installs, for the iPad app's words.
const SYSTEM: &str = "/usr/share/orchard-companion/system";
const PARTITION: &str = "whole disk (Apple_HFSX : 0)";
/// palera1n's boot screen.
pub const BOOT_IMAGE: &str = "/usr/share/boot.jp2";
/// Orchard's boot screen, in its place.
pub const BOOT_SCREEN: &[u8] = include_bytes!("../assets/boot.jp2");

/// The companion as built for iOS.
#[derive(Debug, Clone)]
pub struct Companion {
    /// The app bundle's files: path inside the bundle, contents, mode.
    pub app: Vec<(String, Vec<u8>, u16)>,
    /// The app's executable, a path inside the bundle.
    pub app_executable: String,
    /// The root helper.
    pub helper: Vec<u8>,
    /// The entry program palera1n's daemon job starts.
    pub entry: Vec<u8>,
    /// The tvOS app (its files and executable, as `app` and
    /// `app_executable`), where the companion has one.
    pub tv_app: Option<App>,
    /// The ramdisk route's programs (companion/Ramdisk), where the
    /// companion has them: the starter that goes into Apple's restore
    /// ramdisk, and the full program put there once it runs.
    pub ramdisk: Option<(Vec<u8>, Vec<u8>)>,
}

/// The ramdisk route's programs in the companion: its folder and their names.
pub const RAMDISK_PROGRAMS: (&str, &str, &str) = ("ramdisk", "orchard-ramdisk-starter", "orchard-ramdisk");

/// An app bundle's files (path inside the bundle, contents, mode) and its
/// executable.
pub type App = (Vec<(String, Vec<u8>, u16)>, String);

/// The executable an app's Info.plist names.
fn executable_of(info: &[u8]) -> Option<String> {
    Value::from_reader(std::io::Cursor::new(info)).ok()?.as_dictionary()?.get("CFBundleExecutable")?.as_string().map(str::to_owned)
}

impl Companion {
    /// The companion from its published archive's tar (see
    /// [`crate::companion_asset`]).
    pub fn from_archive(tar: &[u8]) -> Result<Companion> {
        let archive = orchard_formats::tar::read(tar)?;
        let file = |name: &str| archive.files.iter().find(|f| f.path == name).map(|f| f.data.to_vec());
        let files_in = |folder: &str| {
            let prefix = format!("{folder}/");
            let mut app: Vec<(String, Vec<u8>, u16)> = archive
                .files
                .iter()
                .filter_map(|f| f.path.strip_prefix(&prefix).map(|p| (p.to_owned(), f.data.to_vec(), 0o644)))
                .collect();
            // In path order, as from a directory: the same overlay either way.
            app.sort();
            app
        };
        let info = file("OrchardCompanion.app/Info.plist").ok_or_else(|| format("the companion has no Info.plist"))?;
        let app_executable = executable_of(&info).ok_or_else(|| format("the companion names no executable"))?;
        let tv_app = match file(&format!("{TV_APP_DIR}/Info.plist")) {
            Some(info) => Some((files_in(TV_APP_DIR), executable_of(&info).ok_or_else(|| format("the companion's tvOS app names no executable"))?)),
            None => None,
        };
        Ok(Companion {
            app: files_in("OrchardCompanion.app"),
            app_executable,
            helper: file("orchard-companion").ok_or_else(|| format("the companion has no helper"))?,
            entry: file("orchard-companion-entry").ok_or_else(|| format("the companion has no entry program"))?,
            tv_app,
            ramdisk: file(&format!("{}/{}", RAMDISK_PROGRAMS.0, RAMDISK_PROGRAMS.1)).zip(file(&format!("{}/{}", RAMDISK_PROGRAMS.0, RAMDISK_PROGRAMS.2))),
        })
    }

    /// A companion built into a directory: `OrchardCompanion.app/` (the app
    /// bundle, its executable named in Info.plist's CFBundleExecutable),
    /// `orchard-companion` (the helper) and `orchard-companion-entry`, and
    /// where built, `OrchardCompanionTV.app/` (the tvOS app).
    pub fn from_dir(dir: &std::path::Path) -> Result<Companion> {
        let (app, app_executable) = app_dir(&dir.join("OrchardCompanion.app"))?;
        let tv = dir.join(TV_APP_DIR);
        Ok(Companion {
            app,
            app_executable,
            helper: std::fs::read(dir.join("orchard-companion"))?,
            entry: std::fs::read(dir.join("orchard-companion-entry"))?,
            tv_app: if tv.is_dir() { Some(app_dir(&tv)?) } else { None },
            ramdisk: std::fs::read(dir.join(RAMDISK_PROGRAMS.0).join(RAMDISK_PROGRAMS.1)).ok().zip(std::fs::read(dir.join(RAMDISK_PROGRAMS.0).join(RAMDISK_PROGRAMS.2)).ok()),
        })
    }
}

/// An app bundle built into a directory, its files in path order.
fn app_dir(bundle: &std::path::Path) -> Result<App> {
    use std::os::unix::fs::PermissionsExt;
    let info = std::fs::read(bundle.join("Info.plist")).map_err(|e| format(format!("the companion's Info.plist: {e}")))?;
    let app_executable = executable_of(&info).ok_or_else(|| format("the companion's Info.plist names no executable"))?;
    let mut app = Vec::new();
    let mut stack = vec![bundle.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                return Err(format("symbolic links in the companion's app are not supported"));
            }
            if kind.is_dir() {
                stack.push(entry.path());
            } else {
                let path = entry.path();
                let relative = path.strip_prefix(bundle).unwrap().to_string_lossy().into_owned();
                let mode = (entry.metadata()?.permissions().mode() & 0o7777) as u16;
                app.push((relative, std::fs::read(&path)?, mode));
            }
        }
    }
    app.sort();
    Ok((app, app_executable))
}

/// What makes each built overlay unique.
pub struct Identity {
    /// The secret the host proves itself with to the helper.
    pub token: [u8; 32],
    /// Volume identifiers: the outer image, the inner one, then tvOS's inner one.
    pub volumes: [[u8; 8]; 3],
    /// Image segment identifiers, in the same order.
    pub segments: [[u8; 16]; 3],
}

impl Identity {
    pub fn random() -> Identity {
        let mut bytes = [0u8; 32 + 3 * 8 + 3 * 16];
        getrandom::fill(&mut bytes).expect("system randomness");
        let at = |i: usize| bytes[i];
        Identity {
            token: bytes[..32].try_into().unwrap(),
            volumes: std::array::from_fn(|v| std::array::from_fn(|i| at(32 + 8 * v + i))),
            segments: std::array::from_fn(|s| std::array::from_fn(|i| at(56 + 16 * s + i))),
        }
    }

    pub fn token_hex(&self) -> String {
        self.token.iter().map(|b| format!("{b:02x}")).collect()
    }
}

fn format(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message.into())
}

/// The one embedded image of palera1n's executable that is a compatible
/// overlay: HFS+ with `loader.dmg` and palera1n's daemon job.
pub fn binpack(palera1n: &[u8]) -> Result<&[u8]> {
    let mut found = Vec::new();
    for image in udif::embedded(palera1n) {
        let Ok(disk) = udif::read(image) else { continue };
        let Ok(mut volume) = Volume::open(disk.as_slice(), 0) else { continue };
        let fits = volume.read("loader.dmg").is_ok()
            && volume.read("Library/LaunchDaemons/palera1nd.plist").is_ok()
            && volume.read("usr/sbin/palera1nd").is_ok_and(|t| t == b"../../../payload");
        if fits {
            found.push(image);
        }
    }
    match found.as_slice() {
        [one] => Ok(one),
        [] => Err(format("this palera1n has no overlay the installer understands")),
        _ => Err(format("this palera1n has more than one overlay")),
    }
}

struct Image {
    name: String,
    created: u32,
    modified: u32,
    finder: [u8; 32],
    size: u64,
    entries: Vec<Entry>,
}

fn open(image: &[u8]) -> Result<Image> {
    let disk = udif::read(image)?;
    let mut volume = Volume::open(disk.as_slice(), 0)?;
    let header = &disk[1024..1536];
    let be32 = |at: usize| u32::from_be_bytes(header[at..at + 4].try_into().unwrap());
    Ok(Image {
        name: volume.name()?,
        created: be32(16),
        modified: be32(20),
        finder: header[80..112].try_into().unwrap(),
        size: disk.len() as u64,
        entries: volume.entries()?,
    })
}

fn close(image: Image, volume_id: [u8; 8], segment: [u8; 16]) -> Result<Vec<u8>> {
    let mut finder = image.finder;
    finder[24..32].copy_from_slice(&volume_id);
    let options = hfs_write::Options {
        name: image.name,
        block_size: 4096,
        created: image.created,
        modified: image.modified,
        finder,
        min_size: image.size,
        slack: 1 << 20,
    };
    let disk = hfs_write::write(&image.entries, &options)?;
    Ok(udif::write(&disk, &udif::WriteOptions { name: PARTITION, segment_id: segment })?)
}

fn root_owned(mode: u16, modified: u32) -> Meta {
    Meta { owner: 0, group: 0, mode, created: modified, modified, attributes_modified: modified, accessed: modified, ..Meta::default() }
}

fn plist_bytes(value: &Value) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    value.to_writer_xml(&mut out).map_err(|e| format(format!("plist: {e}")))?;
    Ok(out)
}

fn read_plist(entries: &[Entry], path: &str) -> Result<plist::Dictionary> {
    let entry = entries.iter().find(|e| e.path == path).ok_or_else(|| format(format!("the overlay has no {path}")))?;
    let Kind::File(data) = &entry.kind else { return Err(format(format!("{path} is not a file"))) };
    Value::from_reader(std::io::Cursor::new(data))
        .ok()
        .and_then(Value::into_dictionary)
        .ok_or_else(|| format(format!("{path} is not a property list")))
}

/// Puts a file in place of whatever is at `path`, adding missing folders.
fn put(entries: &mut Vec<Entry>, path: &str, data: Vec<u8>, mode: u16, time: u32) {
    let mut folder = String::new();
    for part in path.trim_start_matches('/').split('/').collect::<Vec<_>>().split_last().unwrap().1 {
        folder.push('/');
        folder.push_str(part);
        if !entries.iter().any(|e| e.path == folder) {
            entries.push(Entry { path: folder.clone(), meta: root_owned(0o755, time), kind: Kind::Folder });
        }
    }
    entries.retain(|e| e.path != path);
    entries.push(Entry { path: path.to_owned(), meta: root_owned(mode, time), kind: Kind::File(data) });
}

/// The helper's launchd job.
fn job() -> Value {
    let mut d = plist::Dictionary::new();
    d.insert("Label".into(), LABEL.into());
    d.insert("ProgramArguments".into(), Value::Array(vec![format!("{BINPACK}{HELPER}").into()]));
    d.insert("RunAtLoad".into(), true.into());
    d.insert("KeepAlive".into(), true.into());
    d.insert("ThrottleInterval".into(), 30.into());
    d.insert("UserName".into(), "root".into());
    d.insert("GroupName".into(), "wheel".into());
    d.insert("ProcessType".into(), "Interactive".into());
    d.insert("AbandonProcessGroup".into(), true.into());
    d.insert("StandardOutPath".into(), "/cores/orchard-companion.log".into());
    d.insert("StandardErrorPath".into(), "/cores/orchard-companion.err".into());
    // Match resize-apfs's helper plist so iPadOS Jetsam does not kill the
    // daemon at its default unlisted-daemon cap (~18 MB) during long shrinks.
    let mut jetsam = plist::Dictionary::new();
    jetsam.insert("JetsamPriority".into(), 160.into());
    jetsam.insert("JetsamMemoryLimit".into(), 256.into());
    d.insert("JetsamProperties".into(), Value::Dictionary(jetsam));
    Value::Dictionary(d)
}

/// What an overlay carries in place of palera1n's loader app: an app, its
/// root helper with the launchd job that keeps it running, and the entry
/// program palera1n's daemon job starts.
pub struct Payload<'a> {
    /// The app bundle's files: path inside the bundle, contents, mode.
    pub app: &'a [(String, Vec<u8>, u16)],
    /// The app's executable, a path inside the bundle.
    pub app_executable: &'a str,
    /// The tvOS app in place of palera1n's TV loader app, as `app` and
    /// `app_executable`; none leaves palera1n's as it is.
    pub tv_app: Option<(&'a [(String, Vec<u8>, u16)], &'a str)>,
    /// The helper and the entry program, each with its path in the overlay.
    pub helper: (&'a str, &'a [u8]),
    pub entry: (&'a str, &'a [u8]),
    /// The helper's launchd job: its path in the overlay and the plist.
    pub job: (&'a str, Vec<u8>),
    /// More files: path, contents, mode.
    pub files: Vec<(&'a str, Vec<u8>, u16)>,
    /// A picture in place of palera1n's boot screen.
    pub boot_screen: Option<&'a [u8]>,
}

/// The overlay for this palera1n and companion.
pub fn build(palera1n: &[u8], companion: &Companion, identity: &Identity) -> Result<Vec<u8>> {
    let payload = Payload {
        app: &companion.app,
        app_executable: &companion.app_executable,
        tv_app: companion.tv_app.as_ref().map(|(files, executable)| (files.as_slice(), executable.as_str())),
        helper: (HELPER, &companion.helper),
        entry: (ENTRY, &companion.entry),
        job: (JOB, plist_bytes(&job())?),
        files: vec![
            (TOKEN, identity.token_hex().into_bytes(), 0o600),
            (SYSTEM, orchard_flow::system_name().as_bytes().to_vec(), 0o644),
        ],
        boot_screen: Some(BOOT_SCREEN),
    };
    build_with(palera1n, &payload, identity)
}

/// The overlay for this palera1n with `payload` in it.
pub fn build_with(palera1n: &[u8], companion: &Payload, identity: &Identity) -> Result<Vec<u8>> {
    let mut outer = open(binpack(palera1n)?)?;
    let time = outer.modified;
    // The inner images: only the companion's app, under the loader's name.
    let loader = inner_image(&outer.entries, "loader.dmg", LOADER_APP, (companion.app, companion.app_executable), time, (identity.volumes[1], identity.segments[1]))?;
    let tv_loader = match companion.tv_app {
        Some(app) => Some(inner_image(&outer.entries, "tvloader.dmg", TV_LOADER_APP, app, time, (identity.volumes[2], identity.segments[2]))?),
        None => None,
    };

    // The outer image.
    let entries = &mut outer.entries;
    put(entries, "/loader.dmg", loader, 0o644, time);
    if let Some(tv_loader) = tv_loader {
        put(entries, "/tvloader.dmg", tv_loader, 0o644, time);
    }
    if let Some(picture) = companion.boot_screen {
        put(entries, BOOT_IMAGE, picture.to_vec(), 0o644, time);
    }
    put(entries, companion.helper.0, companion.helper.1.to_vec(), 0o755, time);
    put(entries, companion.entry.0, companion.entry.1.to_vec(), 0o755, time);
    for (path, data, mode) in &companion.files {
        put(entries, path, data.clone(), *mode, time);
    }
    put(entries, companion.job.0, companion.job.1.clone(), 0o644, time);
    let mut daemon = read_plist(entries, "/Library/LaunchDaemons/palera1nd.plist")?;
    let program = format!("{BINPACK}{}", companion.entry.0);
    daemon.insert("Program".into(), program.clone().into());
    daemon.insert("ProgramArguments".into(), Value::Array(vec![program.into()]));
    daemon.insert("RunAtLoad".into(), true.into());
    put(entries, "/Library/LaunchDaemons/palera1nd.plist", plist_bytes(&Value::Dictionary(daemon))?, 0o644, time);
    let listeners: Vec<String> = entries
        .iter()
        .filter_map(|e| {
            let name = e.path.strip_prefix(DAEMONS)?.strip_prefix('/')?;
            let listener = ["dropbear-", "telnetd", "debug-shell"].iter().any(|p| name.starts_with(p));
            (listener && name.ends_with(".plist") && !name.contains('/')).then(|| e.path.clone())
        })
        .collect();
    for path in listeners {
        let mut job = read_plist(entries, &path)?;
        job.insert("Disabled".into(), true.into());
        job.remove("Sockets");
        put(entries, &path, plist_bytes(&Value::Dictionary(job))?, 0o644, time);
    }
    close(outer, identity.volumes[0], identity.segments[0])
}

/// The overlay's loader image `image` with only `app` (files, executable) in
/// it, as the app palera1n's boot code registers at `app_path`.
fn inner_image(outer: &[Entry], image: &str, app_path: &str, (files, executable): (&[(String, Vec<u8>, u16)], &str), time: u32, (volume, segment): ([u8; 8], [u8; 16])) -> Result<Vec<u8>> {
    let loader = match outer.iter().find(|e| e.path.strip_prefix('/') == Some(image)).map(|e| &e.kind) {
        Some(Kind::File(data)) => data.clone(),
        _ => return Err(format(format!("the overlay has no {image}"))),
    };
    let mut inner = open(&loader)?;
    let root = inner.entries.iter().find(|e| e.path == "/").cloned().ok_or_else(|| format(format!("{image} has no root")))?;
    inner.entries = vec![root, Entry { path: app_path.into(), meta: root_owned(0o755, time), kind: Kind::Folder }];
    if !files.iter().any(|(p, _, _)| *p == executable) {
        return Err(format("the app has no executable"));
    }
    for (path, data, mode) in files {
        if path.is_empty() || path.starts_with('/') || path.split('/').any(|p| p.is_empty() || p == "." || p == "..") {
            return Err(format(format!("not a plain path in the app: {path}")));
        }
        let mode = if *path == executable { mode | 0o755 } else { *mode };
        put(&mut inner.entries, &format!("{app_path}/{path}"), data.clone(), mode & 0o7777, time);
    }
    close(inner, volume, segment)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn palera1n() -> Option<Vec<u8>> {
        // The Linux arm64 build in the installer-app folder, when present,
        // else an executable with an overlay laid out like palera1n's.
        let tgz = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../installer-app/palera1n-linux-arm64.tar.gz");
        let real = orchard_flow::assets::palera1n_pin("linux", "aarch64").and_then(|pin| crate::tools::executable(&tgz, pin).ok());
        Some(real.unwrap_or_else(like_palera1n))
    }

    /// An executable carrying an overlay as palera1n's is laid out: the
    /// loader images (iPadOS's and tvOS's), palera1n's daemon and listener
    /// jobs, its boot screen.
    fn like_palera1n() -> Vec<u8> {
        let meta = |mode| root_owned(mode, 100);
        let folder = |path: &str| Entry { path: path.into(), meta: meta(0o755), kind: Kind::Folder };
        let image = |entries: &[Entry], segment| {
            let options = hfs_write::Options { name: "Test".into(), block_size: 4096, created: 1, modified: 2, finder: [0; 32], min_size: 0, slack: 0 };
            udif::write(&hfs_write::write(entries, &options).unwrap(), &udif::WriteOptions { name: PARTITION, segment_id: [segment; 16] }).unwrap()
        };
        let loader = |app: &str| {
            let entries = [folder("/"), folder(app), Entry { path: format!("{app}/Info.plist"), meta: meta(0o644), kind: Kind::File(app.as_bytes().to_vec()) }];
            image(&entries, app.len() as u8)
        };
        let job = |label: &str, sockets: bool| {
            let mut d = plist::Dictionary::new();
            d.insert("Label".into(), label.into());
            d.insert("ProgramArguments".into(), Value::Array(vec!["/cores/binpack/usr/sbin/palera1nd".into()]));
            if sockets {
                d.insert("Sockets".into(), Value::Dictionary(plist::Dictionary::new()));
            }
            plist_bytes(&Value::Dictionary(d)).unwrap()
        };
        let file = |path: &str, data: Vec<u8>| Entry { path: path.into(), meta: meta(0o644), kind: Kind::File(data) };
        let entries = vec![
            folder("/"),
            file("/loader.dmg", loader("/palera1nLoader.app")),
            file("/tvloader.dmg", loader("/palera1nLoaderTV.app")),
            folder("/Library"),
            folder("/Library/LaunchDaemons"),
            file("/Library/LaunchDaemons/palera1nd.plist", job("in.palera.palera1nd", false)),
            file("/Library/LaunchDaemons/dropbear-2.plist", job("dropbear-2", true)),
            file("/Library/LaunchDaemons/telnetd.plist", job("telnetd", true)),
            folder("/usr"),
            folder("/usr/sbin"),
            Entry { path: "/usr/sbin/palera1nd".into(), meta: meta(0o755), kind: Kind::Symlink(b"../../../payload".to_vec()) },
            folder("/usr/share"),
            file(BOOT_IMAGE, b"palera1n's boot screen".to_vec()),
        ];
        let mut executable = b"\xcf\xfa\xed\xfe palera1n".to_vec();
        executable.extend(image(&entries, 1));
        executable.extend(b"more of palera1n");
        executable
    }

    fn companion() -> Companion {
        Companion {
            app: vec![
                ("Info.plist".into(), b"<plist/>".to_vec(), 0o644),
                ("OrchardCompanion".into(), b"\xcf\xfa\xed\xfe app".to_vec(), 0o644),
                ("Assets/icon.png".into(), vec![1, 2, 3], 0o644),
            ],
            app_executable: "OrchardCompanion".into(),
            helper: b"\xcf\xfa\xed\xfe helper".to_vec(),
            entry: b"\xcf\xfa\xed\xfe entry".to_vec(),
            tv_app: Some((vec![("Info.plist".into(), b"<plist/>".to_vec(), 0o644), ("OrchardCompanion".into(), b"\xcf\xfa\xed\xfe tv app".to_vec(), 0o644)], "OrchardCompanion".into())),
            ramdisk: None,
        }
    }

    fn file(entries: &[Entry], path: &str) -> (Vec<u8>, Meta) {
        let e = entries.iter().find(|e| e.path == path).unwrap_or_else(|| panic!("{path} missing"));
        match &e.kind {
            Kind::File(d) | Kind::Symlink(d) => (d.clone(), e.meta),
            Kind::Folder => panic!("{path} is a folder"),
        }
    }

    #[test]
    fn the_overlay_carries_the_companion_and_nothing_listens() {
        let Some(palera1n) = palera1n() else { return };
        let identity = Identity::random();
        let image = build(&palera1n, &companion(), &identity).unwrap();
        let outer = open(&image).unwrap();
        let original = open(binpack(&palera1n).unwrap()).unwrap();
        let e = &outer.entries;

        assert_eq!(file(e, HELPER).0, companion().helper);
        assert_eq!(file(e, HELPER).1.mode & 0o7777, 0o755);
        let (token, meta) = file(e, TOKEN);
        assert_eq!((token, meta.mode & 0o777, meta.owner), (identity.token_hex().into_bytes(), 0o600, 0));
        let daemon = read_plist(e, "/Library/LaunchDaemons/palera1nd.plist").unwrap();
        assert_eq!(daemon["Program"].as_string(), Some("/cores/binpack/usr/libexec/orchard-companion-entry"));
        assert_eq!(file(e, "/usr/sbin/palera1nd").0, b"../../../payload", "palera1n's daemon stays");
        assert_eq!(file(e, BOOT_IMAGE).0, BOOT_SCREEN, "Orchard's boot screen in place of palera1n's");
        let listeners: Vec<_> = e.iter().filter(|x| x.path.starts_with("/Library/LaunchDaemons/dropbear-") || x.path.ends_with("/telnetd.plist")).collect();
        assert!(!listeners.is_empty());
        for x in listeners {
            let job = read_plist(e, &x.path).unwrap();
            assert_eq!(job.get("Disabled").and_then(Value::as_boolean), Some(true));
            assert!(!job.contains_key("Sockets"));
        }
        // Everything else is palera1n's, unchanged.
        let changed = ["/loader.dmg", "/tvloader.dmg", "/Library/LaunchDaemons/palera1nd.plist", BOOT_IMAGE];
        for o in &original.entries {
            let disabled = o.path.starts_with("/Library/LaunchDaemons/") && ["dropbear-", "telnetd", "debug-shell"].iter().any(|p| o.path[23..].starts_with(p));
            if changed.contains(&o.path.as_str()) || disabled || o.kind == Kind::Folder {
                continue;
            }
            let now = e.iter().find(|x| x.path == o.path).unwrap_or_else(|| panic!("{} lost", o.path));
            assert_eq!(now, o, "{} changed", o.path);
        }
        assert_ne!(outer.finder[24..32], original.finder[24..32], "a new volume identity");

        let inner = open(&file(e, "/loader.dmg").0).unwrap();
        let paths: Vec<&str> = inner.entries.iter().map(|x| x.path.as_str()).collect();
        assert_eq!(paths, ["/", "/palera1nLoader.app", "/palera1nLoader.app/Assets", "/palera1nLoader.app/Assets/icon.png", "/palera1nLoader.app/Info.plist", "/palera1nLoader.app/OrchardCompanion"]);
        assert_eq!(file(&inner.entries, "/palera1nLoader.app/OrchardCompanion").1.mode & 0o777, 0o755);
        assert!(inner.entries.iter().all(|x| x.meta.owner == 0 && x.meta.group == 0));

        // tvOS mounts the TV loader image (its boot stops without it,
        // tools#226) and registers the app at palera1n's TV loader path.
        let tv = open(&file(e, "/tvloader.dmg").0).unwrap();
        let paths: Vec<&str> = tv.entries.iter().map(|x| x.path.as_str()).collect();
        assert_eq!(paths, ["/", "/palera1nLoaderTV.app", "/palera1nLoaderTV.app/Info.plist", "/palera1nLoaderTV.app/OrchardCompanion"]);
        let (app, meta) = file(&tv.entries, "/palera1nLoaderTV.app/OrchardCompanion");
        assert_eq!((app.as_slice(), meta.mode & 0o777), (&b"\xcf\xfa\xed\xfe tv app"[..], 0o755));
        assert!(tv.entries.iter().all(|x| x.meta.owner == 0 && x.meta.group == 0));
        assert_ne!(tv.finder[24..32], inner.finder[24..32], "each image has its own identity");
    }

    /// A companion published before it had a tvOS app leaves palera1n's TV
    /// loader as it is: tvOS still boots with it (tools#226).
    #[test]
    fn without_a_tv_app_palera1ns_tv_loader_stays() {
        let Some(palera1n) = palera1n() else { return };
        let image = build(&palera1n, &Companion { tv_app: None, ..companion() }, &Identity::random()).unwrap();
        let original = open(binpack(&palera1n).unwrap()).unwrap();
        assert_eq!(file(&open(&image).unwrap().entries, "/tvloader.dmg"), file(&original.entries, "/tvloader.dmg"));
    }

    #[test]
    fn the_tv_app_needs_its_executable() {
        let Some(palera1n) = palera1n() else { return };
        let tv_app = Some((vec![("Info.plist".to_owned(), b"<plist/>".to_vec(), 0o644)], "OrchardCompanion".to_owned()));
        assert!(build(&palera1n, &Companion { tv_app, ..companion() }, &Identity::random()).is_err());
    }

    #[test]
    fn the_archive_holds_the_built_companion() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("OrchardCompanion.app");
        std::fs::create_dir_all(app.join("Fonts")).unwrap();
        let mut info = Vec::new();
        plist::to_writer_xml(&mut info, &plist::Value::Dictionary([("CFBundleExecutable".to_owned(), plist::Value::from("OrchardCompanion"))].into_iter().collect())).unwrap();
        std::fs::write(app.join("Info.plist"), &info).unwrap();
        std::fs::write(app.join("OrchardCompanion"), b"app").unwrap();
        std::fs::write(app.join("Fonts/a.ttf"), b"font").unwrap();
        let tv = dir.path().join(TV_APP_DIR);
        std::fs::create_dir_all(&tv).unwrap();
        std::fs::write(tv.join("Info.plist"), &info).unwrap();
        std::fs::write(tv.join("OrchardCompanion"), b"tv app").unwrap();
        std::fs::write(dir.path().join("orchard-companion"), b"helper").unwrap();
        std::fs::write(dir.path().join("orchard-companion-entry"), b"entry").unwrap();
        let built = Companion::from_dir(dir.path()).unwrap();
        let archived = Companion::from_archive(&crate::companion_asset::archive_of_dir(dir.path()).unwrap()).unwrap();
        assert_eq!((&archived.helper, &archived.entry, &archived.app_executable), (&built.helper, &built.entry, &built.app_executable));
        let names = |c: &Companion| c.app.iter().map(|(p, d, _)| (p.clone(), d.clone())).collect::<Vec<_>>();
        assert_eq!(names(&archived), names(&built));
        let tv_names = |c: &Companion| c.tv_app.as_ref().map(|(files, executable)| (files.iter().map(|(p, d, _)| (p.clone(), d.clone())).collect::<Vec<_>>(), executable.clone()));
        assert_eq!(tv_names(&archived), tv_names(&built));
        assert_eq!(tv_names(&built), Some((vec![("Info.plist".to_owned(), info.clone()), ("OrchardCompanion".to_owned(), b"tv app".to_vec())], "OrchardCompanion".to_owned())));
        assert!(Companion::from_archive(&[]).is_err());
    }

    #[test]
    fn app_paths_must_be_plain() {
        let Some(palera1n) = palera1n() else { return };
        let mut bad = companion();
        bad.app.push(("../escape".into(), vec![], 0o644));
        assert!(build(&palera1n, &bad, &Identity::random()).is_err());
    }

    #[test]
    fn the_helper_job_sets_jetsam_properties() {
        let dict = job().into_dictionary().expect("job plist dictionary");
        let jetsam = dict.get("JetsamProperties").and_then(Value::as_dictionary).expect("JetsamProperties");
        assert_eq!(jetsam.get("JetsamPriority").and_then(Value::as_signed_integer), Some(160));
        assert_eq!(jetsam.get("JetsamMemoryLimit").and_then(Value::as_signed_integer), Some(256));
    }
}
