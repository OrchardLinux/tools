//! The Dopamine access route, without DFU: one app, installed with the
//! person's Apple ID. The app is the pinned official Dopamine release with
//! Resize APFS in it; opened on the device it shows only Resize APFS, gets
//! storage access through Dopamine by itself and starts its helper. Nothing
//! is copied to the device afterwards.
//!
//! Nothing of Dopamine is rebuilt or removed. Its executable gets one more
//! library to load (the Resize APFS interface), its Info.plist loses the
//! scene configuration and takes Resize APFS's name, icon and fonts, and
//! the Resize APFS resources are added. This is resize-apfs's
//! `scripts/embed.py`; the signing is its `scripts/xcode_signing.py`: Xcode
//! makes the provisioning profile while it builds a tiny stub app for the
//! connected device, and the stub's profile, entitlements and certificate
//! then sign the app under `org.orchardlinux.resize-apfs.<team>`.
//!
//! Where no Xcode is signed in (Linux, and a Mac without it), xtool does
//! the Apple side, as resize-apfs's `scripts/sideload.py` has it: it signs
//! in to the Apple ID once in the terminal, registers the device, makes
//! the App ID and profile, signs and installs. It is pinned by size and
//! SHA-256 like every outside tool.
//!
//! Signing happens on the person's computer, with their account, for their
//! device.
//!
//! On iOS 12 and 13 the same is done with the pinned official Amethyst
//! release ([`Host::Amethyst`], resize-apfs's `scripts/amethyst_route.py`).
//! Its released executable is stripped, so the Resize APFS release brings
//! the same executable built from Amethyst's source (`host/Amethyst`), which
//! takes the official one's place; every other file is the release's.
//! xtool always signs it: Xcode builds nothing for iOS 12 and 13.
use crate::exec::Executor;
use crate::resize_app::Access;
use crate::usbmux;
use orchard_boards::data::archive::Archive;
use orchard_boards::release::Receipt;
use orchard_cache::{Code, Error, Result};
use plist::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Dopamine 3.0.13, the official release.
const DOPAMINE: &str = "https://github.com/opa334/Dopamine/releases/download/3.0.13/Dopamine.ipa";
const DOPAMINE_BYTES: u64 = 55_422_988;
const DOPAMINE_SHA256: &str = "3664edd737cc672af5d9036d2d1513fb1d50784f0c0cfd49cc6e651b8c665e14";
/// Amethyst 1.1, the official release (resize-apfs `scripts/tools.py`).
const AMETHYST: &str = "https://github.com/staturnzz/amethyst/releases/download/v1.1/Amethyst.ipa";
const AMETHYST_BYTES: u64 = 115_881_245;
const AMETHYST_SHA256: &str = "65fad9542e3d73246d602b7ee259055928978650f4e93b8f93a513da8266f3b4";
const AMETHYST_IDENTIFIER: &str = "com.staturnz.amethyst";
/// What Resize APFS's Access/AmethystBridge.m looks up in Amethyst: the
/// exported functions and globals (with their leading underscore), then the
/// names of the objects' properties and methods. A stripped executable has
/// none of the first.
const AMETHYST_INTERFACE: &[&str] = &[
    "_run_jailbreak",
    "_jbserver_heartbeat",
    "_jbserver_post_jailbreak",
    "_run_jbutil",
    "_amethyst",
    "_mainController",
    "exploit",
    "generator",
    "installAlert",
    "installSileo",
    "installZebra",
    "setSwitchValue:",
    "isOpen",
    "closeAlert",
    "fade",
];
const LIBRARY: &str = "@executable_path/Frameworks/ResizeAccess.dylib";

/// The app Resize APFS is put into.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Host {
    /// iOS 15 and later.
    Dopamine,
    /// iOS 12.0 to 13.7.
    Amethyst,
}

impl Host {
    fn receipt(self) -> Receipt {
        match self {
            Host::Dopamine => Receipt { url: DOPAMINE.into(), bytes: DOPAMINE_BYTES, sha256: DOPAMINE_SHA256.into(), expanded_bytes: None },
            Host::Amethyst => Receipt { url: AMETHYST.into(), bytes: AMETHYST_BYTES, sha256: AMETHYST_SHA256.into(), expanded_bytes: None },
        }
    }

    fn name(self) -> &'static str {
        match self {
            Host::Dopamine => "Dopamine",
            Host::Amethyst => "Amethyst",
        }
    }
}
/// What the app's interface calls in Dopamine. A Dopamine release without
/// one of these names is refused here instead of failing on the device.
const INTERFACE: &[&str] = &[
    "DOJailbreaker",
    "contiguousMappingWorkaroundNeeded",
    "applyContiguousMappingWorkaround",
    "runWithError:didRemoveJailbreak:showLogs:",
    "finalize",
    "DOEnvironmentManager",
    "sharedManager",
    "isJailbroken",
    "runAsRoot:",
    "runUnsandboxed:",
    "DOPreferenceManager",
    "setPreferenceValue:forKey:",
    "bootlogoEnabled",
];
/// Taken from the Resize APFS Info.plist; a key it lacks is removed.
const INFO_KEYS: &[&str] = &[
    "CFBundleDisplayName",
    "CFBundleName",
    "CFBundleShortVersionString",
    "CFBundleVersion",
    "CFBundleIcons",
    "CFBundleIcons~ipad",
    "CFBundleIconFiles",
    "UILaunchStoryboardName",
    "UIAppFonts",
    "UIStatusBarStyle",
    "UISupportedInterfaceOrientations",
    "UISupportedInterfaceOrientations~ipad",
    "UISupportedInterfaceOrientations~iphone",
    "NSPhotoLibraryUsageDescription",
];
const STUB: &str = "DopamineSigning";
const MEMBER: u64 = 256 << 20;

fn fail(message: impl Into<String>) -> Error {
    Error::new(Code::Refused, message.into())
}

fn format(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message.into())
}

fn le32(data: &[u8], at: usize) -> Result<u32> {
    data.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes"))).ok_or_else(|| format("the app's executable is cut short"))
}

fn is_macho(data: &[u8]) -> bool {
    matches!(data.get(..4), Some([0xcf, 0xfa, 0xed, 0xfe] | [0xce, 0xfa, 0xed, 0xfe] | [0xca, 0xfe, 0xba, 0xbe] | [0xca, 0xfe, 0xba, 0xbf]))
}

/// A 64-bit Mach-O with `path` added to the libraries it loads, in the
/// unused space between its load commands and its first section. Its size
/// and offsets stay the same.
fn add_to_slice(data: &[u8], path: &str) -> Result<Vec<u8>> {
    const HEADER: usize = 32;
    if le32(data, 0)? != 0xfeed_facf {
        return Err(format("the app's executable is not a 64-bit program"));
    }
    let (count, size) = (le32(data, 16)? as usize, le32(data, 20)? as usize);
    let end = HEADER + size;
    let mut first_section = data.len();
    let mut at = HEADER;
    for _ in 0..count {
        let (command, length) = (le32(data, at)?, le32(data, at + 4)? as usize);
        if length < 8 || at + length > end {
            return Err(format("the app's executable has damaged load commands"));
        }
        // LC_LOAD_DYLIB: the name starts at the offset its third word gives.
        if command == 0xc {
            let name = &data[at + le32(data, at + 8)? as usize..at + length];
            if name.split(|b| *b == 0).next() == Some(path.as_bytes()) {
                return Ok(data.to_vec());
            }
        }
        // LC_SEGMENT_64: its sections say where the file's contents begin.
        if command == 0x19 {
            for index in 0..le32(data, at + 64)? as usize {
                let offset = le32(data, at + 72 + index * 80 + 48)? as usize;
                if offset != 0 {
                    first_section = first_section.min(offset);
                }
            }
        }
        at += length;
    }
    let mut name = path.as_bytes().to_vec();
    name.push(0);
    name.resize(name.len() + (8 - (24 + name.len()) % 8) % 8, 0);
    let mut added = Vec::new();
    // name offset, timestamp, current version 1.0.0, compatibility version 1.0.0
    for word in [0xc, 24 + name.len() as u32, 24, 2, 0x10000, 0x10000] {
        added.extend(word.to_le_bytes());
    }
    added.extend(name);
    if end + added.len() > first_section || data[end..end + added.len()].iter().any(|b| *b != 0) {
        return Err(format("the app's executable has no room for another library"));
    }
    let mut out = data.to_vec();
    out[16..20].copy_from_slice(&(count as u32 + 1).to_le_bytes());
    out[20..24].copy_from_slice(&((size + added.len()) as u32).to_le_bytes());
    out[end..end + added.len()].copy_from_slice(&added);
    Ok(out)
}

/// `data`, a Mach-O executable of one or several architectures, loading
/// the library too.
fn add_library(data: &[u8]) -> Result<Vec<u8>> {
    if data.get(..4) != Some(&[0xca, 0xfe, 0xba, 0xbe]) {
        return add_to_slice(data, LIBRARY);
    }
    let be32 = |at: usize| data.get(at..at + 4).map(|b| u32::from_be_bytes(b.try_into().expect("4 bytes")) as usize).ok_or_else(|| format("the app's executable is cut short"));
    let mut out = data.to_vec();
    for index in 0..be32(4)? {
        let (offset, size) = (be32(8 + index * 20 + 8)?, be32(8 + index * 20 + 12)?);
        let slice = data.get(offset..offset + size).ok_or_else(|| format("the app's executable is cut short"))?;
        out[offset..offset + size].copy_from_slice(&add_to_slice(slice, LIBRARY)?);
    }
    Ok(out)
}

fn dictionary(bytes: &[u8], what: &str) -> Result<plist::Dictionary> {
    Value::from_reader(std::io::Cursor::new(bytes)).ok().and_then(Value::into_dictionary).ok_or_else(|| format(format!("{what} is not a property list")))
}

fn write(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, data)?;
    #[cfg(unix)]
    if is_macho(data) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// The app unpacked and ready to be signed.
pub struct Prepared {
    /// The folder the IPA was unpacked into: it holds `Payload/NAME.app`.
    pub root: PathBuf,
    pub app: PathBuf,
    /// The Unix modes Dopamine's IPA records, by member name.
    modes: std::collections::BTreeMap<String, u32>,
}

/// The pinned Dopamine app with Resize APFS in it, unpacked under `work`,
/// ready to be signed.
pub fn prepare(ipa: Vec<u8>, access: &Access, work: &Path) -> Result<Prepared> {
    let mut archive = Archive::open(ipa)?;
    let names: Vec<String> = archive.entries().map(|e| e.name.clone()).collect();
    let modes = archive.entries().filter(|e| e.mode != 0).map(|e| (e.name.clone(), e.mode & 0o7777)).collect();
    for name in &names {
        if name.starts_with('/') || name.split('/').any(|part| part == "..") {
            return Err(format("an unsafe path in the IPA"));
        }
        if !name.ends_with('/') {
            write(&work.join(name), &archive.read(name, MEMBER)?)?;
        }
    }
    let mut apps = std::fs::read_dir(work.join("Payload"))?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "app"));
    let (Some(app), None) = (apps.next(), apps.next()) else {
        return Err(format("the IPA does not hold exactly one app"));
    };
    let mut info = dictionary(&std::fs::read(app.join("Info.plist"))?, "the host app's Info.plist")?;
    let ours = dictionary(&access.info, "the app's Info.plist")?;
    let executable = app.join(info.get("CFBundleExecutable").and_then(Value::as_string).ok_or_else(|| format("the host app names no executable"))?);
    let amethyst = info.get("CFBundleIdentifier").and_then(Value::as_string) == Some(AMETHYST_IDENTIFIER);
    let program = match (amethyst, &access.host) {
        (true, Some(built)) => built.clone(),
        (true, None) => return Err(format("this Resize APFS part has no Amethyst executable built from source: Amethyst takes the part for iOS 12 and 13")),
        (false, Some(_)) => return Err(format("this Resize APFS part is for Amethyst (iOS 12 and 13), not Dopamine")),
        (false, None) => std::fs::read(&executable)?,
    };
    let has = |name: &str| program.windows(name.len() + 1).any(|w| &w[..name.len()] == name.as_bytes() && w[name.len()] == 0);
    let (interface, which) = if amethyst { (AMETHYST_INTERFACE, "Amethyst executable") } else { (INTERFACE, "Dopamine release") };
    let missing: Vec<&str> = interface.iter().copied().filter(|name| !has(name)).collect();
    if !missing.is_empty() {
        return Err(format(format!("this {which} does not fit this Resize APFS: it has no {}", missing.join(", "))));
    }
    write(&executable, &add_library(&program)?)?;
    write(&app.join("Frameworks/ResizeAccess.dylib"), &access.library)?;
    for (path, data) in &access.resources {
        write(&app.join(path), data)?;
    }
    // Dopamine keeps its launch screen in a language folder, which iOS
    // would prefer to ours.
    if let Some(launch) = ours.get("UILaunchStoryboardName").and_then(Value::as_string).map(|n| format!("{n}.storyboardc")) {
        for folder in std::fs::read_dir(&app)?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "lproj")) {
            let theirs = folder.join(&launch);
            if theirs.is_dir() {
                std::fs::remove_dir_all(&theirs)?;
                for (path, data) in access.resources.iter().filter(|(p, _)| p.starts_with(&format!("{launch}/"))) {
                    write(&folder.join(path), data)?;
                }
            }
        }
    }
    // Without its scene configuration Dopamine's own interface never appears.
    info.remove("UIApplicationSceneManifest");
    for key in INFO_KEYS {
        match ours.get(key) {
            Some(value) => {
                info.insert((*key).to_owned(), value.clone());
            }
            None => {
                info.remove(key);
            }
        }
    }
    // The icon comes from the loose files: by name it would be the one in
    // Dopamine's image catalog.
    for key in ["CFBundleIcons", "CFBundleIcons~ipad"] {
        if let Some(primary) = info.get_mut(key).and_then(Value::as_dictionary_mut).and_then(|d| d.get_mut("CFBundlePrimaryIcon")).and_then(Value::as_dictionary_mut) {
            primary.remove("CFBundleIconName");
        }
    }
    let mut bytes = Vec::new();
    Value::Dictionary(info).to_writer_xml(&mut bytes).map_err(|e| format(e.to_string()))?;
    std::fs::write(app.join("Info.plist"), bytes)?;
    Ok(Prepared { root: work.to_owned(), app, modes })
}

impl Prepared {
    /// The app as an IPA, for a tool that signs and installs one. Members
    /// keep the modes Dopamine's IPA gave them: executables must stay
    /// executable after signing.
    pub fn ipa(&self) -> Result<Vec<u8>> {
        let mut paths = Vec::new();
        walk(&self.root, &mut paths);
        paths.sort();
        let mut members = Vec::new();
        for path in paths {
            let Ok(relative) = path.strip_prefix(&self.root) else { continue };
            let mut name = relative.to_string_lossy().replace('\\', "/");
            let (data, usual) = match path.is_dir() {
                true => {
                    name.push('/');
                    (Vec::new(), 0o755)
                }
                false => {
                    let data = std::fs::read(&path)?;
                    let usual = if is_macho(&data) { 0o755 } else { 0o644 };
                    (data, usual)
                }
            };
            let mode = self.modes.get(&name).copied().unwrap_or(usual);
            members.push((name, data, mode));
        }
        orchard_formats::zip::write(&members).map_err(|e| format(e.to_string()))
    }
}

/// What a command printed and how it ended; None: not in time.
struct Ran {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: String,
}

/// Runs a command with its output in files, so a long one cannot block it.
fn run(command: &mut Command, work: &Path, most: Duration) -> Result<Ran> {
    let (out, err) = (work.join("stdout"), work.join("stderr"));
    let mut child = command.stdin(Stdio::null()).stdout(std::fs::File::create(&out)?).stderr(std::fs::File::create(&err)?).spawn()?;
    let until = Instant::now() + most;
    let code = loop {
        match child.try_wait()? {
            Some(status) => break status.code(),
            None if Instant::now() > until => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    Ok(Ran { code, stdout: std::fs::read(&out)?, stderr: String::from_utf8_lossy(&std::fs::read(&err)?).into_owned() })
}

/// The teams Xcode is signed in to: id and name.
pub fn teams(work: &Path) -> Result<Vec<(String, String)>> {
    let ran = run(Command::new("defaults").args(["export", "com.apple.dt.Xcode", "-"]), work, Duration::from_secs(30))?;
    let Ok(settings) = dictionary(&ran.stdout, "Xcode's settings") else { return Ok(Vec::new()) };
    let mut found = std::collections::BTreeMap::new();
    for account in settings.get("IDEProvisioningTeamByIdentifier").and_then(Value::as_dictionary).into_iter().flat_map(|d| d.values()) {
        for team in account.as_array().into_iter().flatten().filter_map(Value::as_dictionary) {
            if let Some(id) = team.get("teamID").and_then(Value::as_string) {
                found.insert(id.to_owned(), team.get("teamName").and_then(Value::as_string).unwrap_or(id).to_owned());
            }
        }
    }
    Ok(found.into_iter().collect())
}

/// The app's identifier for a team: one App ID per team, so signing again
/// every 7 days (a free Apple ID) reuses it.
pub fn identifier(team: &str) -> String {
    format!("org.orchardlinux.resize-apfs.{}", team.to_lowercase())
}

const PROJECT: &str = r#"// !$*UTF8*$!
{
	archiveVersion = 1;
	classes = {};
	objectVersion = 56;
	objects = {
		A1000001 = {isa = PBXBuildFile; fileRef = A1000002; };
		A1000002 = {isa = PBXFileReference; lastKnownFileType = sourcecode.swift; path = main.swift; sourceTree = "<group>"; };
		A1000003 = {isa = PBXFileReference; explicitFileType = wrapper.application; includeInIndex = 0; path = @STUB@.app; sourceTree = BUILT_PRODUCTS_DIR; };
		A1000004 = {isa = PBXGroup; children = (A1000002, A1000005); sourceTree = "<group>"; };
		A1000005 = {isa = PBXGroup; children = (A1000003); name = Products; sourceTree = "<group>"; };
		A1000006 = {isa = PBXSourcesBuildPhase; buildActionMask = 2147483647; files = (A1000001); runOnlyForDeploymentPostprocessing = 0; };
		A1000007 = {isa = PBXNativeTarget; buildConfigurationList = A1000009; buildPhases = (A1000006); buildRules = (); dependencies = (); name = @STUB@; productName = @STUB@; productReference = A1000003; productType = "com.apple.product-type.application"; };
		A1000008 = {isa = PBXProject; buildConfigurationList = A1000011; compatibilityVersion = "Xcode 14.0"; mainGroup = A1000004; productRefGroup = A1000005; projectDirPath = ""; projectRoot = ""; targets = (A1000007); };
		A1000009 = {isa = XCConfigurationList; buildConfigurations = (A1000010); defaultConfigurationName = Debug; };
		A1000010 = {isa = XCBuildConfiguration; name = Debug; buildSettings = {
			ALWAYS_SEARCH_USER_PATHS = NO;
			CODE_SIGN_STYLE = Automatic;
			CURRENT_PROJECT_VERSION = 1;
			DEVELOPMENT_TEAM = @TEAM@;
			GENERATE_INFOPLIST_FILE = YES;
			INFOPLIST_KEY_UILaunchScreen_Generation = YES;
			IPHONEOS_DEPLOYMENT_TARGET = 15.0;
			MARKETING_VERSION = 1.0;
			PRODUCT_BUNDLE_IDENTIFIER = "@BUNDLE@";
			PRODUCT_NAME = @STUB@;
			SDKROOT = iphoneos;
			SWIFT_VERSION = 5.0;
			TARGETED_DEVICE_FAMILY = "1,2";
		}; };
		A1000011 = {isa = XCConfigurationList; buildConfigurations = (A1000012); defaultConfigurationName = Debug; };
		A1000012 = {isa = XCBuildConfiguration; name = Debug; buildSettings = {SDKROOT = iphoneos; }; };
	};
	rootObject = A1000008;
}
"#;

const SCHEME: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Scheme LastUpgradeVersion="1500" version="1.7">
   <BuildAction parallelizeBuildables="YES" buildImplicitDependencies="YES">
      <BuildActionEntries>
         <BuildActionEntry buildForRunning="YES">
            <BuildableReference BuildableIdentifier="primary" BlueprintIdentifier="A1000007"
               BuildableName="@STUB@.app" BlueprintName="@STUB@" ReferencedContainer="container:@STUB@.xcodeproj"/>
         </BuildActionEntry>
      </BuildActionEntries>
   </BuildAction>
</Scheme>
"#;

/// The profile, entitlements and signing identity Xcode gives a stub app
/// it builds for `team` and the device: (profile, entitlements, SHA-1).
fn provision(work: &Path, team: &str, udid: &str, bundle: &str) -> Result<(PathBuf, Vec<u8>, String)> {
    let stub = work.join("stub");
    let project = stub.join(format!("{STUB}.xcodeproj"));
    std::fs::create_dir_all(project.join("xcshareddata/xcschemes"))?;
    std::fs::write(stub.join("main.swift"), "import UIKit\nUIApplicationMain(CommandLine.argc, CommandLine.unsafeArgv, nil, nil)\n")?;
    std::fs::write(project.join("project.pbxproj"), PROJECT.replace("@STUB@", STUB).replace("@TEAM@", team).replace("@BUNDLE@", bundle))?;
    std::fs::write(project.join(format!("xcshareddata/xcschemes/{STUB}.xcscheme")), SCHEME.replace("@STUB@", STUB))?;
    let derived = work.join("derived");
    let built = run(
        Command::new("xcodebuild")
            .arg("-project")
            .arg(&project)
            .args(["-scheme", STUB, "-configuration", "Debug", "-destination", &format!("id={udid}"), "-derivedDataPath"])
            .arg(&derived)
            .args(["-allowProvisioningUpdates", "-allowProvisioningDeviceRegistration", "build"]),
        work,
        Duration::from_secs(900),
    )?;
    // Into the run log afterwards: too long for the Details.
    let said = std::format!("{}\n{}\n(ended: {:?})", String::from_utf8_lossy(&built.stdout), built.stderr, built.code);
    orchard_cache::runlog::line("xcodebuild", &without_addresses(&said));
    if built.code != Some(0) {
        return Err(fail(provision_failure(&format!("{}\n{}", String::from_utf8_lossy(&built.stdout), built.stderr))));
    }
    let app = derived.join(format!("Build/Products/Debug-iphoneos/{STUB}.app"));
    let profile = app.join("embedded.mobileprovision");
    if !profile.is_file() {
        return Err(fail("Xcode built the signing app without a provisioning profile"));
    }
    let entitlements = run(Command::new("codesign").args(["-d", "--entitlements", ":-"]).arg(&app), work, Duration::from_secs(60))?.stdout;
    if !entitlements.trim_ascii_start().starts_with(b"<?xml") {
        return Err(fail("could not read the signing entitlements"));
    }
    let details = run(Command::new("codesign").arg("-dvv").arg(&app), work, Duration::from_secs(60))?.stderr;
    let authority = details.lines().find_map(|line| line.strip_prefix("Authority=")).ok_or_else(|| fail("could not find which certificate Xcode signed with"))?.to_owned();
    // The one valid identity of that name: an expired one may share it.
    let listing = run(Command::new("security").args(["find-identity", "-v", "-p", "codesigning"]), work, Duration::from_secs(60))?.stdout;
    let listing = String::from_utf8_lossy(&listing).into_owned();
    let hashes: Vec<&str> = listing
        .lines()
        .filter_map(|line| {
            let rest = line.trim().split_once(") ")?.1;
            let (hash, name) = rest.split_once(' ')?;
            (hash.len() == 40 && name.trim_matches('"') == authority).then_some(hash)
        })
        .collect();
    match hashes.as_slice() {
        [one] => Ok((profile, entitlements, (*one).to_owned())),
        other => Err(fail(format!("expected one valid signing certificate named \"{authority}\", found {}", other.len()))),
    }
}

/// How long a kept profile is taken: a free Apple ID's lasts 7 days.
const PROFILE_KEPT: Duration = Duration::from_secs(5 * 24 * 3600);

/// The profile, entitlements and identity an earlier run kept in `kept`,
/// while they are fresh and the certificate is still in the keychain.
fn kept_profile(kept: &Path, work: &Path) -> Option<(PathBuf, Vec<u8>, String)> {
    let profile = kept.join("embedded.mobileprovision");
    let age = std::fs::metadata(&profile).ok()?.modified().ok()?.elapsed().ok()?;
    if age > PROFILE_KEPT {
        return None;
    }
    let entitlements = std::fs::read(kept.join("entitlements.plist")).ok()?;
    let sha1 = std::fs::read_to_string(kept.join("identity")).ok()?.trim().to_owned();
    let listing = run(Command::new("security").args(["find-identity", "-v", "-p", "codesigning"]), work, Duration::from_secs(60)).ok()?.stdout;
    (sha1.len() == 40 && String::from_utf8_lossy(&listing).contains(&sha1)).then_some((profile, entitlements, sha1))
}

fn keep_profile(kept: &Path, (profile, entitlements, sha1): &(PathBuf, Vec<u8>, String)) {
    let done = std::fs::create_dir_all(kept)
        .and_then(|_| std::fs::copy(profile, kept.join("embedded.mobileprovision")).map(drop))
        .and_then(|_| std::fs::write(kept.join("entitlements.plist"), entitlements))
        .and_then(|_| std::fs::write(kept.join("identity"), sha1));
    if done.is_err() {
        let _ = std::fs::remove_dir_all(kept);
    }
}

/// Why Xcode made no profile, from what xcodebuild said: a locked device in
/// plain words, else xcodebuild's own errors (its last lines where it names
/// none).
fn provision_failure(said: &str) -> String {
    if said.contains("needs to be unlocked") {
        return "Your iPad is locked. Unlock it and keep it unlocked, then try again.".to_owned();
    }
    let errors: Vec<&str> = said.lines().map(str::trim).filter(|l| l.contains("error:")).collect();
    let shown = match errors.is_empty() {
        true => said.trim().lines().rev().take(8).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>(),
        false => errors.into_iter().take(4).collect(),
    };
    format!("Xcode could not make a signing profile for the device:\n{}", shown.join("\n"))
}

/// A UDID as Apple's tools take it: the form with a hyphen (A12 and later)
/// in capitals, which xcodebuild insists on; the older hash as it is.
fn apple_form(udid: &str) -> String {
    if udid.contains('-') { udid.to_ascii_uppercase() } else { udid.to_owned() }
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        out.push(path.clone());
        if path.is_dir() && !path.is_symlink() {
            walk(&path, out);
        }
    }
}

/// Signs `app` under `identifier` with the profile and identity:
/// everything inside it first, innermost first, then the app itself.
fn sign(app: &Path, work: &Path, identifier: &str, profile: &Path, entitlements: &[u8], sha1: &str) -> Result<()> {
    let executable = name_app(app, identifier)?;
    std::fs::copy(profile, app.join("embedded.mobileprovision"))?;
    let rules = work.join("entitlements.plist");
    std::fs::write(&rules, entitlements)?;
    let mut all = Vec::new();
    walk(app, &mut all);
    let bundle = |p: &Path| p.is_dir() && p.extension().is_some_and(|e| e == "framework" || e == "appex" || e == "bundle");
    let bundles: Vec<PathBuf> = all.iter().filter(|p| bundle(p)).cloned().collect();
    let loose = all.iter().filter(|p| {
        p.is_file() && !p.is_symlink() && **p != executable && !p.parent().is_some_and(|d| bundles.iter().any(|b| b == d)) && std::fs::read(p).is_ok_and(|d| is_macho(&d))
    });
    let depth = |p: &PathBuf| std::cmp::Reverse(p.components().count());
    let mut order: Vec<PathBuf> = loose.cloned().collect();
    order.sort_by_key(depth);
    let mut outer = bundles.clone();
    outer.sort_by_key(depth);
    order.extend(outer);
    let codesign = || {
        let mut command = Command::new("codesign");
        command.args(["--force", "--sign", sha1, "--timestamp=none", "--generate-entitlement-der"]);
        command
    };
    for path in &order {
        let ran = run(codesign().arg(path), work, Duration::from_secs(300))?;
        if ran.code != Some(0) {
            return Err(fail(format!("signing {} failed: {}", path.file_name().unwrap_or_default().to_string_lossy(), ran.stderr.trim())));
        }
    }
    let ran = run(codesign().arg("--entitlements").arg(&rules).arg(app), work, Duration::from_secs(300))?;
    match ran.code {
        Some(0) => Ok(()),
        _ => Err(fail(format!("signing Resize APFS failed: {}", ran.stderr.trim()))),
    }
}

/// The one device running iOS on USB, by its UDID.
pub fn device(selector: &orchard_device::select::Selector) -> Result<String> {
    use orchard_device::select::Choice;
    let usb: Vec<String> = usbmux::devices(Path::new(usbmux::SOCKET))?.into_iter().filter(|d| d.usb).map(|d| d.udid).collect();
    // As USB lists them, so the device flags and the question apply.
    let listed = orchard_usb::list().map_err(|e| Error::new(Code::Usb, e.to_string()))?;
    let running: Vec<&orchard_usb::Device> =
        listed.iter().filter(|d| d.mode == orchard_usb::Mode::Normal && d.identity.udid.as_ref().is_some_and(|u| usb.iter().any(|v| v.eq_ignore_ascii_case(u))) && selector.matches(d)).collect();
    match selector.choose(&running)? {
        Choice::One(i) => Ok(running[i].identity.udid.clone().expect("listed by its UDID")),
        Choice::Nothing if selector.named() && !usb.is_empty() => Err(Error::new(Code::NoDevice, "no device running iOS matches the device named").hint("orchard devices lists them")),
        Choice::Nothing => Err(Error::new(Code::NoDevice, "no device running iOS is connected over USB").hint("connect the device, unlock it and trust this computer")),
        Choice::Several(n) => Err(Error::new(Code::Ambiguous, format!("{n} devices running iOS are connected")).hint(orchard_device::select::NAME_ONE)),
    }
}

/// xtool 2.0.0-beta.6, which signs with an Apple ID and installs, with
/// the sizes and checksums of its release files. The beta has the fixes
/// that signing again every 7 days runs into. 2.0.0-beta.2 stopped at the
/// device token (`xtool ds anisette`: "Key 'X-Apple-I-MD-M' not found",
/// 2026-12-21). With 2.0.0-beta.5, Apple refused the sign-in with HTTP
/// 503: the token server it had built in described its made-up Mac as
/// running macOS 10.12.6. This one asks a server that describes a current
/// macOS and sends what Xcode sends with it, which also ends Apple's
/// -29004 and -20970 errors (xtool#569). A server the person names in
/// XTL_OMNISETTE_URL still comes first: xtool reads it itself.
const XTOOL: &str = "https://github.com/xtool-org/xtool/releases/download/2.0.0-beta.6";

struct Xtool {
    asset: &'static str,
    bytes: u64,
    sha256: &'static str,
    /// The executable inside a ZIP that holds the whole macOS app, with its
    /// own checksum; None: the file is the executable (an AppImage).
    member: Option<(&'static str, &'static str)>,
}

fn xtool_pin() -> Option<Xtool> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "aarch64") => Some(Xtool { asset: "xtool-aarch64.AppImage", bytes: 97_495_560, sha256: "fbd985cf947f6b1bbd90603bce507a2401caaebb78d64999dbca904c7b726f09", member: None }),
        ("linux", "x86_64") => Some(Xtool { asset: "xtool-x86_64.AppImage", bytes: 101_951_992, sha256: "3a722e288c298378ca796495f5a50a27f0dc2f39690935d019073b5125a76f39", member: None }),
        ("macos", _) => Some(Xtool {
            asset: "xtool.app.zip",
            bytes: 55_751_244,
            sha256: "acae26b8cbaf170d8c38d66fe504950936de4ddb9e0ba57a2aecb56abd0f73d9",
            member: Some(("xtool.app/Contents/MacOS/xtool", "0072a5079542cb3fc3c6e89632701678d17c931aa9de9c02d1477d83964f92f3")),
        }),
        _ => None,
    }
}

/// Whether xtool has a build for this computer.
pub fn xtool_here() -> bool {
    xtool_pin().is_some()
}

/// The pinned xtool, fetched and unpacked in the cache, ready to run.
fn xtool(executor: &Executor) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let pin = xtool_pin().ok_or_else(|| Error::new(Code::Unsupported, "xtool publishes no build for this computer"))?;
    let receipt = Receipt { url: format!("{XTOOL}/{}", pin.asset), bytes: pin.bytes, sha256: pin.sha256.into(), expanded_bytes: None };
    let package = executor.download(&receipt)?;
    let tools = executor.cache().join("tools");
    let Some((member, checksum)) = pin.member else {
        // An AppImage: the file is the executable.
        let path = tools.join(format!("xtool-{}.AppImage", &pin.sha256[..16]));
        if !path.is_file() {
            std::fs::create_dir_all(&tools)?;
            std::fs::copy(&package, &path)?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        }
        return Ok(path);
    };
    // Earlier versions unpacked the app's links as plain files, which broke
    // its signature: that copy is never used again.
    let _ = std::fs::remove_dir_all(tools.join(format!("xtool-{}", &pin.sha256[..16])));
    let home = tools.join(format!("xtool-app-{}", &pin.sha256[..16]));
    let executable = home.join(member);
    if !executable.is_file() {
        let partial = home.with_extension("partial");
        let _ = std::fs::remove_dir_all(&partial);
        unpack_app(&std::fs::read(&package)?, &partial)?;
        use sha2::Digest;
        let found: String = sha2::Sha256::digest(std::fs::read(partial.join(member))?).iter().map(|b| std::format!("{b:02x}")).collect();
        let app = partial.join(member.split('/').next().unwrap_or_default());
        let checked = match found == checksum {
            true => verify_app(&app, &home.with_extension("verify")),
            false => Err(format("xtool's executable is not the pinned one")),
        };
        if let Err(e) = checked {
            let _ = std::fs::remove_dir_all(&partial);
            return Err(e);
        }
        let _ = std::fs::remove_dir_all(&home);
        std::fs::rename(&partial, &home)?;
    }
    // Notarized, the app starts even with the quarantine flag, but the
    // pinned checksum is the trust anchor, as for every tool Orchard unpacks.
    orchard_cache::quarantine::clear(&home)?;
    Ok(executable)
}

/// Unpacks a ZIP of a macOS app into `into` as the app was made: files with
/// their modes, and the frameworks' symbolic links as links (pointing inside
/// the app), which the app's signature covers. Links are made after every
/// file, so no file is written through one.
fn unpack_app(zip: &[u8], into: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    const KIND: u32 = 0o170000;
    const LINK: u32 = 0o120000;
    let mut archive = Archive::open(zip.to_vec())?;
    let entries: Vec<(String, u32)> = archive.entries().map(|e| (e.name.clone(), e.mode)).collect();
    let mut links = Vec::new();
    for (name, mode) in entries {
        if name.starts_with('/') || name.split('/').any(|part| part == "..") {
            return Err(format("an unsafe path in xtool's package"));
        }
        if name.ends_with('/') {
            continue;
        }
        let data = archive.read(&name, MEMBER)?;
        if mode & KIND == LINK {
            links.push((name, data));
            continue;
        }
        let path = into.join(&name);
        write(&path, &data)?;
        if mode & 0o111 != 0 {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    for (name, target) in links {
        let target = std::str::from_utf8(&target).map_err(|_| format("a link in xtool's package is not a path"))?;
        // Up some folders, then down by name (as every framework link is),
        // never above the app's own folder.
        let ups = target.split('/').take_while(|part| *part == "..").count();
        let down: Vec<&str> = target.split('/').skip(ups).collect();
        if target.starts_with('/') || down.iter().any(|part| matches!(*part, "" | "." | "..")) || ups >= name.matches('/').count() {
            return Err(format("a link in xtool's package points outside it"));
        }
        let path = into.join(&name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::os::unix::fs::symlink(target, &path)?;
    }
    Ok(())
}

/// Checks the unpacked app's signature with macOS's own codesign: a copy
/// that does not match what its developer signed is refused by Gatekeeper
/// as damaged, so it is never kept.
fn verify_app(app: &Path, work: &Path) -> Result<()> {
    std::fs::create_dir_all(work)?;
    let ran = run(Command::new("/usr/bin/codesign").args(["--verify", "--deep", "--strict"]).arg(app), work, Duration::from_secs(120));
    let _ = std::fs::remove_dir_all(work);
    match ran?.code {
        Some(0) => Ok(()),
        _ => Err(format("xtool's app is not as its developer signed it")),
    }
}

/// Gives the app `identifier` in its Info.plist, and returns its executable.
fn name_app(app: &Path, identifier: &str) -> Result<PathBuf> {
    let mut info = dictionary(&std::fs::read(app.join("Info.plist"))?, "the app's Info.plist")?;
    let executable = app.join(info.get("CFBundleExecutable").and_then(Value::as_string).unwrap_or_default());
    info.insert("CFBundleIdentifier".into(), identifier.into());
    let mut bytes = Vec::new();
    Value::Dictionary(info).to_writer_xml(&mut bytes).map_err(|e| format(e.to_string()))?;
    std::fs::write(app.join("Info.plist"), bytes)?;
    Ok(executable)
}

/// Resize APFS's identifier: what xtool is given (it puts its own prefix
/// for the Apple ID's team in front), and what a team's name follows with
/// Xcode ([`identifier`]).
pub const RESIZE_APFS: &str = "org.orchardlinux.resize-apfs";

/// How long `xtool install` may take: signing, the Apple side and the copy
/// to the device, as long as the Xcode route's install may.
const XTOOL_INSTALL: Duration = Duration::from_secs(600);
/// How long a question of xtool's waits before it ends the run: nobody
/// can answer it here.
const XTOOL_QUESTION: Duration = Duration::from_secs(5);

/// The questions `xtool install` asks, by its source (2.0.0-beta.2,
/// Sources/XToolSupport): with a free Apple ID, at most a few development
/// certificates may exist, and xtool lists the ones it must revoke to make
/// its own and asks "Continue? (yes/no): " (XToolInstallerDelegate). The
/// person chose this route and signed in: yes. Without an answer xtool
/// prints "Cancelled." and fails (tools#129). The device is chosen with
/// --udid, so "Choose device" never comes; trusting the computer and
/// unlocking the device are asked on the device, and xtool waits for them
/// with a line of its own ("Please tap 'trust' on your device...").
const XTOOL_ANSWERS: &[crate::chain::Answer<'static>] = &[crate::chain::Answer {
    prompt: "Continue? (yes/no):",
    after: "certificates must be revoked",
    reply: "yes",
    note: "Replacing the Apple ID's old development certificate (a free Apple ID may have only a few)",
}];

/// xtool's environment: the macOS app starts its window without XTL_CLI;
/// the AppImage runs without FUSE when it unpacks itself.
fn xtool_env(command: &mut Command) -> &mut Command {
    command.env("XTL_CLI", "1").env("APPIMAGE_EXTRACT_AND_RUN", "1")
}

fn xtool_command(xtool: &Path) -> Command {
    let mut command = Command::new(xtool);
    xtool_env(&mut command);
    command
}

/// `text` without colors and with every email address (the Apple ID) left
/// out: what xtool says goes into the run log, which people post.
fn xtool_clean(text: &str) -> String {
    without_addresses(&crate::chain::plain(text))
}

fn without_addresses(text: &str) -> String {
    let local = |c: char| c.is_ascii_alphanumeric() || "._%+-".contains(c);
    let domain = |c: char| c.is_ascii_alphanumeric() || ".-".contains(c);
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('@') {
        let start = rest[..at].rfind(|c: char| !local(c)).map_or(0, |i| i + 1);
        let end = rest[at + 1..].find(|c: char| !domain(c)).map_or(rest.len(), |i| at + 1 + i);
        let host = rest[at + 1..end].trim_end_matches('.');
        if start < at && host.contains('.') {
            out.push_str(&rest[..start]);
            out.push_str("<Apple ID>");
            rest = &rest[at + 1 + host.len()..];
        } else {
            out.push_str(&rest[..=at]);
            rest = &rest[at + 1..];
        }
    }
    out.push_str(rest);
    out
}

/// One xtool command, followed like palera1n: its output line by line in
/// the run log and, through `say`, in the window's Details; no input, so
/// a question it asks ends it instead of waiting forever.
fn xtool_run(executor: &Executor, xtool: &Path, args: &[std::ffi::OsString], limit: Duration, say: &dyn Fn(&str)) -> Result<crate::chain::Followed> {
    let mut command = crate::terminal::command(xtool, args);
    xtool_env(&mut command);
    let watch = crate::chain::Watch { label: "xtool", limit, question: Some(XTOOL_QUESTION), clean: xtool_clean, answers: XTOOL_ANSWERS };
    crate::chain::run_followed(command, executor.log_file("xtool")?, &watch, say)
}

/// What an xtool run that did not succeed comes to, with its last lines.
fn xtool_failure(what: &str, ran: &crate::chain::Followed) -> Error {
    use crate::chain::Ended;
    let last = ran.last(8);
    let said = if last.is_empty() { String::new() } else { std::format!("\nxtool's last lines:\n{last}") };
    fail(match &ran.ended {
        Ended::Asked(question) => std::format!("xtool is asking: {question}{said}"),
        Ended::TimedOut => std::format!("{what}: xtool did not finish within {} minutes and was stopped{said}", XTOOL_INSTALL.as_secs() / 60),
        // Its prompt read the input's end, and the question did not show.
        Ended::Exited(_) if ran.lines.last().is_some_and(|l| l.ends_with("Cancelled.")) => {
            std::format!("{what}: xtool asked a question that cannot be answered here, and cancelled{said}")
        }
        Ended::Exited(status) => std::format!("{what} (xtool: {status}){said}"),
    })
}

/// Whether xtool holds an Apple sign-in, by `xtool auth status`.
fn xtool_signed_in(executor: &Executor, xtool: &Path, say: &dyn Fn(&str)) -> Result<bool> {
    let ran = xtool_run(executor, xtool, &["auth".into(), "status".into()], Duration::from_secs(120), say)?;
    let ok = matches!(ran.ended, crate::chain::Ended::Exited(s) if s.success());
    Ok(ok && ran.lines.iter().any(|l| l.starts_with("Logged in")))
}

/// Signs and installs with xtool. Without a sign-in it signs in first, in
/// this terminal: it may ask for the Apple ID, its password and the
/// two-factor code (which go to Apple only). Without a terminal (the
/// installer window signs in through [`login`] before) it says so.
fn with_xtool(executor: &Executor, prepared: &Prepared, work: &Path, udid: &str, base: &str, say: &dyn Fn(&str)) -> Result<()> {
    use std::io::IsTerminal;
    let xtool = xtool(executor)?;
    // Our own name, not Dopamine's: the copy never stands in for a Dopamine
    // the person installed themselves.
    name_app(&prepared.app, base)?;
    let ipa = work.join("app.ipa");
    std::fs::write(&ipa, prepared.ipa()?)?;
    if !xtool_signed_in(executor, &xtool, say)? {
        if !std::io::stdin().is_terminal() {
            return Err(fail("xtool holds no Apple sign-in any more: sign in with your Apple ID again"));
        }
        say("Sign in with your Apple ID. xtool keeps the session for later runs.");
        // In the person's terminal, as it is: what they type stays there.
        // Its stderr too, not the run log's capture of it: xtool's errors
        // may repeat what was typed.
        orchard_cache::runlog::line("xtool", "auth login, in the terminal");
        let mut command = xtool_command(&xtool);
        command.args(["auth", "login", "--mode", "password"]);
        if let Some(terminal) = orchard_cache::runlog::terminal_stderr() {
            command.stderr(terminal);
        }
        let status = command.status()?;
        orchard_cache::runlog::line("xtool", &std::format!("auth login ended ({status})"));
        if !status.success() {
            return Err(fail("signing in to your Apple ID failed"));
        }
    }
    say("Signing and installing with xtool");
    let args = ["install".into(), "--usb".into(), "--udid".into(), udid.into(), ipa.into_os_string()];
    let ran = xtool_run(executor, &xtool, &args, XTOOL_INSTALL, say)?;
    match ran.ended {
        crate::chain::Ended::Exited(status) if status.success() => Ok(()),
        _ => Err(xtool_failure("signing or installing the app failed", &ran)),
    }
}

/// Who signs the app.
pub enum Signer {
    /// The Apple ID Xcode is signed in to, by its team (one of [`teams`]).
    Xcode { team: String },
    /// xtool, with an Apple ID it signs in to itself.
    Xtool,
}

/// Puts an app (`access`: Resize APFS, or the installer's companion) into
/// the pinned Dopamine, signs it and installs it on the device `udid`.
/// `base` is the app's identifier, as [`RESIZE_APFS`]. `say` is told each step.
pub fn install(executor: &Executor, access: &Access, signer: &Signer, udid: &str, base: &str, say: &dyn Fn(&str)) -> Result<()> {
    install_into(executor, Host::Dopamine, access, signer, udid, base, say)
}

/// [`install`] into the given host app. Amethyst is signed by xtool only.
pub fn install_into(executor: &Executor, host: Host, access: &Access, signer: &Signer, udid: &str, base: &str, say: &dyn Fn(&str)) -> Result<()> {
    if host == Host::Amethyst && !matches!(signer, Signer::Xtool) {
        return Err(fail("Xcode builds nothing for iOS 12 and 13: the Amethyst app is signed with xtool"));
    }
    let udid = &apple_form(udid);
    say(&std::format!("Fetching {}", host.name()));
    let ipa = std::fs::read(executor.download(&host.receipt())?)?;
    let work = executor.cache().join("work").join(format!("resize-sign-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    let done = (|| {
        say("Putting the app into it");
        let prepared = prepare(ipa, access, &work.join("app"))?;
        let team = match signer {
            Signer::Xtool => return with_xtool(executor, &prepared, &work, udid, base, say),
            Signer::Xcode { team } => team,
        };
        let app = &prepared.app;
        // The profile is for one identifier: the one the app is signed under.
        let bundle = std::format!("{base}.{}", team.to_lowercase());
        // Xcode makes one in seconds to a minute; the one of an earlier
        // run is taken while it lasts and its certificate is still there.
        let kept = executor.cache().join("companion").join("profiles").join(std::format!("{bundle}-{}", udid.to_ascii_lowercase()));
        let (profile, entitlements, sha1) = match kept_profile(&kept, &work) {
            Some(known) => {
                say("Using the signing profile from last time");
                known
            }
            None => {
                say("Making a signing profile with Xcode");
                let made = provision(&work, team, udid, &bundle)?;
                keep_profile(&kept, &made);
                made
            }
        };
        say("Signing");
        sign(app, &work, &bundle, &profile, &entitlements, &sha1)?;
        say("Installing on the device");
        // Followed like xtool: its lines in the run log and the Details.
        let args: Vec<std::ffi::OsString> = ["devicectl", "device", "install", "app", "--device", udid].iter().map(Into::into).chain([app.as_os_str().to_owned()]).collect();
        let watch = crate::chain::Watch { label: "devicectl", limit: Duration::from_secs(600), question: Some(XTOOL_QUESTION), clean: crate::chain::plain, answers: &[] };
        let ran = crate::chain::run_followed(crate::terminal::command(Path::new("/usr/bin/xcrun"), &args), executor.log_file("devicectl")?, &watch, say)?;
        match &ran.ended {
            crate::chain::Ended::Exited(status) if status.success() => Ok(()),
            ended => {
                // A kept profile may be why: the next try makes a new one.
                let _ = std::fs::remove_dir_all(&kept);
                let why = match ended {
                    crate::chain::Ended::Asked(question) => std::format!("devicectl is asking: {question}"),
                    crate::chain::Ended::TimedOut => "devicectl did not finish within 10 minutes and was stopped".to_owned(),
                    crate::chain::Ended::Exited(status) => std::format!("devicectl: {status}"),
                };
                Err(fail(std::format!("installing the app failed ({why}):\n{}", ran.last(8))))
            }
        }
    })();
    let _ = std::fs::remove_dir_all(&work);
    done
}

/// The pinned Dopamine or Amethyst, into the cache ahead of its use.
pub fn fetch(executor: &Executor, host: Host) -> Result<()> {
    executor.download(&host.receipt()).map(drop)
}

/// Whether xtool holds an Apple sign-in from an earlier run.
pub fn signed_in(executor: &Executor) -> Result<bool> {
    let xtool = xtool(executor)?;
    xtool_signed_in(executor, &xtool, &|_| {})
}

/// What a sign-in came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    /// Apple sent a code to the user's devices and waits for it.
    Code,
    Done,
    /// In xtool's words (Apple's, where it passes them on).
    Refused(String),
}

/// A sign-in with xtool under way, without a terminal: the Apple ID, the
/// password and the code go in on its input, where xtool asks for them
/// (`Console.prompt`, 2.0.0-beta.6), never on its command line. They go to
/// Apple only: never written anywhere (the run log hides them from the
/// moment they are given), and left out of what xtool says should it
/// repeat them.
pub struct Login {
    child: std::process::Child,
    input: std::process::ChildStdin,
    said: std::sync::Arc<std::sync::Mutex<String>>,
    /// How much of what xtool said was looked at already.
    seen: usize,
    /// How much of it is in the run log.
    logged: usize,
    /// The Apple ID, the password and the codes given.
    secrets: Vec<String>,
}

pub fn login(executor: &Executor, apple_id: &str, password: &str) -> Result<Login> {
    let xtool = xtool(executor)?;
    Login::start(&mut login_command(&xtool), apple_id, password)
}

/// `xtool auth login` for [`login`]: nothing of the sign-in on its command
/// line, which other programs on the computer can read.
fn login_command(xtool: &Path) -> Command {
    let mut command = xtool_command(xtool);
    command.args(["auth", "login", "--mode", "password"]);
    command
}

impl Login {
    /// xtool asks "Apple ID: ", then "Password: ": both answered at once.
    fn start(command: &mut Command, apple_id: &str, password: &str) -> Result<Login> {
        use std::io::{Read, Write};
        orchard_cache::runlog::secret(apple_id);
        orchard_cache::runlog::secret(password);
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let mut input = child.stdin.take().expect("piped");
        input.write_all(std::format!("{}\n{password}\n", apple_id.trim()).as_bytes())?;
        let said = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        for mut stream in [Box::new(child.stdout.take().expect("piped")) as Box<dyn Read + Send>, Box::new(child.stderr.take().expect("piped"))] {
            let said = said.clone();
            std::thread::spawn(move || {
                let mut buffer = [0u8; 256];
                while let Ok(n @ 1..) = stream.read(&mut buffer) {
                    said.lock().expect("said").push_str(&String::from_utf8_lossy(&buffer[..n]));
                }
            });
        }
        orchard_cache::runlog::line("xtool", "auth login, signing in with the Apple ID given in the window");
        Ok(Login { child, input, said, seen: 0, logged: 0, secrets: vec![apple_id.trim().to_owned(), password.to_owned()] })
    }

    /// What xtool said so far, without the secrets and the Apple ID; its
    /// new whole lines go into the run log.
    fn captured(&mut self) -> String {
        let mut said = self.said.lock().expect("said").clone();
        for secret in self.secrets.iter().filter(|s| !s.trim().is_empty()) {
            said = said.replace(secret.as_str(), "•••");
        }
        let said = xtool_clean(&said);
        if let Some(end) = said[self.logged.min(said.len())..].rfind('\n').map(|i| self.logged + i + 1) {
            orchard_cache::runlog::line("xtool", &said[self.logged..end]);
            self.logged = end;
        }
        said
    }

    /// Waits for what xtool comes to next: its end, or a question (after
    /// the password, the only one is the code).
    pub fn next(&mut self, within: Duration) -> Asked {
        let until = Instant::now() + within;
        loop {
            let said = self.captured();
            if let Ok(Some(status)) = self.child.try_wait() {
                // What it printed last may still be on its way.
                std::thread::sleep(Duration::from_millis(200));
                let said = self.captured();
                orchard_cache::runlog::line("xtool", &std::format!("{}\nauth login ended ({status})", &said[self.logged.min(said.len())..]));
                self.logged = said.len();
                let error = said.rsplit("Error:").next().filter(|_| said.contains("Error:")).map(|e| e.trim().to_owned());
                return match (status.success(), error) {
                    (_, Some(error)) => Asked::Refused(error),
                    (true, None) => Asked::Done,
                    (false, None) => Asked::Refused(said.trim().lines().last().unwrap_or("xtool stopped").to_owned()),
                };
            }
            let new = &said[self.seen.min(said.len())..];
            // An Apple ID in more than one team: xtool lists them ("Select
            // a team", "0: Name (TEAMID)", …) and asks "Choice (0-N): "
            // (AuthCommand, 2.0.0-beta.2). The first one is taken; the run
            // log says which.
            if let Some(at) = new.rfind("Select a team") {
                let rest = new[at..].trim_end();
                if rest.ends_with("):") && rest.lines().last().is_some_and(|l| l.trim_start().starts_with("Choice (")) {
                    let first = rest.lines().find(|l| l.trim_start().starts_with("0:")).unwrap_or("0").trim().to_owned();
                    orchard_cache::runlog::line("xtool", &std::format!("(orchard chooses the first team: {first})"));
                    self.seen = said.len();
                    if let Err(e) = { use std::io::Write; self.input.write_all(b"0\n") } {
                        return Asked::Refused(std::format!("xtool asked for a team and took no answer ({e})"));
                    }
                    continue;
                }
            }
            // After "Logging in...": a line that ends in a colon waits for an answer.
            if let Some(at) = new.find("Logging in") {
                let rest = new[at..].trim_end();
                if rest.ends_with(':') && rest.lines().count() > 1 {
                    self.seen = said.len();
                    return Asked::Code;
                }
            }
            if Instant::now() > until {
                let _ = self.child.kill();
                orchard_cache::runlog::line("xtool", "auth login: Apple did not answer in time, stopped");
                return Asked::Refused("Apple did not answer in time".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn code(&mut self, code: &str) -> Result<()> {
        use std::io::Write;
        orchard_cache::runlog::secret(code.trim());
        self.secrets.push(code.trim().to_owned());
        self.input.write_all(std::format!("{}\n", code.trim()).as_bytes())?;
        Ok(())
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locked_device_is_said_plainly_and_xcodes_errors_alone_otherwise() {
        let locked = "Command line invocation:\n    xcodebuild -project x\n{ platform:iOS, error:iPhone needs to be unlocked to enable development services }";
        assert_eq!(provision_failure(locked), "Your iPad is locked. Unlock it and keep it unlocked, then try again.");
        let other = "Command line invocation:\n    xcodebuild\nxcodebuild: error: No Accounts: Add a new account in Accounts settings.\n";
        assert_eq!(provision_failure(other), "Xcode could not make a signing profile for the device:\nxcodebuild: error: No Accounts: Add a new account in Accounts settings.");
        assert_eq!(apple_form("00008020-001a2b3c4d5e6f7a"), "00008020-001A2B3C4D5E6F7A");
        assert_eq!(apple_form("0123456789abcdef0123456789abcdef01234567"), "0123456789abcdef0123456789abcdef01234567");
    }

    /// A 64-bit Mach-O with one segment whose one section starts at
    /// `first`, and room after its load commands.
    fn program(first: u32) -> Vec<u8> {
        let mut m = vec![0u8; first as usize + 16];
        m[..4].copy_from_slice(&0xfeed_facfu32.to_le_bytes());
        m[16..20].copy_from_slice(&1u32.to_le_bytes());
        m[20..24].copy_from_slice(&152u32.to_le_bytes());
        m[32..36].copy_from_slice(&0x19u32.to_le_bytes());
        m[36..40].copy_from_slice(&152u32.to_le_bytes());
        m[32 + 64..32 + 68].copy_from_slice(&1u32.to_le_bytes());
        m[32 + 72 + 48..32 + 72 + 52].copy_from_slice(&first.to_le_bytes());
        m
    }

    #[test]
    fn a_library_is_added_in_the_room_after_the_load_commands() {
        let before = program(4096);
        let after = add_to_slice(&before, LIBRARY).unwrap();
        assert_eq!(after.len(), before.len());
        assert_eq!(le32(&after, 16).unwrap(), 2);
        let added = (le32(&after, 20).unwrap() - 152) as usize;
        assert_eq!(added % 8, 0);
        assert_eq!(le32(&after, 184).unwrap(), 0xc);
        assert_eq!(&after[184 + 24..184 + 24 + LIBRARY.len()], LIBRARY.as_bytes());
        // Added once: a second time changes nothing.
        assert_eq!(add_to_slice(&after, LIBRARY).unwrap(), after);
        // No room, and not a 64-bit program.
        assert!(add_to_slice(&program(200), LIBRARY).is_err());
        assert!(add_to_slice(&[0u8; 64], LIBRARY).is_err());
    }

    #[test]
    fn each_architecture_of_a_fat_program_gets_it() {
        let slice = program(4096);
        let mut fat = vec![0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 1];
        fat.extend([0u8; 8]);
        fat.extend(64u32.to_be_bytes());
        fat.extend((slice.len() as u32).to_be_bytes());
        fat.resize(64, 0);
        fat.extend(&slice);
        let after = add_library(&fat).unwrap();
        assert_eq!(le32(&after[64..], 16).unwrap(), 2);
        assert_eq!(&after[..64], &fat[..64]);
    }

    /// An IPA of one app named `name`, with `executable` and an Info.plist
    /// naming `identifier`.
    fn ipa(name: &str, identifier: &str, executable: &[u8]) -> Vec<u8> {
        let mut info = plist::Dictionary::new();
        info.insert("CFBundleExecutable".into(), name.into());
        info.insert("CFBundleIdentifier".into(), identifier.into());
        info.insert("UIApplicationSceneManifest".into(), plist::Dictionary::new().into());
        let mut bytes = Vec::new();
        Value::Dictionary(info).to_writer_xml(&mut bytes).unwrap();
        let app = format!("Payload/{name}.app/");
        orchard_formats::zip::write(&[
            (format!("{app}{name}"), executable.to_vec(), 0o755),
            (format!("{app}Info.plist"), bytes, 0o644),
            (format!("{app}basebins.tar"), b"theirs".to_vec(), 0o644),
        ])
        .unwrap()
    }

    /// `program` with each of `names` after it, as an executable holds them.
    fn with_names(names: &[&str]) -> Vec<u8> {
        let mut m = program(4096);
        for name in names {
            m.extend(name.as_bytes());
            m.push(0);
        }
        m
    }

    fn part(host: Option<Vec<u8>>) -> Access {
        let mut info = plist::Dictionary::new();
        info.insert("CFBundleDisplayName".into(), "Resize APFS".into());
        let mut bytes = Vec::new();
        Value::Dictionary(info).to_writer_xml(&mut bytes).unwrap();
        Access { info: bytes, library: b"library".to_vec(), resources: vec![("resize-helper.payload".into(), b"helper".to_vec())], host }
    }

    #[test]
    fn amethysts_executable_built_from_source_takes_the_official_ones_place() {
        let dir = std::env::temp_dir().join(format!("orchard-amethyst-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let official = ipa("Amethyst", AMETHYST_IDENTIFIER, &with_names(&AMETHYST_INTERFACE[6..]));
        let built = with_names(AMETHYST_INTERFACE);
        let prepared = prepare(official.clone(), &part(Some(built)), &dir.join("a")).unwrap();
        let executable = std::fs::read(prepared.app.join("Amethyst")).unwrap();
        assert!(executable.windows(14).any(|w| w == b"_run_jailbreak"), "the built executable is in place");
        assert!(executable.windows(LIBRARY.len()).any(|w| w == LIBRARY.as_bytes()), "and loads the library");
        assert_eq!(std::fs::read(prepared.app.join("basebins.tar")).unwrap(), b"theirs");
        assert_eq!(std::fs::read(prepared.app.join("Frameworks/ResizeAccess.dylib")).unwrap(), b"library");
        // The official executable alone is stripped: refused, by name.
        let stripped = prepare(official.clone(), &part(Some(with_names(&AMETHYST_INTERFACE[6..]))), &dir.join("b")).err().unwrap();
        assert!(stripped.to_string().contains("_run_jailbreak"), "{stripped}");
        // Amethyst needs the part with the built executable, and Dopamine refuses it.
        assert!(prepare(official, &part(None), &dir.join("c")).is_err());
        let dopamine = ipa("Dopamine", "com.opa334.Dopamine", &with_names(INTERFACE));
        assert!(prepare(dopamine.clone(), &part(Some(with_names(AMETHYST_INTERFACE))), &dir.join("d")).is_err());
        assert!(prepare(dopamine, &part(None), &dir.join("e")).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_amethyst_interface_is_the_one_resize_apfs_checks() {
        // resize-apfs scripts/embed.py: AMETHYST_SYMBOLS with an underscore, then AMETHYST_NAMES.
        assert_eq!(AMETHYST_INTERFACE.iter().filter(|n| n.starts_with('_')).count(), 6);
        assert!(AMETHYST_INTERFACE[6..].iter().all(|n| !n.starts_with('_')));
    }

    /// xtool's sign-in played by the shell: it repeats what it is given,
    /// as a careless tool might.
    #[test]
    fn the_password_and_the_code_are_never_in_what_xtool_said() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf 'Apple ID: '; read u; printf 'Password: '; read p; echo; echo \"Logging in as $u with $p\"; printf 'Code:'; read c; echo \"Error: code $c refused for $p and $u\"; exit 1"]);
        let mut login = Login::start(&mut command, " Some.One@example.com ", "hunter2-secret").unwrap();
        assert_eq!(login.next(Duration::from_secs(20)), Asked::Code);
        login.code("123456").unwrap();
        let Asked::Refused(why) = login.next(Duration::from_secs(20)) else { panic!("refused") };
        let captured = login.captured();
        for text in [&why, &captured] {
            assert!(!text.contains("hunter2-secret") && !text.contains("123456") && !text.to_lowercase().contains("someone@"), "{text}");
        }
        assert!(captured.contains("Logging in as ••• with •••"), "{captured}");
        assert_eq!(why, "code ••• refused for ••• and •••");
        // Nor on xtool's command line, which `ps` shows.
        let command = login_command(Path::new("xtool"));
        let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args, ["auth", "login", "--mode", "password"]);
    }

    /// `xtool install` played by the shell, with its prompts as its
    /// source prints them (2.0.0-beta.2): it installs only on "yes".
    fn mock_xtool(script: &str, say: &dyn Fn(&str)) -> crate::chain::Followed {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("xtool.log");
        let command = crate::terminal::command(Path::new("/bin/sh"), &["-c", script]);
        let watch = crate::chain::Watch { label: "xtool", limit: Duration::from_secs(30), question: Some(Duration::from_millis(500)), clean: xtool_clean, answers: XTOOL_ANSWERS };
        crate::chain::run_followed(command, (std::fs::File::create(&path).unwrap(), path), &watch, say).unwrap()
    }

    /// `xtool auth status` as its source prints it (AuthCommand,
    /// 2.0.0-beta.6): the Apple ID stays out of xtool's own file, kept in
    /// the cache's logs next to the run log.
    #[test]
    fn the_apple_id_is_left_out_of_xtools_own_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("xtool.log");
        let command = crate::terminal::command(Path::new("/bin/sh"), &["-c", "printf 'Logged in.\\n- Apple ID: some.one@icloud.com\\n- Team ID: AAAA\\n'"]);
        let watch = crate::chain::Watch { label: "xtool", limit: Duration::from_secs(30), question: None, clean: xtool_clean, answers: &[] };
        let ran = crate::chain::run_followed(command, (std::fs::File::create(&path).unwrap(), path.clone()), &watch, &|_| {}).unwrap();
        let kept = std::fs::read_to_string(&path).unwrap();
        assert!(kept.contains("- Apple ID: <Apple ID>") && !kept.contains("some.one"), "{kept}");
        assert!(ran.lines.iter().all(|l| !l.contains("some.one")), "{:?}", ran.lines);
    }

    const REVOKE: &str = "echo 'Installing to device: iPhone (udid: 0000)'; printf '\\n[Logging in] ...'; \
        printf '\\nThe following certificates must be revoked:\\n- Apple Development: me (expires Dec 9, 2026)\\n'; \
        printf 'Continue? (yes/no): '; read a; \
        if [ \"$a\" = yes ]; then printf '\\n[Installing] 100%%\\nSuccessfully installed!\\n'; else echo Cancelled. >&2; exit 1; fi";

    #[test]
    fn xtool_is_told_yes_to_replacing_the_certificate() {
        let said = std::cell::RefCell::new(Vec::new());
        let ran = mock_xtool(REVOKE, &|l| said.borrow_mut().push(l.to_owned()));
        assert!(matches!(ran.ended, crate::chain::Ended::Exited(s) if s.success()), "{:?} {:?}", ran.ended, ran.lines);
        let said = said.borrow();
        assert!(said.iter().any(|l| l.starts_with("Replacing the Apple ID's old development certificate")), "{said:?}");
        assert_eq!(said.last().map(String::as_str), Some("Successfully installed!"));
    }

    #[test]
    fn a_question_of_xtools_with_no_known_answer_is_surfaced() {
        // "Continue?" without the certificates before it is not that question.
        let ran = mock_xtool("echo 'Choose device'; echo '0: iPhone'; echo '1: iPad'; printf 'Choice (0-1): '; read c; echo $c", &|_| {});
        let failed = xtool_failure("signing or installing the app failed", &ran).to_string();
        assert!(failed.contains("xtool is asking: Choice (0-1):"), "{failed}");
        let ran = mock_xtool("printf 'Continue? (yes/no): '; read a; echo $a", &|_| {});
        assert!(matches!(ran.ended, crate::chain::Ended::Asked(ref q) if q == "Continue? (yes/no):"), "{:?}", ran.ended);
    }

    #[test]
    fn the_sign_in_takes_the_first_team_of_several() {
        let mut command = Command::new("sh");
        command.args(["-c", "read u; read p; echo 'Logging in...'; printf '\\nSelect a team\\n0: Me (AAAA)\\n1: Work (BBBB)\\n'; printf 'Choice (0-1): '; read t; [ \"$t\" = 0 ]"]);
        let mut login = Login::start(&mut command, "me@example.com", "hunter2-secret").unwrap();
        assert_eq!(login.next(Duration::from_secs(20)), Asked::Done);
    }

    #[test]
    fn the_apple_id_is_left_out_of_xtools_lines() {
        assert_eq!(xtool_clean("Logged in as \u{1b}[1ma.b+c@icloud.com\u{1b}[0m."), "Logged in as <Apple ID>.");
        assert_eq!(without_addresses("@ and x@y and (me@mail.example.org)"), "@ and x@y and (<Apple ID>)");
    }

    #[test]
    fn the_identifier_is_one_per_team() {
        assert_eq!(identifier("ABCDE12345"), "org.orchardlinux.resize-apfs.abcde12345");
    }

    fn app_zip(link: &str) -> Vec<u8> {
        let m = |name: &str, data: &[u8], mode: u32| (name.to_owned(), data.to_vec(), mode);
        orchard_formats::zip::write(&[
            m("x.app/", b"", 0o40755),
            m("x.app/Contents/MacOS/x", b"program", 0o100755),
            m("x.app/Contents/Frameworks/p.framework/Versions/A/p", b"library", 0o100755),
            m("x.app/Contents/Frameworks/p.framework/Versions/Current", b"A", 0o120755),
            m("x.app/Contents/Frameworks/p.framework/p", link.as_bytes(), 0o120755),
        ])
        .unwrap()
    }

    /// xtool's frameworks hold links that its signature covers: they stay
    /// links, as in the package ("damaged" in Gatekeeper's words otherwise).
    #[test]
    fn an_app_keeps_its_links() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        unpack_app(&app_zip("Versions/Current/p"), dir.path()).unwrap();
        let framework = dir.path().join("x.app/Contents/Frameworks/p.framework");
        assert_eq!(std::fs::read_link(framework.join("p")).unwrap(), Path::new("Versions/Current/p"));
        assert_eq!(std::fs::read_link(framework.join("Versions/Current")).unwrap(), Path::new("A"));
        assert_eq!(std::fs::read(framework.join("p")).unwrap(), b"library");
        assert_eq!(std::fs::metadata(dir.path().join("x.app/Contents/MacOS/x")).unwrap().permissions().mode() & 0o777, 0o755);
    }

    #[test]
    fn an_app_link_never_points_outside_it() {
        for link in ["/etc/passwd", "../../../../x", "../../../../../x", "Versions/../../../../../x", "./p", "Versions//p"] {
            let dir = tempfile::tempdir().unwrap();
            assert!(unpack_app(&app_zip(link), dir.path()).is_err(), "{link}");
        }
        let dir = tempfile::tempdir().unwrap();
        unpack_app(&app_zip("../../MacOS/x"), dir.path()).unwrap();
    }

    /// The pinned xtool app, unpacked as Orchard does, is the one its
    /// developer signed and notarized. Needs the 56 MB package: run with
    /// ORCHARD_XTOOL_ZIP=<path to xtool.app.zip>.
    #[test]
    #[cfg(target_os = "macos")]
    fn the_pinned_xtool_keeps_its_signature() {
        let Ok(zip) = std::env::var("ORCHARD_XTOOL_ZIP") else { return };
        let dir = tempfile::tempdir().unwrap();
        unpack_app(&std::fs::read(zip).unwrap(), dir.path()).unwrap();
        verify_app(&dir.path().join("xtool.app"), &dir.path().join("verify")).unwrap();
    }
}
