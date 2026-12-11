//! A distribution checkout as a project: its own script builds the release.
//!
//! `orchard.toml` with a `[release]` table at the root of a distribution's
//! checkout makes it one. `build` runs its entry as
//!
//! ```text
//! ENTRY --version VERSION --output out/releases/VERSION [--platform NAME ...]
//! ```
//!
//! with `ORCHARD_CHECKOUT` naming orchard's data and producers and
//! `ORCHARD_PYTHON` the Python for a `.py` entry, and `--inputs FILE`: the
//! orchard parts the release declares (`inputs` in its `orchard.toml`),
//! got here first (from the cache, built, or a dev build's) and handed over
//! as one inputs document. The entry never calls this tool. It writes a
//! release directory with the `index.toml` that pins it. The index and every file it pins are then
//! checked, and the build is recorded in `out/releases/latest.json`. The
//! distribution owns how its image is made; orchard owns the release format.
use crate::explain::quote;
use crate::inputs;
use crate::project::{Platforms, Release};
use crate::{invalid, read_text, write_text, Build};
use orchard_cache::component::digest;
use orchard_cache::{Code, Context, Error, Result};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const LATEST: &str = "out/releases/latest.json";

/// `dev-YYYYMMDD-HHMMSS` (UTC): a new local version for every build.
pub fn default_version(now: SystemTime) -> String {
    let seconds = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rest) = (seconds / 86400, seconds % 86400);
    // Days since 1970 as a date of the proleptic Gregorian calendar.
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "dev-{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

fn valid_version(version: &str) -> bool {
    let mut chars = version.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && version.len() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
}

/// What a distribution build is given.
#[derive(Debug, Clone, Default)]
pub struct Request {
    /// Default: a new `dev-…` version.
    pub version: Option<String>,
    /// For an entry that selects platforms; `None` for one that builds all.
    pub platforms: Option<Platforms>,
    pub kernel_tree: Option<PathBuf>,
    /// A checkout of the Orchard package repository.
    pub packages: Option<PathBuf>,
    /// A Mesa tree the image's Mesa is built from, with `packages`' recipe.
    pub mesa_tree: Option<PathBuf>,
}

/// A built release.
#[derive(Debug, Clone)]
pub struct Built {
    pub name: String,
    pub version: String,
    pub index: PathBuf,
    /// The call that built it, as a script.
    pub commands: PathBuf,
}

/// Runs the build entry of the distribution at `root` into
/// `out/releases/VERSION`, checks the release and records it.
pub fn build(build: &Build, root: &Path, distro: &Release, request: &Request) -> Result<Built> {
    let version = request
        .version
        .clone()
        .unwrap_or_else(|| default_version(SystemTime::now()));
    if !valid_version(&version) {
        return Err(invalid(
            "a version is letters, digits and . _ + -, starting with a letter or digit",
        ));
    }
    let output = root.join("out/releases").join(&version);
    if std::fs::symlink_metadata(&output).is_ok() {
        return Err(invalid(format!(
            "{} exists; choose another --version",
            output.display()
        )));
    }
    let releases = output.parent().expect("inside out/releases");
    std::fs::create_dir_all(releases).context(releases.display())?;
    // The parts the release takes, for the platforms it builds: got here,
    // handed to the entry.
    if let Some(tree) = &request.kernel_tree {
        build.say(format!("Kernel from the tree {}", tree.display()));
    }
    let wanted = inputs::Request {
        platforms: match &request.platforms {
            Some(Platforms::Named(names)) => names.clone(),
            Some(Platforms::All) | None => Vec::new(),
        },
        kernel_tree: request.kernel_tree.clone(),
        parts: Some(distro.inputs.clone()),
        ..Default::default()
    };
    let document = inputs::resolve(build, &wanted)?;
    let handed = releases.join(format!("{version}.inputs.json"));
    write_text(&handed, &crate::json::pretty(&document))?;
    let entry = &distro.build;
    let mut argv: Vec<String> = Vec::new();
    if entry.extension().is_some_and(|e| e == "py") {
        argv.push(build.python.to_string_lossy().into_owned());
    }
    argv.extend([
        entry.to_string_lossy().into_owned(),
        "--version".into(),
        version.clone(),
        "--output".into(),
    ]);
    argv.push(output.to_string_lossy().into_owned());
    argv.extend(["--inputs".into(), handed.to_string_lossy().into_owned()]);
    match (&request.platforms, distro.selects_platform) {
        (Some(_), false) => {
            return Err(invalid(format!(
                "{}'s build entry builds every platform and takes no --platform or --device; update the \
                 distribution (orchard.toml [release] selects-platform = true)",
                distro.name
            )))
        }
        (None, true) => {
            return Err(invalid(format!(
                "{} selects its platforms: choose with --platform, --device, orchard.local.toml or the attached board",
                distro.name
            )))
        }
        (Some(Platforms::All), true) => argv.extend(["--platform".to_owned(), "all".to_owned()]),
        (Some(Platforms::Named(names)), true) => {
            argv.extend(names.iter().flat_map(|name| ["--platform".to_owned(), name.clone()]));
        }
        (None, false) => {}
    }
    build.say(format!("+ {}", argv.join(" ")));
    let mut command = std::process::Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .current_dir(root)
        .env("PATH", build.path())
        .env("ORCHARD_PYTHON", &build.python)
        .env("ORCHARD_CHECKOUT", &build.root)
        .env("ORCHARD_CACHE_DIR", build.cache.root())
        .env_remove("ORCHARD_DATA")
        .env_remove("ORCHARD_TOOL")
        .env_remove("ORCHARD_CACHE")
        .env_remove("ORCHARD_KERNEL_TREE");
    let mut shown = String::new();
    if let Some(packages) = &request.packages {
        // The entry builds its image's [orchard] packages from this checkout.
        command.env("ORCHARD_PACKAGES", packages);
        build.say(format!(
            "Orchard packages: recipes that differ from the published ones are built from {} \
             (packages = false in orchard.local.toml: published only)",
            packages.display()
        ));
        shown.push_str(&format!(
            "ORCHARD_PACKAGES={} ",
            quote(&packages.to_string_lossy())
        ));
    }
    if let Some(tree) = &request.mesa_tree {
        if request.packages.is_none() {
            return Err(invalid("a Mesa tree is built with the package repository's recipe: give --packages DIR"));
        }
        // The packages checkout's ci/build-package builds Mesa from the tree,
        // keeping its build in the tree's .orchard-out/.
        let source = format!("mesa={}", tree.display());
        build.say(format!(
            "Mesa from the tree {}, its build kept in {}",
            tree.display(),
            tree.join(crate::kernel::OUT).display()
        ));
        command.env("ORCHARD_PACKAGE_SOURCE", &source);
        shown.push_str(&format!("ORCHARD_PACKAGE_SOURCE={} ", quote(&source)));
    }
    // What ran, as the plain command: the distribution composes the rest itself.
    let commands = releases.join(format!("{version}.commands.sh"));
    let words: Vec<String> = argv.iter().map(|a| quote(a)).collect();
    write_text(
        &commands,
        &format!(
            "#!/bin/sh\n# What orchard build ran for this release (--explain prints it); the build script\n\
             # runs orchard's producers itself, from the data ORCHARD_CHECKOUT names, with the parts in the\n\
             # inputs document (--inputs); how each was got (built, reused, or downloaded from a dev build) is\n\
             # in it, under \"produced\".\n\
             set -eu\ncd {}\nunset ORCHARD_DATA\nPATH={}:$PATH\nexport PATH\n{shown}ORCHARD_CHECKOUT={} {}\n",
            quote(&root.to_string_lossy()),
            quote(&build.python.parent().unwrap_or(Path::new("/")).to_string_lossy()),
            quote(&build.root.to_string_lossy()),
            words.join(" ")
        ),
    )?;
    let running = crate::Running::new();
    let status = crate::to_stderr(&mut command)
        .status()
        .map_err(|e| Error::new(Code::NotFound, e.to_string()).context(&argv[0]))?;
    drop(running);
    crate::interrupted()?;
    let shown_entry = entry.strip_prefix(root).unwrap_or(entry).display();
    if !status.success() {
        return Err(Error::new(
            Code::Build,
            format!("{shown_entry} failed ({status})"),
        ));
    }
    let index = output.join("index.toml");
    if !index.is_file() {
        return Err(Error::new(
            Code::Build,
            format!("{shown_entry} wrote no {}", index.display()),
        ));
    }
    for (name, built_as) in verify_index(&index)? {
        if name != distro.name {
            return Err(invalid(format!(
                "the release is {name:?}, but orchard.toml names {:?}",
                distro.name
            )));
        }
        if built_as != version {
            return Err(invalid(format!(
                "the release says version {built_as:?}, but was built as {version:?}"
            )));
        }
    }
    let record = json!({"version": version, "index": format!("{version}/index.toml")});
    write_text(&root.join(LATEST), &crate::json::pretty(&record))?;
    build.say(format!("{} {version}: {}", distro.name, index.display()));
    Ok(Built {
        name: distro.name.clone(),
        version,
        index,
        commands,
    })
}

/// Deletes every release of a checkout but its last build's (with the
/// files beside each that name what it was given and ran).
pub fn keep_latest(root: &Path) -> Result<()> {
    let index = latest(root)?;
    let releases = root.join("out/releases");
    let version = index
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    for item in std::fs::read_dir(&releases).context(releases.display())?.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        let own = [String::new(), ".inputs.json".into(), ".commands.sh".into()]
            .iter()
            .any(|suffix| name == format!("{version}{suffix}"));
        if own || name == "latest.json" {
            continue;
        }
        let path = item.path();
        match item.file_type() {
            Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(&path),
            _ => std::fs::remove_file(&path),
        }
        .context(path.display())?;
    }
    Ok(())
}

/// The index of a checkout's last build.
pub fn latest(root: &Path) -> Result<PathBuf> {
    let record = root.join(LATEST);
    if !record.is_file() {
        return Err(
            Error::new(Code::NotFound, format!("no build in {}", root.display()))
                .hint("run orchard build"),
        );
    }
    let value: serde_json::Value = serde_json::from_str(&read_text(&record)?)
        .map_err(|e| Error::new(Code::Format, e.to_string()))?;
    let index = record
        .parent()
        .expect("inside out/releases")
        .join(value["index"].as_str().unwrap_or(""));
    if !index.is_file() {
        return Err(Error::new(Code::NotFound, "the last build is gone").hint("run orchard build"));
    }
    Ok(index)
}

fn format_error(path: &Path, message: impl Into<String>) -> Error {
    Error::new(Code::Format, message.into()).context(path.display())
}

fn load(path: &Path, kind: &str) -> Result<toml::Table> {
    let table: toml::Table =
        toml::from_str(&read_text(path)?).map_err(|e| format_error(path, e.message()))?;
    if table.get("kind").and_then(toml::Value::as_str) != Some(kind) {
        return Err(format_error(path, format!("expected a {kind} document")));
    }
    Ok(table)
}

/// The file a receipt pins, inside `bundle`: a plain relative path with no
/// links on the way, of the pinned size and SHA-256.
fn verify_file(receipt: &toml::Value, origin: &Path, bundle: &Path) -> Result<PathBuf> {
    let Some(relative) = receipt.get("file").and_then(toml::Value::as_str) else {
        return Err(format_error(origin, "a local release pins files, not URLs"));
    };
    let normal = !relative.contains(['\\', ':'])
        && !relative.chars().any(|c| c.is_control())
        && relative
            .split('/')
            .all(|part| !["", ".", ".."].contains(&part));
    if !normal {
        return Err(format_error(
            origin,
            format!("{relative}: expected a normalized relative path"),
        ));
    }
    let mut path = bundle.to_owned();
    for part in relative.split('/') {
        path.push(part);
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
            return Err(format_error(&path, "linked release file refused"));
        }
    }
    let size = std::fs::metadata(&path)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len());
    let pinned = receipt.get("bytes").and_then(toml::Value::as_integer);
    if size.is_none() || size.map(|s| s as i64) != pinned {
        return Err(format_error(&path, "missing file or byte count differs"));
    }
    if Some(digest(&path)?.as_str()) != receipt.get("sha256").and_then(toml::Value::as_str) {
        return Err(format_error(&path, "SHA-256 differs"));
    }
    Ok(path)
}

/// Every file a release manifest pins.
fn manifest_receipts(manifest: &toml::Table) -> Vec<&toml::Value> {
    let mut found = Vec::new();
    for name in [
        "root",
        "boot",
        "pongo",
        "logo",
        "m1n1",
        "install_tools",
        "board_data",
    ] {
        found.extend(manifest.get(name));
    }
    found.extend(manifest.get("root").and_then(|root| root.get("map")));
    for table in ["cascadia", "m1n1_armv7", "platforms"] {
        for row in manifest
            .get(table)
            .and_then(toml::Value::as_table)
            .into_iter()
            .flat_map(|t| t.values())
        {
            match table {
                "cascadia" | "m1n1_armv7" => found.push(row),
                _ => found.extend(["boot", "layer"].iter().filter_map(|name| row.get(name))),
            }
        }
    }
    found
}

/// Checks a local release: the index, each manifest it pins and every file
/// those pin. Returns each manifest's distro and version.
pub fn verify_index(index: &Path) -> Result<Vec<(String, String)>> {
    let bundle = index.parent().expect("an index is in a directory");
    let document = load(index, "orchard.index")?;
    let text = |table: &toml::Table, key: &str| {
        table
            .get(key)
            .and_then(toml::Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let mut pinned: Vec<&toml::Value> = document.get("release").into_iter().collect();
    pinned.extend(
        document
            .get("releases")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flat_map(|t| t.values()),
    );
    if document.get("release").is_none() {
        return Err(format_error(index, "no [release]"));
    }
    let mut found = Vec::new();
    for receipt in pinned {
        let path = verify_file(receipt, index, bundle)?;
        let manifest = load(&path, "orchard.install")?;
        if text(&manifest, "distro") != text(&document, "distro") {
            return Err(format_error(
                &path,
                "the manifest does not match the index's distro",
            ));
        }
        for file in manifest_receipts(&manifest) {
            verify_file(file, &path, bundle)?;
        }
        found.push((text(&manifest, "distro"), text(&manifest, "version")));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_development_version_is_the_utc_time() {
        let at = |seconds: u64| default_version(UNIX_EPOCH + Duration::from_secs(seconds));
        assert_eq!(at(0), "dev-19700101-000000");
        assert_eq!(at(951_782_400), "dev-20000229-000000");
        assert_eq!(at(1_795_564_799), "dev-20261124-235959");
        assert!(valid_version(&at(1_795_564_799)));
        assert!(!valid_version("-x") && !valid_version("a/b") && !valid_version(""));
    }

    fn release(dir: &Path) -> PathBuf {
        let pin = |name: &str, data: &[u8]| {
            std::fs::write(dir.join(name), data).unwrap();
            format!(
                "{{ file = \"{name}\", bytes = {}, sha256 = \"{}\" }}",
                data.len(),
                crate::json::sha256(data)
            )
        };
        let manifest = format!(
            "schema = 2\nkind = \"orchard.install\"\ndistro = \"demo\"\nversion = \"1.0\"\nroot = {}\npongo = {}\n\
             [platforms.wide]\nboards = [\"aa1\"]\nlayer = {}\n",
            pin("root.blocks.zst", b"root"),
            pin("pongo.bin", b"pongo"),
            pin("platform-wide.tar.gz", b"layer"),
        );
        let index = format!(
            "schema = 2\nkind = \"orchard.index\"\ndistro = \"demo\"\nrelease = {}\n",
            pin("release.toml", manifest.as_bytes())
        );
        std::fs::write(dir.join("index.toml"), index).unwrap();
        dir.join("index.toml")
    }

    #[test]
    fn a_release_is_checked_down_to_its_files() {
        let dir = tempfile::tempdir().unwrap();
        let index = release(dir.path());
        assert_eq!(
            verify_index(&index).unwrap(),
            [("demo".to_owned(), "1.0".to_owned())]
        );
        std::fs::write(dir.path().join("platform-wide.tar.gz"), b"other").unwrap();
        assert!(verify_index(&index)
            .unwrap_err()
            .message
            .contains("SHA-256 differs"));
        std::fs::write(dir.path().join("platform-wide.tar.gz"), b"longer layer").unwrap();
        assert!(verify_index(&index)
            .unwrap_err()
            .message
            .contains("byte count differs"));
        std::fs::remove_file(dir.path().join("pongo.bin")).unwrap();
        assert!(verify_index(&index)
            .unwrap_err()
            .message
            .contains("pongo.bin"));
    }

    #[test]
    fn a_manifest_of_another_distro_or_an_edited_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let index = release(dir.path());
        let text = std::fs::read_to_string(&index)
            .unwrap()
            .replace("distro = \"demo\"", "distro = \"other\"");
        std::fs::write(&index, text).unwrap();
        assert!(verify_index(&index)
            .unwrap_err()
            .message
            .contains("does not match the index's distro"));
        let index = release(dir.path());
        let manifest = dir.path().join("release.toml");
        let edited = std::fs::read_to_string(&manifest)
            .unwrap()
            .replace("1.0", "2.0");
        std::fs::write(&manifest, edited).unwrap();
        assert!(verify_index(&index)
            .unwrap_err()
            .message
            .contains("SHA-256 differs"));
    }

    /// A build entry that writes a release of `name` and records what it
    /// was given.
    const ENTRY: &str = r#"
import hashlib, os, pathlib, shutil, sys
args = sys.argv[1:]
version, out = args[args.index('--version') + 1], pathlib.Path(args[args.index('--output') + 1])
if os.environ.get('FAIL'):
    sys.exit(3)
out.mkdir(parents=True)
def pin(name, data):
    (out / name).write_bytes(data)
    return '{ file = "%s", bytes = %d, sha256 = "%s" }' % (name, len(data), hashlib.sha256(data).hexdigest())
manifest = 'schema = 2\nkind = "orchard.install"\ndistro = "NAME"\nversion = "%s"\nroot = %s\n' % (version, pin('root', b'r'))
(out / 'index.toml').write_text('schema = 2\nkind = "orchard.index"\ndistro = "NAME"\nrelease = %s\n'
                                % pin('release.toml', manifest.encode()))
handed = args[args.index('--inputs') + 1]
given = [os.environ['ORCHARD_CHECKOUT'], handed, os.environ.get('ORCHARD_TOOL', '-'), ' '.join(args[6:]),
         shutil.which('python3')]
(out / 'given').write_text('\n'.join(given))
"#;

    #[test]
    fn a_distributions_entry_builds_its_release() {
        if crate::python().is_err() {
            return;
        }
        let data = crate::platform::tests::data();
        let (cache, checkout) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let store = orchard_cache::store::Store::open(Some(cache.path())).unwrap();
        let say = |_: &str| {};
        let build = Build::new(data.path(), &store, &say).unwrap();
        let root = checkout.path().canonicalize().unwrap();
        std::fs::write(root.join("build.py"), ENTRY.replace("NAME", "demo")).unwrap();
        let distro = |name: &str, selects_platform: bool| Release {
            name: name.to_owned(),
            build: root.join("build.py"),
            selects_platform,
            inputs: Vec::new(),
        };
        let request = Request {
            version: Some("1.0".into()),
            platforms: Some(Platforms::Named(vec!["wide".into()])),
            kernel_tree: Some(PathBuf::from("/trees/linux")),
            packages: None,
            mesa_tree: None,
        };
        let built = super::build(&build, &root, &distro("demo", true), &request).unwrap();
        assert_eq!(built.index, root.join("out/releases/1.0/index.toml"));
        assert_eq!(latest(&root).unwrap(), built.index);
        let given = std::fs::read_to_string(root.join("out/releases/1.0/given")).unwrap();
        let given: Vec<&str> = given.lines().collect();
        assert_eq!(given[0], build.root.to_string_lossy());
        // The parts it declares (none here) come as a document; the tool is not named.
        let handed: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(given[1]).unwrap()).unwrap();
        assert_eq!(handed["platforms"].as_object().unwrap().keys().collect::<Vec<_>>(), ["wide"]);
        assert_eq!(handed["shared"], json!({}));
        assert_eq!(
            &given[2..],
            ["-", "--platform wide", given[4]]
        );
        // The scripts' python3 is the producers', where it comes with one.
        let python3 = build.python.with_file_name("python3");
        if python3.is_file() {
            assert_eq!(given[4], python3.to_string_lossy());
        }
        let commands = std::fs::read_to_string(&built.commands).unwrap();
        assert!(
            commands.contains("--inputs") && !commands.contains("ORCHARD_TOOL"),
            "{commands}"
        );

        // A version is built once; a development version is new every time.
        assert!(super::build(&build, &root, &distro("demo", true), &request)
            .unwrap_err()
            .message
            .contains("exists"));
        // The release has to be the distribution's own.
        let other = Request {
            version: Some("2.0".into()),
            ..request.clone()
        };
        let error = super::build(&build, &root, &distro("other", true), &other).unwrap_err();
        assert!(
            error.message.contains("orchard.toml names \"other\""),
            "{error}"
        );
        // An entry that builds every platform takes no selection, and one that selects needs one.
        let every = Request {
            version: Some("3.0".into()),
            ..request.clone()
        };
        assert!(super::build(&build, &root, &distro("demo", false), &every)
            .unwrap_err()
            .message
            .contains("takes no --platform"));
        let none = Request {
            version: Some("4.0".into()),
            platforms: None,
            ..request.clone()
        };
        assert!(super::build(&build, &root, &distro("demo", true), &none)
            .unwrap_err()
            .message
            .contains("selects its platforms"));
        assert_eq!(latest(&root).unwrap(), built.index);

        // A Mesa tree goes to the packages checkout's build as the source of mesa, and the script says so.
        let mesa = Request {
            version: Some("5.0".into()),
            mesa_tree: Some(PathBuf::from("/trees/mesa")),
            ..request.clone()
        };
        assert!(super::build(&build, &root, &distro("demo", true), &mesa)
            .unwrap_err()
            .message
            .contains("--packages"));
        let mesa = Request {
            packages: Some(PathBuf::from("/checkouts/packages")),
            ..mesa
        };
        let built = super::build(&build, &root, &distro("demo", true), &mesa).unwrap();
        let commands = std::fs::read_to_string(&built.commands).unwrap();
        assert!(
            commands.contains("ORCHARD_PACKAGES=/checkouts/packages ORCHARD_PACKAGE_SOURCE=mesa=/trees/mesa "),
            "{commands}"
        );

        // A checkout that keeps one release keeps the last build's.
        keep_latest(&root).unwrap();
        let mut left: Vec<String> = std::fs::read_dir(root.join("out/releases"))
            .unwrap()
            .map(|item| item.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["5.0", "5.0.commands.sh", "5.0.inputs.json", "latest.json"]);
    }
}
