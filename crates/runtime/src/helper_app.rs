//! The helper app on the route without DFU: the pinned Dopamine carrying
//! the installer's companion (companion/out/access, in the pinned companion
//! download, see crate::companion_asset), or on iOS 12 and 13 the pinned Amethyst carrying its build
//! for those versions (companion/out/access-ios12, with Amethyst's
//! executable built from its source), signed with the user's Apple ID and
//! installed on the device.
//! Its helper takes the token the installer made for this device; the token
//! and how long the signature lasts are kept, so a copy that is still good
//! is not signed again.
use crate::access_dopamine::{self, Host, Signer};
use crate::exec::Executor;
use crate::resize_app::Access;
use orchard_cache::{Code, Error, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// The app's identifier, before the team's part.
pub const IDENTIFIER: &str = "org.orchardlinux.companion";

/// A free Apple ID's signature lasts 7 days; a paid one's longer.
const LASTS: u64 = 7 * 24 * 3600;
/// A copy is signed again when it has less than this left.
const MARGIN: u64 = 24 * 3600;

#[derive(Serialize, Deserialize)]
struct Record {
    token: String,
    /// Seconds since 1970.
    expires: u64,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn record(executor: &Executor, udid: &str) -> PathBuf {
    executor.cache().join("companion").join(format!("{}.json", udid.to_ascii_lowercase()))
}

/// The token of the copy on the device `udid`, while its signature lasts.
pub fn token(executor: &Executor, udid: &str) -> Option<String> {
    let record: Record = serde_json::from_slice(&std::fs::read(record(executor, udid)).ok()?).ok()?;
    (record.expires > now() + MARGIN).then_some(record.token)
}

/// Forgets the copy on the device `udid`: the next install signs anew.
pub fn forget(executor: &Executor, udid: &str) {
    let _ = std::fs::remove_file(record(executor, udid));
}

/// The companion's build for `host`, with the arguments its helper is
/// started with.
fn access(executor: &Executor, token: &str, host: Host) -> Result<Access> {
    access_in(&executor.companion_archive()?, token, host)
}

/// [`access`] from the companion's archive.
fn access_in(archive: &[u8], token: &str, host: Host) -> Result<Access> {
    let (folder, name) = match host {
        Host::Dopamine => ("access/", "Dopamine"),
        Host::Amethyst => ("access-ios12/", "Amethyst"),
    };
    let missing = |what: &str| Error::new(Code::NotFound, format!("the iPad companion has no helper app for {name} ({what})"));
    if archive.is_empty() {
        return Err(missing("no companion"));
    }
    let archive = orchard_formats::tar::read(archive)?;
    let mut info = None;
    let mut library = None;
    let mut executable = None;
    let mut resources = Vec::new();
    for file in &archive.files {
        let Some(path) = file.path.strip_prefix(folder) else { continue };
        if path == "Info.plist" {
            info = Some(file.data.to_vec());
        } else if let Some(resource) = path.strip_prefix("Resources/") {
            resources.push((resource.to_owned(), file.data.to_vec()));
        } else if path == "host/Amethyst" {
            executable = Some(file.data.to_vec());
        } else if path.ends_with(".dylib") && !path.contains('/') {
            library = Some(file.data.to_vec());
        }
    }
    // Amethyst's own executable is stripped: the one built from its source
    // takes its place.
    let host = match host {
        Host::Amethyst => Some(executable.ok_or_else(|| missing("no Amethyst executable"))?),
        Host::Dopamine => None,
    };
    // Split on spaces on the device: a space in the name goes as %20.
    let system = orchard_flow::system_name().replace(' ', "%20");
    resources.push(("helper-arguments.txt".to_owned(), format!("--token {token}\n--system {system}\n").into_bytes()));
    Ok(Access { info: info.ok_or_else(|| missing("no Info.plist"))?, library: library.ok_or_else(|| missing("no library"))?, resources, host })
}

/// What installing the helper app came to.
pub enum Outcome {
    /// It is on the device (it may have been, still good), with its token.
    Installed { token: String },
    /// xtool signs here and holds no Apple sign-in yet.
    NeedsSignIn,
    Failed(String),
}

/// Who signs the helper app: for Dopamine the account Xcode is signed in to
/// where that is one, else xtool; for Amethyst always xtool, since Xcode
/// builds nothing for iOS 12 and 13. None: xtool has no build here.
fn signer(host: Host, xcode_teams: impl FnOnce() -> Vec<String>, xtool_here: bool) -> std::result::Result<Option<Signer>, String> {
    if host == Host::Dopamine {
        if let [team] = xcode_teams().as_slice() {
            return Ok(Some(Signer::Xcode { team: team.clone() }));
        }
    }
    match (xtool_here, host) {
        (true, _) => Ok(None),
        (false, Host::Dopamine) => Err("nothing on this computer signs apps with an Apple ID".into()),
        (false, Host::Amethyst) => Err("the helper app for iOS 12 and 13 is signed with xtool (Xcode builds nothing for those versions), and xtool publishes no build for this computer".into()),
    }
}

/// Signs the helper app (put into `host`) and installs it on the device
/// `udid`. `say` is told each step, for the window's Details.
pub fn install(executor: &Executor, udid: &str, host: Host, say: &dyn Fn(&str)) -> Outcome {
    if let Some(token) = token(executor, udid) {
        return Outcome::Installed { token };
    }
    let work = executor.cache().join("work");
    let _ = std::fs::create_dir_all(&work);
    let teams = || access_dopamine::teams(&work).map(|t| t.into_iter().map(|(team, _)| team).collect()).unwrap_or_default();
    let signer = match signer(host, teams, access_dopamine::xtool_here()) {
        Ok(Some(signer)) => signer,
        Ok(None) => match access_dopamine::signed_in(executor) {
            Ok(true) => Signer::Xtool,
            Ok(false) => return Outcome::NeedsSignIn,
            Err(e) => return Outcome::Failed(e.to_string()),
        },
        Err(why) => return Outcome::Failed(why),
    };
    let token = crate::overlay::Identity::random().token_hex();
    let installed = access(executor, &token, host).and_then(|access| {
        access_dopamine::install_into(executor, host, &access, &signer, udid, IDENTIFIER, &|step| {
            orchard_cache::note!("{} helper app: {step}", crate::install::stamp());
            say(step);
        })
    });
    if let Err(e) = installed {
        return Outcome::Failed(e.to_string());
    }
    let path = record(executor, udid);
    let written = path.parent().map(std::fs::create_dir_all).transpose().and_then(|_| {
        std::fs::write(&path, serde_json::to_vec(&Record { token: token.clone(), expires: now() + LASTS }).expect("a record"))
    });
    if let Err(e) = written {
        orchard_cache::note!("{} helper app: its record was not kept: {e}", crate::install::stamp());
    }
    Outcome::Installed { token }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        let entries: Vec<orchard_formats::tar::Entry> = files.iter().map(|(path, data)| orchard_formats::tar::Entry { path, mode: 0o644, data }).collect();
        orchard_formats::tar::write(&entries).unwrap()
    }

    /// Each host takes its own build of the companion; Amethyst's needs its
    /// executable built from source, Dopamine's has none.
    #[test]
    fn each_host_takes_its_own_build() {
        let both = archive(&[
            ("orchard-companion", b"helper"),
            ("access/Info.plist", b"info-15"),
            ("access/OrchardCompanion.dylib", b"library-15"),
            ("access/Resources/orchard-companion.payload", b"payload-15"),
            ("access-ios12/Info.plist", b"info-12"),
            ("access-ios12/OrchardCompanion.dylib", b"library-12"),
            ("access-ios12/Resources/orchard-companion.payload", b"payload-12"),
            ("access-ios12/host/Amethyst", b"amethyst"),
        ]);
        let dopamine = access_in(&both, "ab", Host::Dopamine).unwrap();
        assert_eq!((dopamine.info.as_slice(), dopamine.library.as_slice(), dopamine.host), (&b"info-15"[..], &b"library-15"[..], None));
        assert!(dopamine.resources.iter().any(|(p, d)| p == "orchard-companion.payload" && d == b"payload-15"));
        let amethyst = access_in(&both, "ab", Host::Amethyst).unwrap();
        assert_eq!((amethyst.info.as_slice(), amethyst.library.as_slice()), (&b"info-12"[..], &b"library-12"[..]));
        assert_eq!(amethyst.host.as_deref(), Some(&b"amethyst"[..]));
        assert!(amethyst.resources.iter().any(|(p, d)| p == "orchard-companion.payload" && d == b"payload-12"));
        assert!(amethyst.resources.iter().any(|(p, d)| p == "helper-arguments.txt" && String::from_utf8_lossy(d).starts_with("--token ab\n")));
        // A companion built before Amethyst's part says so.
        let older = archive(&[("orchard-companion", b"helper"), ("access/Info.plist", b"i"), ("access/OrchardCompanion.dylib", b"l")]);
        let missing = access_in(&older, "ab", Host::Amethyst).err().unwrap().to_string();
        assert!(missing.contains("no helper app for Amethyst"), "{missing}");
        let no_host = archive(&[("access-ios12/Info.plist", b"i"), ("access-ios12/OrchardCompanion.dylib", b"l")]);
        assert!(access_in(&no_host, "ab", Host::Amethyst).err().unwrap().to_string().contains("no Amethyst executable"));
    }

    /// Amethyst is signed by xtool only: never by Xcode's account, and where
    /// xtool has no build the reason says so.
    #[test]
    fn amethyst_signs_with_xtool_only() {
        let one = || vec!["TEAM1".to_owned()];
        assert!(matches!(signer(Host::Dopamine, one, true), Ok(Some(Signer::Xcode { .. }))));
        assert!(matches!(signer(Host::Dopamine, Vec::new, true), Ok(None)));
        assert!(signer(Host::Dopamine, Vec::new, false).is_err());
        assert!(matches!(signer(Host::Amethyst, one, true), Ok(None)));
        let why = signer(Host::Amethyst, one, false).err().unwrap();
        assert!(why.contains("xtool") && why.contains("Xcode builds nothing"), "{why}");
    }
}
