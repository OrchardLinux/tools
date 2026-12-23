//! `orchard.toml`: what a project builds, one file for RAM payloads and
//! distributions, and `orchard.local.toml`: a developer's own choices for
//! one checkout, never committed.
//!
//! ```toml
//! name = "minimal-boot"           # a RAM payload: init and rootfs/ beside this file
//! [payload]
//! transport = false               # leave the USB session helper out
//! modules = true                  # stage the kernel's modules
//! firmware = true                 # add the booted board's firmware at run
//! tools = ["dropbear", "dropbearkey"]  # the static tools it carries, by their
//!                                 # names in orchard's ram-tools.toml; without
//!                                 # it, every tool that list names
//!
//! name = "minimal-linux"          # a distribution: its own script builds the release
//! [release]
//! build = "tools/build.py"        # relative to this file
//! selects-platform = true         # the script takes --platform
//! inputs = ["kernel", "m1n1", "pongo", "tools"]  # orchard's parts it takes, as --inputs FILE
//! ```
use crate::platform::{boards_by_platform, descriptor};
use crate::{invalid, plain_name, read_text};
use orchard_cache::{Code, Context, Error, Result};
use std::path::{Path, PathBuf};

pub const NAME: &str = "orchard.toml";
pub const LOCAL: &str = "orchard.local.toml";

/// What a project file says the project is.
#[derive(Debug, Clone, PartialEq)]
pub enum Project {
    Payload(Payload),
    Release(Release),
}

/// How a RAM payload is built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    /// The USB session helper (network, SSH) is part of the payload.
    pub transport: bool,
    /// The kernel's modules are staged, without loading them.
    pub modules: bool,
    /// `run` adds the booted board's firmware.
    pub firmware: bool,
    /// The static tools it carries (`tools`), by their names in orchard's
    /// RAM tools list; `None`: every tool that list names.
    pub tools: Option<Vec<String>>,
}

impl Default for Payload {
    fn default() -> Payload {
        Payload {
            transport: true,
            modules: false,
            firmware: false,
            tools: None,
        }
    }
}

/// A distribution: its own script builds the release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The distro name of its index.
    pub name: String,
    /// The build entry.
    pub build: PathBuf,
    /// Whether the entry takes `--platform`.
    pub selects_platform: bool,
    /// The orchard parts the release takes (`inputs`), which the entry is
    /// handed as `--inputs FILE`: names from [`PARTS`].
    pub inputs: Vec<String>,
}

/// The orchard parts a release may declare, as orchard's distribution
/// contract names them.
pub const PARTS: [&str; 5] = ["kernel", "m1n1", "m1n1-armv7", "pongo", "tools"];

/// Parts the contract named once that no build has any more: a release that
/// still lists one reads, without it. `cascadia` was Project Cascadia's
/// loader of the 32-bit boards, which start through m1n1 now.
const GONE_PARTS: [&str; 1] = ["cascadia"];

fn load(path: &Path) -> Result<toml::Table> {
    toml::from_str(&read_text(path)?)
        .map_err(|e| Error::new(Code::Format, e.message().to_owned()).context(path.display()))
}

fn unknown(path: &Path, table: &toml::Table, allowed: &[&str]) -> Result<()> {
    let mut extra: Vec<&str> = table
        .keys()
        .map(String::as_str)
        .filter(|k| !allowed.contains(k))
        .collect();
    extra.sort_unstable();
    if extra.is_empty() {
        return Ok(());
    }
    Err(invalid(format!(
        "{}: unknown settings {}; expected {}",
        path.display(),
        extra.join(", "),
        allowed.join(", ")
    )))
}

/// The project file of `directory`: a directory without one is a payload
/// with every setting at its default.
pub fn read(directory: &Path) -> Result<Project> {
    let path = directory.join(NAME);
    if !path.is_file() {
        // Settings in a file nothing reads would be lost without a word.
        if let Some(old) = ["payload.toml", "distro.toml"]
            .iter()
            .find(|old| directory.join(old).is_file())
        {
            return Err(invalid(format!(
                "{} is a project file from before {NAME}, which orchard reads instead",
                directory.join(old).display()
            ))
            .hint(format!(
                "write its settings as {NAME} (name = \"...\", then [payload] or [release]) and remove {old}"
            )));
        }
        return Ok(Project::Payload(Payload::default()));
    }
    let file = load(&path)?;
    unknown(&path, &file, &["name", "payload", "release"])?;
    if file.contains_key("payload") && file.contains_key("release") {
        return Err(invalid(format!(
            "{}: a project is a payload or a release, not both",
            path.display()
        )));
    }
    let name = file.get("name").and_then(toml::Value::as_str).unwrap_or("");
    if name.is_empty() {
        return Err(invalid(format!(
            "{}: name = \"...\" names the project",
            path.display()
        )));
    }
    let kind = if file.contains_key("release") {
        "release"
    } else {
        "payload"
    };
    let empty = toml::Value::Table(toml::Table::new());
    let table = file
        .get(kind)
        .unwrap_or(&empty)
        .as_table()
        .ok_or_else(|| invalid(format!("{}: [{kind}] must be a table", path.display())))?;
    if kind == "payload" {
        unknown(&path, table, &["transport", "modules", "firmware", "tools"])?;
        let flag = |key: &str, default: bool| match table.get(key) {
            None => Ok(default),
            Some(value) => value
                .as_bool()
                .ok_or_else(|| invalid(format!("{}: {key} must be true or false", path.display()))),
        };
        let named = || {
            invalid(format!(
                "{}: tools lists the static tools the payload carries, each once",
                path.display()
            ))
            .hint(
                "e.g. tools = [\"dropbear\", \"dropbearkey\"]: names from orchard's RAM tools \
                 list (boot/initramfs/recovery/ram-tools.toml)",
            )
        };
        let tools = match table.get("tools") {
            None => None,
            Some(value) => {
                let mut names: Vec<String> = Vec::new();
                for name in value.as_array().ok_or_else(named)? {
                    match name.as_str().filter(|n| plain_name(n)) {
                        Some(name) if !names.iter().any(|n| n == name) => {
                            names.push(name.to_owned())
                        }
                        _ => return Err(named()),
                    }
                }
                Some(names)
            }
        };
        let defaults = Payload::default();
        return Ok(Project::Payload(Payload {
            transport: flag("transport", defaults.transport)?,
            modules: flag("modules", defaults.modules)?,
            firmware: flag("firmware", defaults.firmware)?,
            tools,
        }));
    }
    unknown(&path, table, &["build", "selects-platform", "inputs"])?;
    let selects_platform = match table.get("selects-platform") {
        None => false,
        Some(value) => value.as_bool().ok_or_else(|| {
            invalid(format!(
                "{}: selects-platform must be true or false",
                path.display()
            ))
        })?,
    };
    let distro = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c);
    if !name.chars().all(distro) || name.starts_with(['.', '_', '-']) {
        return Err(invalid(format!(
            "{}: name must be the distro name of its index, e.g. \"omarchy-a\"",
            path.display()
        )));
    }
    let build = table
        .get("build")
        .and_then(toml::Value::as_str)
        .unwrap_or("");
    let inside = !build.is_empty()
        && !build.contains('\\')
        && build
            .split('/')
            .all(|part| !["", ".", ".."].contains(&part));
    if !inside {
        return Err(invalid(format!(
            "{}: build must be a path inside the checkout, e.g. \"tools/build\"",
            path.display()
        )));
    }
    let entry = directory.join(build);
    let meta = std::fs::symlink_metadata(&entry)
        .ok()
        .filter(|m| m.is_file());
    let Some(meta) = meta else {
        return Err(invalid(format!(
            "{}: the build entry {build} is not a file",
            path.display()
        )));
    };
    use std::os::unix::fs::PermissionsExt;
    if entry.extension().is_none_or(|e| e != "py") && meta.permissions().mode() & 0o111 == 0 {
        return Err(invalid(format!(
            "{}: the build entry {build} is not executable",
            path.display()
        )));
    }
    let declared = || {
        invalid(format!("{}: inputs lists the orchard parts the release takes", path.display())).hint(format!(
            "e.g. inputs = [\"kernel\", \"m1n1\", \"pongo\", \"tools\"]; the parts are {}",
            PARTS.join(", ")
        ))
    };
    let inputs: Vec<String> = match table.get("inputs") {
        None => return Err(declared()),
        Some(value) => value
            .as_array()
            .ok_or_else(declared)?
            .iter()
            .filter(|v| !v.as_str().is_some_and(|s| GONE_PARTS.contains(&s)))
            .map(|v| v.as_str().filter(|s| PARTS.contains(s)).map(str::to_owned).ok_or_else(declared))
            .collect::<Result<_>>()?,
    };
    Ok(Project::Release(Release {
        name: name.to_owned(),
        build: entry,
        selects_platform,
        inputs,
    }))
}

/// The distribution checkout `directory` is in: the nearest project file up
/// to its repository's root, when that is a release.
pub fn find_release(directory: &Path) -> Result<Option<(PathBuf, Release)>> {
    let mut at = Some(directory);
    while let Some(parent) = at {
        if parent.join(NAME).is_file() {
            return Ok(match read(parent)? {
                Project::Release(release) => Some((parent.to_owned(), release)),
                // The nearest project is a payload.
                Project::Payload(_) => None,
            });
        }
        if parent.join(".git").exists() {
            break;
        }
        at = parent.parent();
    }
    Ok(None)
}

/// A checkout's own choices: sticky defaults for `--device`, `--platform`,
/// `--kernel`, `--mesa`, `--packages` and, from a source tree, the
/// distribution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Local {
    /// The file they come from.
    pub path: Option<PathBuf>,
    pub device: Option<String>,
    /// A platform name, or `all`.
    pub platform: Option<String>,
    pub kernel_tree: Option<PathBuf>,
    /// A checkout of the package repository; `Some(None)` is `false`:
    /// published packages only.
    pub packages: Option<Option<PathBuf>>,
    /// A Mesa tree to build the distribution's Mesa from.
    pub mesa_tree: Option<PathBuf>,
    /// The distribution checkout a build started in a source tree builds.
    pub distribution: Option<PathBuf>,
}

/// The nearest `orchard.local.toml` from `directory` up to its repository's
/// root.
pub fn local(directory: &Path) -> Result<Local> {
    let mut at = Some(directory);
    while let Some(parent) = at {
        let path = parent.join(LOCAL);
        if path.exists() {
            return read_local(&path);
        }
        if parent.join(".git").exists() {
            break;
        }
        at = parent.parent();
    }
    Ok(Local::default())
}

fn read_local(path: &Path) -> Result<Local> {
    let file = load(path)?;
    unknown(
        path,
        &file,
        &["device", "platform", "kernel", "kernel-tree", "mesa", "packages", "distribution"],
    )?;
    let base = path.parent().unwrap_or(Path::new("."));
    let name = |key: &str| match file.get(key) {
        None => Ok(None),
        Some(value) => match value.as_str().filter(|v| plain_name(v)) {
            Some(value) => Ok(Some(value.to_owned())),
            None => Err(invalid(format!("{}: invalid {key} name", path.display()))),
        },
    };
    // `kernel-tree` is the key's older name.
    let kernel_tree = match (file.get("kernel"), file.get("kernel-tree")) {
        (Some(_), Some(_)) => {
            return Err(invalid(format!(
                "{}: kernel and kernel-tree both name the kernel tree; keep kernel",
                path.display()
            )))
        }
        (None, None) => None,
        (Some(value), None) | (None, Some(value)) => {
            match value.as_str().filter(|v| !v.is_empty()) {
                Some(value) => Some(absolute(base, value)),
                None => {
                    return Err(invalid(format!(
                        "{}: kernel must be a path",
                        path.display()
                    )))
                }
            }
        }
    };
    let path_of = |key: &str| match file.get(key) {
        None => Ok(None),
        Some(value) => match value.as_str().filter(|v| !v.is_empty()) {
            Some(value) => Ok(Some(absolute(base, value))),
            None => Err(invalid(format!("{}: {key} must be a path", path.display()))),
        },
    };
    let packages = match file.get("packages") {
        None => None,
        Some(toml::Value::Boolean(false)) => Some(None),
        Some(value) => match value.as_str().filter(|v| !v.is_empty()) {
            Some(value) => Some(Some(absolute(base, value))),
            None => {
                return Err(invalid(format!(
                    "{}: packages must be a path, or false",
                    path.display()
                )))
            }
        },
    };
    Ok(Local {
        path: Some(path.to_owned()),
        device: name("device")?,
        platform: name("platform")?,
        kernel_tree,
        packages,
        mesa_tree: path_of("mesa")?,
        distribution: path_of("distribution")?,
    })
}

/// A path as written in a settings file, with `~` for the home directory,
/// relative to the file.
fn absolute(base: &Path, value: &str) -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match (value.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => base.join(value),
    }
}

/// `--kernel`, else the checkout's own setting.
pub fn kernel_tree(directory: &Path, given: Option<&Path>) -> Result<Option<PathBuf>> {
    match given {
        Some(tree) => Ok(Some(tree.canonicalize().context(tree.display())?)),
        None => Ok(local(directory)?.kernel_tree),
    }
}

/// Whether `path` is a Mesa source tree: its top `meson.build` is the
/// project `mesa`.
pub fn is_mesa_tree(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path.join("meson.build")) else {
        return false;
    };
    text.lines()
        .map(|line| line.split('#').next().unwrap_or("").trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .split_once("project(")
        .is_some_and(|(_, rest)| {
            let rest = rest.trim_start();
            rest.starts_with("'mesa'") || rest.starts_with("\"mesa\"")
        })
}

/// Whether `path` is a Linux kernel tree for the ARM platforms: `Kconfig`,
/// `Makefile` and `arch/arm64` or `arch/arm`.
pub fn is_kernel_tree(path: &Path) -> bool {
    path.join("Kconfig").is_file()
        && path.join("Makefile").is_file()
        && (path.join("arch/arm64").is_dir() || path.join("arch/arm").is_dir())
}

/// A source tree a build was started in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tree {
    Mesa(PathBuf),
    Kernel(PathBuf),
}

/// The Mesa or kernel tree `directory` is in, up to its repository's root,
/// when no project file comes first: `build` there builds with that tree.
pub fn detect_tree(directory: &Path) -> Option<Tree> {
    let mut at = Some(directory);
    while let Some(parent) = at {
        if parent.join(NAME).is_file() {
            return None;
        }
        if is_mesa_tree(parent) {
            return Some(Tree::Mesa(parent.to_owned()));
        }
        if is_kernel_tree(parent) {
            return Some(Tree::Kernel(parent.to_owned()));
        }
        if parent.join(".git").exists() {
            return None;
        }
        at = parent.parent();
    }
    None
}

/// `--mesa`, else the checkout's own setting; either has to be a Mesa tree.
pub fn mesa_tree(directory: &Path, given: Option<&Path>) -> Result<Option<PathBuf>> {
    let settings = local(directory)?;
    let (tree, origin) = match (given, settings.mesa_tree) {
        (Some(tree), _) => (tree.to_owned(), "--mesa".to_owned()),
        (None, Some(tree)) => (tree, format!("{}: mesa", settings.path.unwrap_or_default().display())),
        (None, None) => return Ok(None),
    };
    let tree = tree.canonicalize().context(format!("{origin}: {}", tree.display()))?;
    if !is_mesa_tree(&tree) {
        return Err(invalid(format!(
            "{origin}: {} is not a Mesa tree (its meson.build is not project('mesa', ...))",
            tree.display()
        )));
    }
    Ok(Some(tree))
}

/// `--packages`, else the checkout's setting, else a `packages` checkout
/// beside the distribution's. A checkout of the Orchard package repository
/// has `tools/pkgrepo` and `packages/`.
pub fn packages(directory: &Path, given: Option<&Path>) -> Result<Option<PathBuf>> {
    let is_checkout =
        |path: &Path| path.join("tools/pkgrepo").is_file() && path.join("packages").is_dir();
    let (found, origin) = match given {
        Some(path) => (path.to_owned(), "--packages".to_owned()),
        None => {
            let settings = local(directory)?;
            match settings.packages {
                Some(None) => return Ok(None),
                Some(Some(path)) => (
                    path,
                    format!("{}: packages", settings.path.unwrap_or_default().display()),
                ),
                None => {
                    let sibling = directory.parent().map(|p| p.join("packages"));
                    return Ok(sibling.filter(|path| is_checkout(path)));
                }
            }
        }
    };
    if !is_checkout(&found) {
        return Err(invalid(format!(
            "{origin}: {} is not a checkout of the Orchard package repository \
             (OrchardLinux/packages: tools/pkgrepo, packages/)",
            found.display()
        )));
    }
    // The build entry runs in the distribution's directory.
    Ok(Some(found.canonicalize().context(found.display())?))
}

/// What a build is asked to cover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Platforms {
    All,
    Named(Vec<String>),
}

/// What the command line and the attached device say about the target.
#[derive(Debug, Clone, Default)]
pub struct Choice<'a> {
    pub platforms: &'a [String],
    pub device: Option<&'a str>,
    /// The board of the one device attached in DFU or Pongo, if any.
    pub attached: Option<&'a str>,
    /// Why this computer cannot see USB devices at all, if it can't.
    pub usb: Option<&'a str>,
}

fn listing(root: &Path) -> Result<String> {
    Ok(boards_by_platform(root)?
        .iter()
        .map(|(name, boards)| {
            format!(
                "{name}: {}",
                boards.keys().cloned().collect::<Vec<_>>().join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join("; "))
}

/// The platforms to build: `--platform` (repeatable, or `all`), else the
/// platform of `--device`, else the checkout's settings, else the attached
/// board's. A build never means every platform unless `all` is asked for.
pub fn platforms(directory: &Path, root: &Path, choice: &Choice) -> Result<Platforms> {
    let known = boards_by_platform(root)?;
    let mut chosen: Vec<String> = choice.platforms.to_vec();
    let mut origin = "--platform".to_owned();
    if chosen.is_empty() && choice.device.is_none() {
        let settings = local(directory)?;
        if let Some(platform) = settings.platform {
            origin = settings.path.unwrap_or_default().display().to_string();
            if let (Some(board), Some(boards)) = (&settings.device, known.get(&platform)) {
                if !boards.contains_key(board) {
                    return Err(invalid(format!(
                        "{origin}: device {board} is not a board of platform {platform}"
                    )));
                }
            }
            chosen = vec![platform];
        }
    }
    if chosen.is_empty() {
        return Ok(Platforms::Named(vec![platform(directory, root, choice)?]));
    }
    if chosen.iter().any(|name| name == "all") {
        if chosen.len() > 1 {
            return Err(invalid(format!(
                "{origin}: all builds every platform; it combines with no other"
            )));
        }
        return Ok(Platforms::All);
    }
    chosen.sort();
    chosen.dedup();
    let missing: Vec<&str> = chosen
        .iter()
        .filter(|n| !known.contains_key(*n))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        let names: Vec<&str> = known.keys().map(String::as_str).collect();
        return Err(invalid(format!(
            "unknown platform {} ({origin}); known: {}",
            missing.join(", "),
            names.join(", ")
        )));
    }
    Ok(Platforms::Named(chosen))
}

/// One platform, for a RAM payload.
pub fn platform(directory: &Path, root: &Path, choice: &Choice) -> Result<String> {
    let known = boards_by_platform(root)?;
    if let Some(name) = choice.platforms.first() {
        if choice.platforms.len() > 1 || name == "all" {
            return Err(invalid(
                "a RAM payload is built for one platform: give --platform once",
            ));
        }
        if !known.contains_key(name) {
            let names: Vec<&str> = known.keys().map(String::as_str).collect();
            return Err(invalid(format!(
                "unknown platform {name}; known: {}",
                names.join(", ")
            )));
        }
        return Ok(name.clone());
    }
    let settings = local(directory)?;
    if choice.device.is_none() {
        if let Some(name) = &settings.platform {
            return match platforms(directory, root, &Choice::default())? {
                Platforms::Named(names) => Ok(names[0].clone()),
                Platforms::All => Err(invalid(format!(
                    "{}: a payload is built for one platform; name it instead of {name}",
                    settings.path.unwrap_or_default().display()
                ))),
            };
        }
    }
    let board = choice
        .device
        .map(str::to_owned)
        .or(settings.device)
        .or(choice.attached.map(str::to_owned));
    let Some(board) = board else {
        if let Some(why) = choice.usb {
            return Err(invalid(format!(
                "{why}\nTo build without a device, pass --device BOARD or --platform PLATFORM, or set \
                 device in {LOCAL}."
            )));
        }
        return Err(invalid(format!(
            "which platform? Pass --device BOARD or --platform PLATFORM, set device in {LOCAL}, \
             or connect the device. Platforms and their boards: {}",
            listing(root)?
        )));
    };
    match known.iter().find(|(_, boards)| boards.contains_key(&board)) {
        Some((name, _)) => Ok(name.clone()),
        None => Err(invalid(format!(
            "no hardware support describes {board}. Platforms and their boards: {}",
            listing(root)?
        ))),
    }
}

/// The board a build is for, when one is chosen: `--device`, else the
/// checkout's setting, else the attached board, each only if it is a board
/// of `platform`.
pub fn board(
    directory: &Path,
    root: &Path,
    platform: &str,
    choice: &Choice,
) -> Result<Option<String>> {
    let boards = crate::platform::boards(root, platform)?;
    let settings = local(directory)?;
    let chosen = choice
        .device
        .map(str::to_owned)
        .or(settings.device)
        .or(choice.attached.map(str::to_owned));
    let arm = descriptor(root, platform)?.arch == "arm";
    match chosen {
        Some(board) if boards.contains_key(&board) => Ok(Some(board)),
        Some(board) if choice.device.is_some() => Err(invalid(format!(
            "{board} is not a board of platform {platform}"
        ))),
        _ if arm => Err(invalid("select the 32-bit board with --device BOARD")),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::tests::data;

    fn project(text: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(NAME), text).unwrap();
        dir
    }

    #[test]
    fn a_project_file_from_before_is_refused_not_ignored() {
        for old in ["payload.toml", "distro.toml"] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join(old), "modules = true\n").unwrap();
            let error = read(dir.path()).unwrap_err();
            assert_eq!(error.code, Code::InvalidInput);
            assert!(error.message.contains(old), "{}", error.message);
            // With the project file there, the old one is only a leftover.
            std::fs::write(dir.path().join(NAME), "name = \"x\"\n").unwrap();
            read(dir.path()).unwrap();
        }
    }

    #[test]
    fn a_directory_without_a_project_file_is_a_default_payload() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read(dir.path()).unwrap(),
            Project::Payload(Payload::default())
        );
        let dir = project("name = \"x\"\n[payload]\ntransport = false\nmodules = true\n");
        let expected = Payload {
            transport: false,
            modules: true,
            firmware: false,
            tools: None,
        };
        assert_eq!(read(dir.path()).unwrap(), Project::Payload(expected));
    }

    #[test]
    fn a_payload_names_the_static_tools_it_carries() {
        let tools = |text: &str| match read(project(text).path()) {
            Ok(Project::Payload(payload)) => Ok(payload.tools),
            Ok(other) => panic!("{other:?}"),
            Err(error) => Err(error.message),
        };
        // Without the setting, every tool of orchard's list; empty, none.
        assert_eq!(tools("name = \"x\"\n[payload]\n"), Ok(None));
        assert_eq!(
            tools("name = \"x\"\n[payload]\ntools = []\n"),
            Ok(Some(vec![]))
        );
        assert_eq!(
            tools("name = \"x\"\n[payload]\ntools = [\"dropbear\", \"iw\"]\n"),
            Ok(Some(vec!["dropbear".to_owned(), "iw".to_owned()]))
        );
        for bad in [
            "tools = \"iw\"",
            "tools = [1]",
            "tools = [\"../iw\"]",
            "tools = [\"iw\", \"iw\"]",
        ] {
            let error = tools(&format!("name = \"x\"\n[payload]\n{bad}\n")).unwrap_err();
            assert!(
                error.contains("tools lists the static tools"),
                "{bad}: {error}"
            );
        }
    }

    #[test]
    fn a_project_file_is_checked() {
        for (text, problem) in [
            ("[payload]\n", "names the project"),
            ("name = \"x\"\n[payload]\n[release]\n", "not both"),
            ("name = \"x\"\nother = 1\n", "unknown settings other"),
            (
                "name = \"x\"\n[payload]\ntransport = \"no\"\n",
                "must be true or false",
            ),
            (
                "name = \"x\"\n[payload]\nboard = \"j71b\"\n",
                "unknown settings board",
            ),
            (
                "name = \"x\"\n[release]\nbuild = \"../build\"\n",
                "inside the checkout",
            ),
            (
                "name = \"x\"\n[release]\nbuild = \"missing\"\n",
                "is not a file",
            ),
            ("name = \"X\"\n[release]\nbuild = \"b\"\n", "distro name"),
        ] {
            let dir = project(text);
            let error = read(dir.path()).unwrap_err();
            assert!(error.message.contains(problem), "{text}: {error}");
        }
        // The parts it takes are declared, from orchard's names.
        for (text, problem) in [
            ("name = \"x\"\n[release]\nbuild = \"build.py\"\n", "inputs lists the orchard parts"),
            ("name = \"x\"\n[release]\nbuild = \"build.py\"\ninputs = [\"kernel\", \"grub\"]\n", "inputs lists"),
            ("name = \"x\"\n[release]\nbuild = \"build.py\"\ninputs = \"kernel\"\n", "inputs lists"),
        ] {
            let dir = project(text);
            std::fs::write(dir.path().join("build.py"), "").unwrap();
            let error = read(dir.path()).unwrap_err();
            assert!(error.message.contains(problem), "{text}: {error}");
        }
    }

    #[test]
    fn a_release_is_found_from_inside_its_checkout() {
        let dir = project(
            "name = \"distro\"\n[release]\nbuild = \"build.py\"\nselects-platform = true\ninputs = [\"kernel\", \"m1n1-armv7\"]\n",
        );
        std::fs::write(dir.path().join("build.py"), "").unwrap();
        std::fs::create_dir_all(dir.path().join("a/b")).unwrap();
        let (root, release) = find_release(&dir.path().join("a/b")).unwrap().unwrap();
        assert_eq!(root, dir.path());
        assert!(release.selects_platform && release.name == "distro");
        assert_eq!(release.inputs, ["kernel", "m1n1-armv7"]);
        // A release that still lists Project Cascadia's loader reads without it.
        let old = project("name = \"distro\"\n[release]\nbuild = \"build.py\"\ninputs = [\"cascadia\", \"tools\"]\n");
        std::fs::write(old.path().join("build.py"), "").unwrap();
        assert_eq!(find_release(old.path()).unwrap().unwrap().1.inputs, ["tools"]);
        // A payload nearer than the release is the project.
        std::fs::write(dir.path().join("a").join(NAME), "name = \"p\"\n").unwrap();
        assert_eq!(find_release(&dir.path().join("a/b")).unwrap(), None);
        // The search stops at the repository's root.
        std::fs::remove_file(dir.path().join("a").join(NAME)).unwrap();
        std::fs::create_dir(dir.path().join("a/.git")).unwrap();
        assert_eq!(find_release(&dir.path().join("a/b")).unwrap(), None);
    }

    #[test]
    fn local_settings_are_sticky_defaults() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(
            dir.path().join(LOCAL),
            "device = \"aa1\"\nkernel = \"../linux\"\npackages = false\n",
        )
        .unwrap();
        let settings = local(&dir.path().join("sub")).unwrap();
        assert_eq!(settings.device.as_deref(), Some("aa1"));
        assert_eq!(settings.kernel_tree, Some(dir.path().join("../linux")));
        assert_eq!(settings.packages, Some(None));
        assert_eq!(packages(dir.path(), None).unwrap(), None);
        // The key's older name is still read, but not beside the new one.
        std::fs::write(dir.path().join(LOCAL), "kernel-tree = \"../old\"\n").unwrap();
        let settings = local(dir.path()).unwrap();
        assert_eq!(settings.kernel_tree, Some(dir.path().join("../old")));
        std::fs::write(
            dir.path().join(LOCAL),
            "kernel = \"../linux\"\nkernel-tree = \"../old\"\n",
        )
        .unwrap();
        assert!(local(dir.path())
            .unwrap_err()
            .message
            .contains("kernel and kernel-tree both"));
        std::fs::write(dir.path().join(LOCAL), "orchard = \"x\"\n").unwrap();
        assert!(local(dir.path())
            .unwrap_err()
            .message
            .contains("unknown settings orchard"));
    }

    fn mesa(dir: &Path) {
        std::fs::write(
            dir.join("meson.build"),
            "# Copyright\n# SPDX-License-Identifier: MIT\n\nproject(\n  'mesa',\n  ['c', 'cpp'],\n)\n",
        )
        .unwrap();
    }

    fn linux(dir: &Path) {
        std::fs::create_dir_all(dir.join("arch/arm64")).unwrap();
        std::fs::write(dir.join("Kconfig"), "mainmenu \"Linux\"\n").unwrap();
        std::fs::write(dir.join("Makefile"), "VERSION = 6\n").unwrap();
    }

    #[test]
    fn a_mesa_or_kernel_tree_is_found_from_inside_it() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("mesa");
        std::fs::create_dir_all(tree.join("src/gallium")).unwrap();
        mesa(&tree);
        std::fs::create_dir(tree.join(".git")).unwrap();
        assert!(is_mesa_tree(&tree) && !is_kernel_tree(&tree));
        assert_eq!(detect_tree(&tree.join("src/gallium")), Some(Tree::Mesa(tree.clone())));
        assert_eq!(detect_tree(&tree), Some(Tree::Mesa(tree.clone())));
        // Another meson project is no Mesa tree.
        std::fs::write(tree.join("meson.build"), "project('wlroots', 'c')\n").unwrap();
        assert_eq!(detect_tree(&tree), None);
        let kernel = dir.path().join("linux");
        linux(&kernel);
        std::fs::create_dir_all(kernel.join("drivers/gpu")).unwrap();
        assert_eq!(detect_tree(&kernel.join("drivers/gpu")), Some(Tree::Kernel(kernel.clone())));
        // A kernel tree for other architectures only is not one of orchard's.
        std::fs::remove_dir_all(kernel.join("arch/arm64")).unwrap();
        std::fs::create_dir_all(kernel.join("arch/x86")).unwrap();
        assert!(!is_kernel_tree(&kernel));
        std::fs::create_dir_all(kernel.join("arch/arm")).unwrap();
        assert!(is_kernel_tree(&kernel));
        // A project file nearer than the tree is the project.
        std::fs::write(kernel.join("drivers").join(NAME), "name = \"p\"\n").unwrap();
        assert_eq!(detect_tree(&kernel.join("drivers/gpu")), None);
        // The search stops at the repository's root.
        let nested = dir.path().join("outer");
        mesa(dir.path());
        std::fs::create_dir_all(nested.join(".git")).unwrap();
        assert_eq!(detect_tree(&nested), None);
    }

    #[test]
    fn the_mesa_tree_is_given_or_the_checkouts_own() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("mesa");
        std::fs::create_dir_all(&tree).unwrap();
        mesa(&tree);
        let tree = tree.canonicalize().unwrap();
        let checkout = dir.path().join("omarchy-a");
        std::fs::create_dir_all(&checkout).unwrap();
        assert_eq!(mesa_tree(&checkout, None).unwrap(), None);
        assert_eq!(mesa_tree(&checkout, Some(&tree)).unwrap(), Some(tree.clone()));
        std::fs::write(checkout.join(LOCAL), "mesa = \"../mesa\"\ndistribution = \"../omarchy-a\"\n").unwrap();
        assert_eq!(mesa_tree(&checkout, None).unwrap(), Some(tree.clone()));
        assert_eq!(local(&checkout).unwrap().distribution, Some(checkout.join("../omarchy-a")));
        // Only a Mesa tree is one.
        let error = mesa_tree(&checkout, Some(&checkout)).unwrap_err();
        assert!(error.message.contains("--mesa") && error.message.contains("not a Mesa tree"), "{error}");
        std::fs::write(checkout.join(LOCAL), "mesa = \"..\"\n").unwrap();
        assert!(mesa_tree(&checkout, None).unwrap_err().message.contains(": mesa"));
        std::fs::write(checkout.join(LOCAL), "mesa = 1\n").unwrap();
        assert!(local(&checkout).unwrap_err().message.contains("mesa must be a path"));
    }

    #[test]
    fn the_platform_comes_from_the_most_specific_choice() {
        let data = data();
        let dir = tempfile::tempdir().unwrap();
        let (here, root) = (dir.path(), data.path());
        let choose =
            |platforms: &[&str], device: Option<&'static str>, attached: Option<&'static str>| {
                let platforms: Vec<String> = platforms.iter().map(|p| (*p).to_owned()).collect();
                let choice = Choice {
                    platforms: &platforms,
                    device,
                    attached,
                    usb: None,
                };
                (
                    platform(here, root, &choice),
                    self::platforms(here, root, &choice),
                )
            };
        assert!(choose(&[], None, None)
            .0
            .unwrap_err()
            .message
            .contains("which platform?"));
        assert_eq!(choose(&[], None, Some("cc3")).0.unwrap(), "small");
        assert_eq!(choose(&[], Some("aa1"), Some("cc3")).0.unwrap(), "wide");
        assert_eq!(choose(&["small"], Some("aa1"), None).0.unwrap(), "small");
        assert!(choose(&["all"], None, None).0.is_err());
        assert_eq!(choose(&["all"], None, None).1.unwrap(), Platforms::All);
        assert_eq!(
            choose(&["wide", "small", "wide"], None, None).1.unwrap(),
            Platforms::Named(vec!["small".into(), "wide".into()])
        );
        assert!(choose(&["nope"], None, None)
            .1
            .unwrap_err()
            .message
            .contains("known: small, wide"));
        assert!(choose(&[], Some("zz9"), None)
            .0
            .unwrap_err()
            .message
            .contains("no hardware support describes zz9"));

        // The checkout's settings come before the attached board.
        std::fs::write(here.join(LOCAL), "platform = \"small\"\n").unwrap();
        assert_eq!(choose(&[], None, Some("aa1")).0.unwrap(), "small");
        assert_eq!(choose(&[], Some("aa1"), None).0.unwrap(), "wide");
        std::fs::write(here.join(LOCAL), "platform = \"wide\"\ndevice = \"cc3\"\n").unwrap();
        assert!(choose(&[], None, None)
            .1
            .unwrap_err()
            .message
            .contains("not a board of platform wide"));
    }

    #[test]
    fn the_board_is_the_chosen_one_of_the_platform() {
        let data = data();
        let dir = tempfile::tempdir().unwrap();
        let pick =
            |platform: &str, device: Option<&'static str>, attached: Option<&'static str>| {
                let choice = Choice {
                    platforms: &[],
                    device,
                    attached,
                    usb: None,
                };
                board(dir.path(), data.path(), platform, &choice)
            };
        assert_eq!(
            pick("wide", Some("bb2"), None).unwrap().as_deref(),
            Some("bb2")
        );
        assert_eq!(
            pick("wide", None, Some("bb2")).unwrap().as_deref(),
            Some("bb2")
        );
        assert_eq!(pick("wide", None, None).unwrap(), None);
        // An attached board of another platform does not choose.
        assert_eq!(pick("wide", None, Some("cc3")).unwrap(), None);
        assert!(pick("wide", Some("cc3"), None).is_err());
        assert!(pick("small", None, None)
            .unwrap_err()
            .message
            .contains("32-bit board"));
    }
}
