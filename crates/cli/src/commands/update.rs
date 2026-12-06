//! `update`: replaces this program with its latest release, the one
//! `install.sh` installs (or, with `--nightly`, the newest build of main):
//! the file for this computer, checked against the published checksums.
use crate::args::Global;
use crate::output::{Output, Report};
use orchard_build::published;
use orchard_cache::store;
use orchard_cache::{Code, Context, Error, Result};
use serde::Serialize;
use std::path::Path;

/// Where the latest release is published: `install.sh` reads the same.
const RELEASE: &str = "https://github.com/OrchardLinux/tools/releases/latest/download";
/// Where the newest build of main is published (`--nightly`).
const NIGHTLY: &str = "https://github.com/OrchardLinux/tools/releases/download/nightly";
/// The commit this program was built from, in a published build.
const BUILT_FROM: Option<&str> = option_env!("ORCHARD_BUILD");
const MAX_BINARY: u64 = 256 << 20;

/// The published file for this computer, as `install.sh` names it.
fn asset() -> Option<String> {
    let name = env!("CARGO_BIN_NAME");
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", _) => Some(format!("{name}-macos")),
        ("linux", arch @ ("x86_64" | "aarch64")) => Some(format!("{name}-linux-{arch}")),
        _ => None,
    }
}

#[derive(Serialize)]
struct Updated {
    /// The program that was replaced, or would have been.
    path: String,
    /// The commit it was built from, where a published build says.
    from: Option<&'static str>,
    /// The commit of the newest build.
    to: String,
    /// False: it was the newest already.
    changed: bool,
    /// The release it now is, or already was (none for a nightly).
    version: Option<String>,
}

impl Report for Updated {
    fn human(&self) -> Vec<u8> {
        let short = |commit: &str| commit.get(..12).unwrap_or(commit).to_owned();
        let name = env!("CARGO_BIN_NAME");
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

pub fn update(_: &Global, nightly: bool) -> Result<Output> {
    let builds = if nightly { NIGHTLY } else { RELEASE };
    let asset = asset().ok_or_else(|| Error::new(Code::Unsupported, "no build is published for this computer"))?;
    let path = std::env::current_exe()?.canonicalize()?;
    if built_here(&path) {
        return Err(Error::new(Code::Refused, format!("{} was built in a source checkout", path.display())).hint("build it again with cargo; update replaces an installed program"));
    }
    // A program as new as the release, or newer (a nightly), stays: only
    // --nightly takes the newest build of main.
    let version = match nightly {
        true => None,
        false => Some(String::from_utf8_lossy(&published::fetch(&format!("{builds}/VERSION"), 1 << 10)?).trim().to_owned()),
    };
    if let Some(release) = &version {
        if at_least(orchard_version::get(), release) {
            let to = BUILT_FROM.unwrap_or_default().to_owned();
            return Ok(Updated { path: path.display().to_string(), from: BUILT_FROM, to, changed: false, version }.into());
        }
    }
    let to = String::from_utf8_lossy(&published::fetch(&format!("{builds}/BUILD"), 1 << 10)?).trim().to_owned();
    // The same build of main stays a nightly. A release is a promoted
    // nightly: the same commit, with the version written in, so an older
    // version of it is still replaced.
    if nightly && BUILT_FROM == Some(to.as_str()) {
        return Ok(Updated { path: path.display().to_string(), from: BUILT_FROM, to, changed: false, version }.into());
    }
    let sums = published::fetch(&format!("{builds}/SHA256SUMS"), 64 << 10)?;
    let sums = published::sums(&String::from_utf8_lossy(&sums));
    let expected = sums.get(&asset).ok_or_else(|| Error::new(Code::NotFound, format!("the newest build has no {asset}")))?;
    let bytes = published::fetch(&format!("{builds}/{asset}"), MAX_BINARY)?;
    if &store::sha256(&bytes) != expected {
        return Err(Error::new(Code::Format, format!("{asset} does not match the build's checksum")));
    }
    // Beside the program, so that taking its place is one rename.
    let partial = path.with_extension(format!("new-{}", std::process::id()));
    let written = (|| -> std::io::Result<()> {
        std::fs::write(&partial, &bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&partial, &path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written.context(path.display())?;
    Ok(Updated { path: path.display().to_string(), from: BUILT_FROM, to, changed: true, version }.into())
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
        let report = |changed| {
            let updated = Updated { path: "/bin/orchard".into(), from: None, to: "abc".into(), changed, version: Some("9.9.9".into()) };
            String::from_utf8(updated.human()).unwrap()
        };
        assert_eq!(report(true), format!("{} 9.9.9 is installed (was {have})\n", env!("CARGO_BIN_NAME")));
        assert_eq!(report(false), format!("{} {have} is the newest release already\n", env!("CARGO_BIN_NAME")));
    }

    #[test]
    fn this_computer_has_a_published_file() {
        let asset = asset().unwrap();
        assert!(asset.starts_with(concat!(env!("CARGO_BIN_NAME"), "-")), "{asset}");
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
