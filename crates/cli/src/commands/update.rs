//! `update`: replaces this program with its latest release, the one
//! `install.sh` installs (or, with `--dev`, the newest build of main),
//! checked against the published checksums:
//! - the command line on its own: its file (orchard-macos, orchard-linux-<arch>);
//! - Orchard, the app, on macOS: the whole Orchard.app, built for this Mac
//!   (Orchard-macOS-arm64.zip, Orchard-macOS-x86_64.zip);
//! - Orchard, the app, on Linux: its program, desktop entry and icons
//!   (Orchard-linux-<arch>.tar.gz).
//!
//! The app's window also looks for a newer release when it starts
//! ([`in_background`]) and puts it in place for its next start.
use crate::args::Global;
use crate::output::{Output, Report};
use crate::Program;
use orchard_build::published;
use orchard_cache::store;
use orchard_cache::{Code, Context, Error, Result};
use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Where the latest release is published: `install.sh` reads the same.
const RELEASE: &str = "https://github.com/OrchardLinux/tools/releases/latest/download";
/// Where the newest build of main is published (`--dev`).
const DEV: &str = "https://github.com/OrchardLinux/tools/releases/download/dev";
/// Where install.sh is: how to get the app (`orchard app` in the command line on its own).
const INSTALL: &str = "curl -fsSL https://github.com/OrchardLinux/tools/releases/latest/download/install.sh | sh";
/// The commit this program was built from, in a published build.
const BUILT_FROM: Option<&str> = option_env!("ORCHARD_BUILD");
/// The largest download taken: the app is tens of MB.
const LIMIT: u64 = 512 << 20;

/// The published file for this program on this computer, as `install.sh`
/// names it.
fn asset(program: Program) -> Option<String> {
    let arch = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", _) => None,
        ("linux", arch @ ("x86_64" | "aarch64")) => Some(arch),
        _ => return None,
    };
    Some(match (program, arch) {
        (Program::Cli, None) => "orchard-macos".into(),
        (Program::Cli, Some(arch)) => format!("orchard-linux-{arch}"),
        (Program::App, None) => format!("Orchard-macOS-{}.zip", mac_arch()),
        (Program::App, Some(arch)) => format!("Orchard-linux-{arch}.tar.gz"),
    })
}

/// The Mac's kind as the app's downloads name it. An Intel build that
/// Rosetta runs takes Apple silicon's: the update makes it native.
fn mac_arch() -> &'static str {
    let translated = || {
        Command::new("/usr/sbin/sysctl").args(["-n", "sysctl.proc_translated"]).output().is_ok_and(|o| o.stdout.trim_ascii() == b"1")
    };
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        _ if translated() => "arm64",
        _ => "x86_64",
    }
}

/// The program's name as people see it.
fn name(program: Program) -> &'static str {
    match program {
        Program::Cli => "orchard",
        Program::App => "Orchard",
    }
}

#[derive(Serialize)]
struct Updated {
    /// The program (or app) that was replaced, or would have been.
    path: String,
    /// The commit it was built from, where a published build says.
    from: Option<&'static str>,
    /// The commit of the newest build.
    to: String,
    /// False: it was the newest already.
    changed: bool,
    /// The release it now is, or already was (none for a dev build).
    version: Option<String>,
    #[serde(skip)]
    program: Option<Program>,
}

impl Report for Updated {
    fn human(&self) -> Vec<u8> {
        let short = |commit: &str| commit.get(..12).unwrap_or(commit).to_owned();
        let name = name(self.program.unwrap_or(Program::Cli));
        let have = orchard_version::get();
        if let Some(version) = &self.version {
            return match self.changed {
                true => format!("{name} {version} is installed (was {have})\n"),
                false => format!("{name} {have} is the newest release already\n"),
            }
            .into_bytes();
        }
        match self.changed {
            true => format!("{} is now the build of {}\n", self.path, short(&self.to)),
            false => format!("{} is the newest build already ({})\n", self.path, short(&self.to)),
        }
        .into_bytes()
    }
}

/// Whether version `have` is at least `want` ("0.10.0" > "0.9.3").
fn at_least(have: &str, want: &str) -> bool {
    let parts = |v: &str| v.split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    let (have, want) = (parts(have), parts(want));
    for i in 0..have.len().max(want.len()) {
        let (h, w) = (have.get(i).copied().unwrap_or(0), want.get(i).copied().unwrap_or(0));
        if h != w {
            return h > w;
        }
    }
    true
}

/// Whether `path` is a build in a source checkout, which is rebuilt, not
/// replaced.
fn built_here(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str() == "target")
}

/// The app bundle a program inside `…/X.app/Contents/MacOS/` belongs to.
fn bundle_of(program: &Path) -> Option<PathBuf> {
    let macos = program.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    (macos.file_name()? == "MacOS" && contents.file_name()? == "Contents" && app.extension()? == "app").then(|| app.to_owned())
}

/// What is replaced, and from which published file.
struct Target {
    program: Program,
    /// The program's file, or the app bundle on macOS.
    path: PathBuf,
    asset: String,
}

fn target() -> Result<Target> {
    let program = crate::program();
    let asset = asset(program).ok_or_else(|| Error::new(Code::Unsupported, "no build is published for this computer"))?;
    let exe = std::env::current_exe()?.canonicalize()?;
    if built_here(&exe) {
        return Err(Error::new(Code::Refused, format!("{} was built in a source checkout", exe.display())).hint("build it again with cargo; update replaces an installed program"));
    }
    let path = match (program, cfg!(target_os = "macos")) {
        (Program::App, true) => bundle_of(&exe).ok_or_else(|| Error::new(Code::Unsupported, format!("{} isn't inside Orchard.app", exe.display())).hint(format!("install the app again: {INSTALL}")))?,
        _ => exe,
    };
    Ok(Target { program, path, asset })
}

pub fn update(_: &Global, dev: bool) -> Result<Output> {
    Ok(replace(&target()?, dev, &|| ())?.into())
}

/// What the window's look for a newer release found, for the window to
/// show in its title bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Nothing to show: not looked yet, the newest already, a development
    /// build, or the download failed (the next start tries again).
    Idle,
    /// A newer release is being downloaded and put in place.
    Downloading,
    /// The newer release is in place: restarting starts it.
    Ready,
}

static STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// What restarting starts: the app bundle on macOS, the program on Linux.
static READY: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn set_state(state: State) {
    STATE.store(state as u8, std::sync::atomic::Ordering::SeqCst);
}

/// Where the window's look for a newer release is now.
pub fn state() -> State {
    match STATE.load(std::sync::atomic::Ordering::SeqCst) {
        1 => State::Downloading,
        2 => State::Ready,
        _ => State::Idle,
    }
}

/// The window's look for a newer release, when it starts: in the
/// background, put in place for the next start; [`state`] tells the window
/// what to show, a log line what it found. Nothing for a build that wasn't
/// published (development).
pub fn in_background() {
    if BUILT_FROM.is_none() {
        let _ = writeln!(std::io::stderr(), "update: a development build; no newer release looked for");
        return;
    }
    std::thread::spawn(|| {
        let found = target().and_then(|t| replace(&t, false, &|| set_state(State::Downloading)));
        match found {
            Ok(Updated { changed: true, version, path, .. }) => {
                let _ = writeln!(std::io::stderr(), "update: {} {} is in place in {path} for the next start", name(crate::program()), version.unwrap_or_default());
                let _ = READY.set(PathBuf::from(path));
                set_state(State::Ready);
            }
            Ok(_) => {
                let _ = writeln!(std::io::stderr(), "update: {} is the newest release", orchard_version::get());
                set_state(State::Idle);
            }
            Err(e) => {
                let _ = writeln!(std::io::stderr(), "update: no newer release taken: {e}");
                set_state(State::Idle);
            }
        }
    });
}

/// Starts the release [`in_background`] put in place as soon as this
/// program has exited, with the same arguments (the system and channel a
/// link named): the caller quits right after. On macOS, Orchard.app is
/// opened again; on Linux, the replaced program runs.
pub fn restart() -> Result<()> {
    let path = READY.get().ok_or_else(|| Error::new(Code::NotFound, "no newer release is in place"))?;
    let mut args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).filter(|a| !a.to_string_lossy().starts_with("-psn_")).collect();
    // Waits (at most 30 s) until this program is gone, then starts the new one.
    // What the new release says goes to a log; one that fails to start says
    // so on the desktop (Linux; macOS's open shows its own alert) instead
    // of nothing at all.
    let wait = r#"pid=$1; log=$2; shift 2; i=0; while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 300 ]; do sleep 0.1; i=$((i+1)); done; "$@" >"$log" 2>&1; s=$?; if [ "$s" -ne 0 ]; then command -v notify-send >/dev/null 2>&1 && notify-send "Orchard did not start after its update" "$(tail -n 3 "$log") (all of it: $log)"; fi; exit "$s""#;
    let log = store::default_dir().map(|d| d.join("logs")).unwrap_or_else(|_| std::env::temp_dir());
    let _ = std::fs::create_dir_all(&log);
    let log = log.join("update-restart.log");
    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg(wait).arg("sh").arg(std::process::id().to_string()).arg(&log);
    if cfg!(target_os = "macos") {
        // Without arguments the bundle's Info.plist opens the window.
        command.arg("/usr/bin/open").arg("-n").arg(path);
        if !args.is_empty() {
            command.arg("--args").args(args);
        }
    } else {
        if args.is_empty() {
            args.push("app".into());
        }
        command.arg(path).args(args);
    }
    command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group: what ends this program doesn't end it.
        command.process_group(0);
    }
    command.spawn().context("/bin/sh")?;
    Ok(())
}

/// `downloading` is called once a newer build is known, before it is downloaded.
fn replace(target: &Target, dev: bool, downloading: &dyn Fn()) -> Result<Updated> {
    let builds = if dev { DEV } else { RELEASE };
    let report = |to: String, changed: bool, version: Option<String>| Updated {
        path: target.path.display().to_string(),
        from: BUILT_FROM,
        to,
        changed,
        version,
        program: Some(target.program),
    };
    // A program as new as the release, or newer (a dev build), stays: only
    // --dev takes the newest build of main.
    let version = match dev {
        true => None,
        false => Some(String::from_utf8_lossy(&published::fetch(&format!("{builds}/VERSION"), 1 << 10)?).trim().to_owned()),
    };
    if let Some(release) = &version {
        if at_least(orchard_version::get(), release) {
            return Ok(report(BUILT_FROM.unwrap_or_default().to_owned(), false, version));
        }
    }
    let to = String::from_utf8_lossy(&published::fetch(&format!("{builds}/BUILD"), 1 << 10)?).trim().to_owned();
    // The same build of main stays a dev build. A release is a promoted
    // dev build: the same commit, with the version written in, so an older
    // version of it is still replaced.
    if dev && BUILT_FROM == Some(to.as_str()) {
        return Ok(report(to, false, version));
    }
    downloading();
    let asset = &target.asset;
    let sums = published::fetch(&format!("{builds}/SHA256SUMS"), 64 << 10)?;
    let sums = published::sums(&String::from_utf8_lossy(&sums));
    let expected = sums.get(asset).ok_or_else(|| Error::new(Code::NotFound, format!("the newest build has no {asset}")))?;
    let bytes = published::fetch(&format!("{builds}/{asset}"), LIMIT)?;
    if &store::sha256(&bytes) != expected {
        return Err(Error::new(Code::Format, format!("{asset} does not match the build's checksum")));
    }
    match (target.program, cfg!(target_os = "macos")) {
        (Program::Cli, _) => put_file(&bytes, &target.path)?,
        (Program::App, true) => put_bundle(&bytes, &target.path)?,
        (Program::App, false) => put_linux_app(&bytes, &target.path, data_home())?,
    }
    Ok(report(to, true, version))
}

/// `bytes` as the program `path`: written beside it, so that taking its
/// place is one rename, also while it runs.
fn put_file(bytes: &[u8], path: &Path) -> Result<()> {
    let partial = path.with_extension(format!("new-{}", std::process::id()));
    let written = (|| -> std::io::Result<()> {
        std::fs::write(&partial, bytes)?;
        executable(&partial)?;
        std::fs::rename(&partial, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written.context(path.display())
}

fn executable(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    let _ = path;
    Ok(())
}

/// A scratch directory beside `path`, on its file system, so that what is
/// unpacked there takes `path`'s place by rename.
fn scratch_beside(path: &Path) -> Result<tempfile::TempDir> {
    let parent = path.parent().ok_or_else(|| Error::new(Code::Io, format!("{} has no parent directory", path.display())))?;
    tempfile::Builder::new().prefix(".orchard-update-").tempdir_in(parent).context(parent.display())
}

fn run(command: &mut Command) -> Result<()> {
    let what = format!("{command:?}");
    let status = command.status().context(&what)?;
    match status.success() {
        true => Ok(()),
        false => Err(Error::new(Code::Io, format!("{what} failed ({status})"))),
    }
}

/// Orchard-macOS-<arch>.zip in place of the app bundle `app`: unpacked beside it,
/// checked, then swapped in by rename; the running app keeps running.
fn put_bundle(zip: &[u8], app: &Path) -> Result<()> {
    let scratch = scratch_beside(app)?;
    let archive = scratch.path().join("Orchard-macOS.zip");
    std::fs::write(&archive, zip).context(archive.display())?;
    let unpacked = scratch.path().join("unpacked");
    run(Command::new("ditto").arg("-x").arg("-k").arg(&archive).arg(&unpacked))?;
    let new = unpacked.join("Orchard.app");
    if !new.join("Contents/MacOS/orchard").is_file() {
        return Err(Error::new(Code::Format, "the app's download holds no Orchard.app"));
    }
    let old = scratch.path().join("old.app");
    std::fs::rename(app, &old).context(app.display())?;
    if let Err(e) = std::fs::rename(&new, app) {
        // The old app back where it was.
        let _ = std::fs::rename(&old, app);
        return Err(e).context(app.display());
    }
    refresh_icon(app);
    Ok(())
}

/// Finder and the Dock show the new bundle's icon straight away: without
/// this they keep the old one cached.
fn refresh_icon(app: &Path) {
    const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";
    let _ = Command::new("touch").arg(app).status();
    let _ = Command::new(LSREGISTER).arg("-f").arg(app).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
}

/// Orchard-linux-<arch>.tar.gz: its program in place of `program`, and its
/// desktop entry and icons in the data directory, as install.sh put them.
fn put_linux_app(tarball: &[u8], program: &Path, share: Option<PathBuf>) -> Result<()> {
    let scratch = scratch_beside(program)?;
    let archive = scratch.path().join("Orchard.tar.gz");
    std::fs::write(&archive, tarball).context(archive.display())?;
    let unpacked = scratch.path().join("unpacked");
    std::fs::create_dir(&unpacked).context(unpacked.display())?;
    run(Command::new("tar").arg("-xzf").arg(&archive).arg("-C").arg(&unpacked))?;
    let new = unpacked.join("orchard");
    if !new.is_file() {
        return Err(Error::new(Code::Format, "the archive holds no orchard"));
    }
    executable(&new).context(new.display())?;
    std::fs::rename(&new, program).context(program.display())?;
    // The menu entry and its icons; the program is in place either way.
    let Some(share) = share else { return Ok(()) };
    if let Ok(entry) = std::fs::read_to_string(unpacked.join("applications/orchard.desktop")) {
        let applications = share.join("applications");
        let _ = std::fs::create_dir_all(&applications);
        let _ = std::fs::write(applications.join("orchard.desktop"), desktop_entry(&entry, program));
    }
    let _ = copy_tree(&unpacked.join("icons/hicolor"), &share.join("icons/hicolor"));
    Ok(())
}

/// $XDG_DATA_HOME, else ~/.local/share.
fn data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
}

/// The desktop entry with the program by its full path (~/.local/bin may not
/// be on PATH), as install.sh writes it.
fn desktop_entry(entry: &str, program: &Path) -> String {
    let path = program.display().to_string();
    let quoted = match path.contains([' ', '"', '\\', '$', '`']) {
        true => format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$").replace('`', "\\`")),
        false => path,
    };
    entry
        .lines()
        .map(|line| match line.starts_with("Exec=") {
            true => format!("Exec={quoted} app"),
            false => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// `orchard app` in the command line on its own: the window is the app's.
pub fn no_window() -> Result<Output> {
    Err(Error::new(Code::Unsupported, "this orchard is the command line on its own: it has no window").hint(format!("Orchard, the app, has the window and the command line: {INSTALL} (without --cli)")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_in_a_checkout_is_not_replaced() {
        assert!(built_here(Path::new("/home/a/tools/target/release/orchard")));
        assert!(!built_here(Path::new("/home/a/.local/bin/orchard")));
    }

    #[test]
    fn a_release_update_names_versions() {
        let have = orchard_version::get();
        let report = |changed, program| {
            let updated = Updated { path: "/bin/orchard".into(), from: None, to: "abc".into(), changed, version: Some("9.9.9".into()), program: Some(program) };
            String::from_utf8(updated.human()).unwrap()
        };
        assert_eq!(report(true, Program::Cli), format!("orchard 9.9.9 is installed (was {have})\n"));
        assert_eq!(report(false, Program::Cli), format!("orchard {have} is the newest release already\n"));
        assert_eq!(report(true, Program::App), format!("Orchard 9.9.9 is installed (was {have})\n"));
    }

    #[test]
    fn this_computer_has_published_files() {
        let (cli, app) = (asset(Program::Cli).unwrap(), asset(Program::App).unwrap());
        assert!(cli.starts_with("orchard-"), "{cli}");
        let mac = format!("Orchard-macOS-{}.zip", if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" });
        assert!(app == mac || cfg!(target_os = "macos") && app == "Orchard-macOS-arm64.zip" || app.starts_with("Orchard-linux-") && app.ends_with(".tar.gz"), "{app}");
    }

    #[test]
    fn the_app_is_the_bundle_around_its_program() {
        let app = bundle_of(Path::new("/Users/a/Applications/Orchard.app/Contents/MacOS/orchard"));
        assert_eq!(app.as_deref(), Some(Path::new("/Users/a/Applications/Orchard.app")));
        assert_eq!(bundle_of(Path::new("/Users/a/.local/bin/orchard")), None);
    }

    #[test]
    fn the_desktop_entry_runs_the_program_by_its_path() {
        let entry = "[Desktop Entry]\nName=Orchard\nExec=orchard app\nIcon=orchard\n";
        assert_eq!(desktop_entry(entry, Path::new("/home/a/.local/bin/orchard")), "[Desktop Entry]\nName=Orchard\nExec=/home/a/.local/bin/orchard app\nIcon=orchard\n");
        assert!(desktop_entry(entry, Path::new("/home/a b/orchard")).contains("Exec=\"/home/a b/orchard\" app\n"));
    }

    #[test]
    fn a_linux_app_update_puts_program_entry_and_icons_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("stage");
        std::fs::create_dir_all(stage.join("applications")).unwrap();
        std::fs::create_dir_all(stage.join("icons/hicolor/16x16/apps")).unwrap();
        std::fs::write(stage.join("orchard"), "new").unwrap();
        std::fs::write(stage.join("applications/orchard.desktop"), "[Desktop Entry]\nExec=orchard app\n").unwrap();
        std::fs::write(stage.join("icons/hicolor/16x16/apps/orchard.png"), "png").unwrap();
        let tarball = dir.path().join("a.tar.gz");
        run(Command::new("tar").arg("-czf").arg(&tarball).arg("-C").arg(&stage).arg(".")).unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let program = bin.join("orchard");
        std::fs::write(&program, "old").unwrap();
        let share = dir.path().join("share");
        put_linux_app(&std::fs::read(&tarball).unwrap(), &program, Some(share.clone())).unwrap();
        assert_eq!(std::fs::read_to_string(&program).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(share.join("applications/orchard.desktop")).unwrap(), format!("[Desktop Entry]\nExec={} app\n", program.display()));
        assert!(share.join("icons/hicolor/16x16/apps/orchard.png").is_file());
        // Nothing left beside the program.
        assert_eq!(std::fs::read_dir(&bin).unwrap().count(), 1);
    }
}

#[cfg(test)]
mod state_tests {
    use super::*;

    #[test]
    fn the_window_sees_each_state() {
        assert_eq!(state(), State::Idle, "nothing before the look");
        for each in [State::Downloading, State::Ready, State::Idle] {
            set_state(each);
            assert_eq!(state(), each);
        }
    }

    #[test]
    fn restarting_needs_a_release_in_place() {
        assert!(restart().is_err());
    }
}

#[cfg(test)]
mod version_tests {
    #[test]
    fn newer_or_equal_stays() {
        assert!(super::at_least("0.3.9", "0.3.8"));
        assert!(super::at_least("0.3.8", "0.3.8"));
        assert!(super::at_least("0.10.0", "0.9.3"));
        assert!(!super::at_least("0.3.7", "0.3.8"));
    }
}
