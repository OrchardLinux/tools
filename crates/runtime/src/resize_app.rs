//! Resize APFS, the app that resizes iPadOS on the device itself: the
//! newest release of OrchardLinux/resize-apfs, fetched and kept in the
//! cache, and the overlay palera1n boots iPadOS with to carry it.
//!
//! The overlay is the one resize-apfs's own `build-overlay.py` makes: the
//! app in place of palera1n's loader app, its helper with its launchd job
//! (writes allowed), and its entry program in palera1n's daemon job.
use crate::exec::Executor;
use crate::overlay::{self, Identity, Payload};
use orchard_boards::data::archive::Archive;
use orchard_boards::release::Receipt;
use orchard_cache::{http, Code, Context, Error, Result};
use plist::Value;
use std::path::PathBuf;
use std::time::Duration;

/// Redirects to the newest release's page, whose last part is its tag. The
/// release pages, not GitHub's API: the API allows 60 unauthenticated
/// requests an hour per address and then answers 403.
const LATEST: &str = "https://github.com/OrchardLinux/resize-apfs/releases/latest";
const DOWNLOAD: &str = "https://github.com/OrchardLinux/resize-apfs/releases/download";
const TIMEOUT: Duration = Duration::from_secs(30);
/// The app's members in the release, below its top folder.
const APP: &str = "out/device/ResizeAPFS.app/";
const HELPER: &str = "out/device/resize-helper";
const OLDER_APP: &str = "out/device-ios12/ResizeAPFS.app/";
const OLDER_HELPER: &str = "out/device-ios12/resize-helper";
const ACCESS: &str = "out/device/access/";
/// The app's part for Amethyst (iOS 12 and 13), with Amethyst's executable
/// built from its source in `host/`.
const AMETHYST_ACCESS: &str = "out/device-ios12/access/";
const AMETHYST_HOST: &str = "host/Amethyst";
const ENTRY: &str = "out/device/resize-overlay-entry";
/// The helper's launchd job: the one property list in the release's Device
/// folder. Its file name is the one the release's entry program loads.
const JOBS: &str = "Device/";
/// The most one member may unpack to.
const MEMBER: u64 = 64 << 20;

/// A release of the app, unpacked.
pub struct App {
    pub version: String,
    files: Vec<(String, Vec<u8>, u16)>,
    executable: String,
    helper: Vec<u8>,
    entry: Vec<u8>,
    job: Vec<u8>,
    /// The job's file name, as the release's entry program loads it.
    job_name: String,
    /// The build for iOS 12 to 14, where the release has one.
    pub older: Option<Older>,
    /// The app's part for the route without DFU, where the release has one.
    pub access: Option<Access>,
    /// The same for Amethyst (iOS 12 and 13), where the release has one.
    pub amethyst: Option<Access>,
}

/// What goes into the pinned Dopamine or Amethyst app to make it Resize
/// APFS: the library with the app's interface, its Info.plist to take names,
/// icon and fonts from, and its resources (the helper among them).
pub struct Access {
    pub info: Vec<u8>,
    pub library: Vec<u8>,
    /// Path below the app bundle and contents.
    pub resources: Vec<(String, Vec<u8>)>,
    /// Amethyst's executable built from its source, in place of the
    /// official stripped one; None for Dopamine.
    pub host: Option<Vec<u8>>,
}

/// The app and its helper as built for iOS 12 to 14, which the checkra1n
/// route copies onto the device for one session.
pub struct Older {
    /// The app bundle's files: path inside the bundle and contents.
    pub app: Vec<(String, Vec<u8>)>,
    pub helper: Vec<u8>,
}

fn format(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message.into()).context("the Resize APFS release")
}

fn get(url: &str, limit: u64) -> Result<Vec<u8>> {
    let network = |e: ureq::Error| Error::new(Code::Network, e.to_string()).context(url);
    let mut response = http::agent(url, TIMEOUT)?.get(url).call().map_err(network)?;
    response.body_mut().with_config().limit(limit).read_to_vec().map_err(network)
}

/// The tag in the address the newest release's page redirects to.
fn tag_of(location: &str) -> Option<String> {
    let tag = location.trim_end_matches('/').rsplit_once("/releases/tag/")?.1;
    (!tag.is_empty() && tag.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))).then(|| tag.to_owned())
}

/// The newest release: its version, and its ZIP with the checksum the
/// release publishes beside it (`ResizeAPFS-<tag>.zip` and `.zip.sha256`).
fn newest() -> Result<(String, Receipt)> {
    let network = |e: ureq::Error| Error::new(Code::Network, e.to_string()).context(LATEST);
    orchard_cache::guard::refuse(&format!("reading {LATEST}"))?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .timeout_global(Some(TIMEOUT))
        .build()
        .into();
    let response = agent.get(LATEST).call().map_err(network)?;
    let location = response.headers().get("Location").and_then(|v| v.to_str().ok()).ok_or_else(|| format("no newest release"))?;
    let version = tag_of(location).ok_or_else(|| format(format!("no release tag in {location}")))?;
    let zip = format!("{DOWNLOAD}/{version}/ResizeAPFS-{version}.zip");
    let sums = String::from_utf8(get(&format!("{zip}.sha256"), 4096)?).map_err(|_| format("the checksum is not text"))?;
    let sha256 = sums.split_whitespace().next().filter(|h| h.len() == 64).ok_or_else(|| format("the checksum is not a SHA-256"))?;
    let bytes = orchard_cache::source::Source::size(&http::Http::probe(&zip, TIMEOUT)?);
    Ok((version, Receipt { url: zip, bytes, sha256: sha256.to_owned(), expanded_bytes: None }))
}

/// The newest release of the app, downloaded once and checked.
pub fn latest(executor: &Executor) -> Result<App> {
    let (version, receipt) = newest().context("looking up the newest Resize APFS")?;
    let zip = std::fs::read(executor.download(&receipt)?)?;
    let mut archive = Archive::open(zip)?;
    let names: Vec<String> = archive.entries().map(|e| e.name.clone()).collect();
    // Everything is below one folder named after the release.
    let top = names.first().and_then(|n| n.split_once('/')).map(|(top, _)| format!("{top}/")).ok_or_else(|| format("an empty ZIP"))?;
    let mut read = |name: &str| archive.read(&format!("{top}{name}"), MEMBER);
    let job_name = names
        .iter()
        .filter_map(|n| n.strip_prefix(&top)?.strip_prefix(JOBS))
        .find(|n| n.ends_with(".plist") && !n.contains('/'))
        .ok_or_else(|| format("no launch daemon for the helper"))?
        .to_owned();
    let (helper, entry, job) = (read(HELPER)?, read(ENTRY)?, read(&format!("{JOBS}{job_name}"))?);
    let mut files = Vec::new();
    for name in &names {
        if let Some(path) = name.strip_prefix(&top).and_then(|n| n.strip_prefix(APP)).filter(|p| !p.is_empty() && !p.ends_with('/')) {
            files.push((path.to_owned(), read(&format!("{APP}{path}"))?, 0o644));
        }
    }
    let mut older_app = Vec::new();
    for name in &names {
        if let Some(path) = name.strip_prefix(&top).and_then(|n| n.strip_prefix(OLDER_APP)).filter(|p| !p.is_empty() && !p.ends_with('/')) {
            older_app.push((path.to_owned(), read(&format!("{OLDER_APP}{path}"))?));
        }
    }
    let older = match older_app.is_empty() {
        true => None,
        false => Some(Older { app: older_app, helper: read(OLDER_HELPER)? }),
    };
    let has = |name: &str| names.iter().any(|n| n.strip_prefix(&top) == Some(name));
    let mut part = |prefix: &str, host: Option<&str>| -> Result<Option<Access>> {
        if !has(&format!("{prefix}ResizeAccess.dylib")) || host.is_some_and(|h| !has(&format!("{prefix}{h}"))) {
            return Ok(None);
        }
        let mut resources = Vec::new();
        for name in &names {
            if let Some(path) = name.strip_prefix(&top).and_then(|n| n.strip_prefix(prefix)).and_then(|n| n.strip_prefix("Resources/")).filter(|p| !p.is_empty() && !p.ends_with('/')) {
                resources.push((path.to_owned(), read(&format!("{prefix}Resources/{path}"))?));
            }
        }
        let host = match host {
            Some(h) => Some(read(&format!("{prefix}{h}"))?),
            None => None,
        };
        Ok(Some(Access { info: read(&format!("{prefix}Info.plist"))?, library: read(&format!("{prefix}ResizeAccess.dylib"))?, resources, host }))
    };
    let access = part(ACCESS, None)?;
    let amethyst = part(AMETHYST_ACCESS, Some(AMETHYST_HOST))?;
    let info = files.iter().find(|(p, _, _)| p == "Info.plist").ok_or_else(|| format("the app has no Info.plist"))?;
    let executable = Value::from_reader(std::io::Cursor::new(&info.1))
        .ok()
        .and_then(|v| v.as_dictionary()?.get("CFBundleExecutable")?.as_string().map(str::to_owned))
        .ok_or_else(|| format("the app names no executable"))?;
    Ok(App { version, files, executable, helper, entry, job, job_name, older, access, amethyst })
}

impl App {
    /// The overlay that carries the app, made from the palera1n that will
    /// boot iPadOS with it (the one this run starts), written into the cache.
    pub fn overlay(&self, executor: &Executor) -> Result<PathBuf> {
        let (pin, release) = crate::flags::palera1n_pin().ok_or_else(|| Error::new(Code::NotFound, "palera1n publishes no build for this computer"))?;
        let receipt = Receipt { url: format!("{release}/{}", pin.asset), bytes: pin.size, sha256: pin.sha256.into(), expanded_bytes: None };
        let palera1n = &crate::tools::executable(&executor.download(&receipt)?, pin)?[..];
        // The helper may change the storage: the app asks before it does.
        let mut job = Value::from_reader(std::io::Cursor::new(&self.job)).map_err(|_| format("the helper's job is not a property list"))?;
        let arguments = job
            .as_dictionary_mut()
            .and_then(|d| d.get_mut("ProgramArguments"))
            .and_then(Value::as_array_mut)
            .ok_or_else(|| format("the helper's job has no arguments"))?;
        arguments.push("--allow-writes".into());
        let mut bytes = Vec::new();
        job.to_writer_xml(&mut bytes).map_err(|e| format(e.to_string()))?;
        let job_path = format!("/Library/LaunchDaemons/{}", self.job_name);
        let payload = Payload {
            app: &self.files,
            app_executable: &self.executable,
            tv_app: None,
            helper: ("/usr/libexec/resize-helper", &self.helper),
            entry: ("/usr/libexec/resize-overlay-entry", &self.entry),
            job: (&job_path, bytes),
            files: Vec::new(),
            boot_screen: Some(overlay::BOOT_SCREEN),
        };
        let image = overlay::build_with(palera1n, &payload, &Identity::random())?;
        let dir = executor.cache().join("overlays");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("resize-apfs-{}.dmg", self.version));
        std::fs::write(&path, image)?;
        Ok(path)
    }
}

#[cfg(test)]
mod lookup_tests {
    use super::*;

    #[test]
    fn the_tag_comes_from_the_release_page_address() {
        assert_eq!(tag_of("https://github.com/OrchardLinux/resize-apfs/releases/tag/v0.5.1").as_deref(), Some("v0.5.1"));
        assert_eq!(tag_of("https://github.com/OrchardLinux/resize-apfs/releases/tag/v0.5.1/").as_deref(), Some("v0.5.1"));
        assert_eq!(tag_of("https://github.com/OrchardLinux/resize-apfs/releases"), None);
        assert_eq!(tag_of("https://github.com/OrchardLinux/resize-apfs/releases/tag/"), None);
        assert_eq!(tag_of("https://github.com/OrchardLinux/resize-apfs/releases/tag/../x?y"), None);
    }

    /// Against GitHub: `cargo test -p orchard-runtime -- --ignored newest_release`.
    #[test]
    #[ignore]
    fn newest_release_is_found_without_the_api() {
        let (version, receipt) = newest().unwrap();
        assert!(version.starts_with('v'), "{version}");
        assert!(receipt.bytes > 1 << 20 && receipt.sha256.len() == 64, "{receipt:?}");
    }
}
