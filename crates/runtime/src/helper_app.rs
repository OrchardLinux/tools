//! The helper app on the route without DFU: the pinned Dopamine carrying
//! the installer's companion (companion/out/access, built into the
//! installer), signed with the user's Apple ID and installed on the device.
//! Its helper takes the token the installer made for this device; the token
//! and how long the signature lasts are kept, so a copy that is still good
//! is not signed again.
use crate::access_dopamine::{self, Signer};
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

/// The companion's build for Dopamine, with the arguments its helper is
/// started with.
fn access(token: &str) -> Result<Access> {
    let missing = |what: &str| Error::new(Code::NotFound, format!("this installer was built without the helper app for Dopamine ({what})"));
    let archive = crate::overlay::embedded();
    if archive.is_empty() {
        return Err(missing("no companion"));
    }
    let archive = orchard_formats::tar::read(archive)?;
    let mut info = None;
    let mut library = None;
    let mut resources = Vec::new();
    for file in &archive.files {
        let Some(path) = file.path.strip_prefix("access/") else { continue };
        if path == "Info.plist" {
            info = Some(file.data.to_vec());
        } else if let Some(resource) = path.strip_prefix("Resources/") {
            resources.push((resource.to_owned(), file.data.to_vec()));
        } else if path.ends_with(".dylib") && !path.contains('/') {
            library = Some(file.data.to_vec());
        }
    }
    // Split on spaces on the device: a space in the name goes as %20.
    let system = orchard_flow::system_name().replace(' ', "%20");
    resources.push(("helper-arguments.txt".to_owned(), format!("--token {token}\n--system {system}\n").into_bytes()));
    Ok(Access { info: info.ok_or_else(|| missing("no Info.plist"))?, library: library.ok_or_else(|| missing("no library"))?, resources, host: None })
}

/// What installing the helper app came to.
pub enum Outcome {
    /// It is on the device (it may have been, still good), with its token.
    Installed { token: String },
    /// xtool signs here and holds no Apple sign-in yet.
    NeedsSignIn,
    Failed(String),
}

/// Signs the helper app and installs it on the device `udid`: with the
/// account Xcode is signed in to where that is one, else with xtool.
/// `say` is told each step, for the window's Details.
pub fn install(executor: &Executor, udid: &str, say: &dyn Fn(&str)) -> Outcome {
    if let Some(token) = token(executor, udid) {
        return Outcome::Installed { token };
    }
    let work = executor.cache().join("work");
    let _ = std::fs::create_dir_all(&work);
    let signer = match access_dopamine::teams(&work) {
        Ok(teams) if teams.len() == 1 => Signer::Xcode { team: teams[0].0.clone() },
        _ if access_dopamine::xtool_here() => match access_dopamine::signed_in(executor) {
            Ok(true) => Signer::Xtool,
            Ok(false) => return Outcome::NeedsSignIn,
            Err(e) => return Outcome::Failed(e.to_string()),
        },
        _ => return Outcome::Failed("nothing on this computer signs apps with an Apple ID".into()),
    };
    let token = crate::overlay::Identity::random().token_hex();
    let installed = access(&token).and_then(|access| {
        access_dopamine::install(executor, &access, &signer, udid, IDENTIFIER, &|step| {
            eprintln!("{} helper app: {step}", crate::install::stamp());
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
        eprintln!("{} helper app: its record was not kept: {e}", crate::install::stamp());
    }
    Outcome::Installed { token }
}
