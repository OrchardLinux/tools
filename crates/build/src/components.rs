//! The components a payload is made of besides the kernel: orchard's m1n1,
//! Pongo, the static recovery tools and a 32-bit board's Cascadia loader.
//! Each is taken finished where orchard publishes it for this state, and
//! otherwise built by its recipe and kept in the cache.
use crate::platform::descriptor;
use crate::{invalid, json, kernel, published, recipes, Build, RELEASES};
use orchard_boards::catalog::Catalog;
use orchard_boards::routes::{self, Kind};
use orchard_cache::component::Key;
use orchard_cache::{Code, Context, Error, Result};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The static tools a tools directory holds.
pub const TOOLS: [&str; 10] = [
    "busybox",
    "dropbear",
    "dropbearkey",
    "wpa_supplicant",
    "wpa_cli",
    "iw",
    "orchard-write",
    "orchard-install-usb",
    "resize2fs",
    "tune2fs",
];

/// Static tools a tools directory may hold besides: payloads take them
/// where they are there. Tools with a RAM tools list also bring every tool
/// it names; this list is for published tools from before it.
/// `orchard-emmc` and the Fire TV Stick's LK payload and fake boot header
/// (orchard's boot/mediatek/tank) are in the armv7 tools only.
pub const OPTIONAL_TOOLS: [&str; 6] = ["sfdisk", "orchard-disk-usb", "orchard-warm-restart", "orchard-emmc", "tank-lk-payload.bin", "tank-microloader.bin"];

/// orchard's list of the static tools a RAM payload carries, where each
/// goes in its root and with which mode, published beside the tools
/// (`boot/initramfs/recovery/ram-tools.toml` in orchard).
pub const RAM_TOOLS: &str = "ram-tools.toml";

/// The RAM tools of orchard releases that publish no RAM tools list, and
/// where they go. Kept only as the fallback for those: the list decides
/// for every newer one, so a new RAM tool needs no change here. `sfdisk`
/// and `orchard-warm-restart` where the tools have them.
const FALLBACK_RAM_TOOLS: [(&str, &str); 7] = [
    ("dropbear", "usr/sbin/dropbear"),
    ("dropbearkey", "usr/bin/dropbearkey"),
    ("wpa_supplicant", "usr/sbin/wpa_supplicant"),
    ("wpa_cli", "usr/bin/wpa_cli"),
    ("iw", "usr/sbin/iw"),
    ("sfdisk", "usr/sbin/sfdisk"),
    ("orchard-warm-restart", "usr/sbin/orchard-warm-restart"),
];

/// A static tool a RAM payload carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RamTool {
    /// Its file in the tools directory.
    pub name: String,
    /// Where it goes in the RAM root.
    pub path: String,
    pub mode: u32,
}

/// The static tools a RAM payload carries from the tools directory
/// `tools`: exactly what its RAM tools list names, each of which has to be
/// there; without a list (older orchard releases), those of the fallback
/// list it holds.
pub fn ram_tools(tools: &Path) -> Result<Vec<RamTool>> {
    let list = tools.join(RAM_TOOLS);
    if !list.is_file() {
        return Ok(FALLBACK_RAM_TOOLS
            .iter()
            .filter(|(name, _)| tools.join(name).is_file())
            .map(|(name, path)| RamTool {
                name: (*name).to_owned(),
                path: (*path).to_owned(),
                mode: 0o755,
            })
            .collect());
    }
    let bad = |what: String| Error::new(Code::Format, what).context(list.display());
    let document: toml::Table = toml::from_str(&crate::read_text(&list)?)
        .map_err(|e| bad(format!("unreadable RAM tools list: {}", e.message())))?;
    if document.get("schema").and_then(toml::Value::as_integer) != Some(1) {
        return Err(bad(
            "unknown RAM tools list schema; a newer orchard command line reads it".to_owned(),
        ));
    }
    let entries = document
        .get("tools")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| bad("the RAM tools list has no [tools.NAME] tables".to_owned()))?;
    let plain = |path: &str| {
        !path.is_empty() && path.split('/').all(|part| !["", ".", ".."].contains(&part))
    };
    let mut listed = Vec::new();
    for (name, entry) in entries {
        let path = entry.get("path").and_then(toml::Value::as_str);
        let mode = entry.get("mode").and_then(toml::Value::as_integer);
        let (Some(path), Some(mode)) = (path, mode) else {
            return Err(bad(format!(
                "{name} in the RAM tools list needs a path and a mode"
            )));
        };
        if !plain(name) || name.contains('/') || !plain(path) {
            return Err(bad(format!(
                "{name} in the RAM tools list: not a plain name and relative path"
            )));
        }
        let Ok(mode @ 0..=0o777) = u32::try_from(mode) else {
            return Err(bad(format!(
                "{name} in the RAM tools list: mode beyond 0o777"
            )));
        };
        if !tools.join(name).is_file() {
            return Err(Error::new(
                Code::NotFound,
                format!("the RAM tools list names {name}, which the tools lack"),
            )
            .context(tools.display()));
        }
        listed.push(RamTool {
            name: name.clone(),
            path: path.to_owned(),
            mode,
        });
    }
    Ok(listed)
}

fn key_of(build: &Build, inputs: &[String]) -> Result<String> {
    let paths: Vec<&str> = inputs.iter().map(String::as_str).collect();
    recipes::key(&build.root, &paths, recipes::IGNORE)
}

/// The static recovery tools for `architecture`, built here.
fn build_tools(build: &Build, architecture: &str) -> Result<PathBuf> {
    let name = match architecture {
        "arm64" => "recovery-tools".to_owned(),
        "arm" => "recovery-tools-arm".to_owned(),
        other => {
            return Err(invalid(format!(
                "unsupported recovery architecture: {other}"
            )))
        }
    };
    let mut key = key_of(build, &build.contract.tools)?;
    if architecture != "arm64" {
        key = json::sha256(format!("{key}:{architecture}").as_bytes());
    }
    let recipe = build.root.join("boot/initramfs/recovery");
    build.component(&name, &mut || Ok(Key::plain(&key)), &mut |stage| {
        let work = build.cache.recipe_work(&name, &key)?;
        if !work.join("bin/busybox").exists() {
            build.command(
                &[
                    recipe.join("build-tools").as_os_str(),
                    "--arch".as_ref(),
                    architecture.as_ref(),
                ],
                &[("OMA_RECOVERY_TOOLS_WORK", work.as_os_str())],
            )?;
        }
        let tools: Vec<PathBuf> = TOOLS
            .iter()
            .map(|tool| work.join("bin").join(tool))
            .collect();
        let mut args: Vec<&OsStr> = vec!["--arch".as_ref(), architecture.as_ref()];
        args.extend(tools.iter().map(|t| t.as_os_str()));
        build.python(&recipe.join("check-tools.py"), &args)?;
        for item in std::fs::read_dir(work.join("bin")).context(work.display())? {
            let tool = item?.path();
            let meta = std::fs::symlink_metadata(&tool).context(tool.display())?;
            if meta.is_file() {
                use std::os::unix::fs::PermissionsExt;
                let target = stage.join(tool.file_name().expect("a directory entry has a name"));
                std::fs::copy(&tool, &target).context(tool.display())?;
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))?;
            }
        }
        Ok(())
    })
}

/// The directory of static recovery tools for the platform of `device`:
/// the dev build's when it is of this state, else built or reused.
pub fn tools(build: &Build, device: &str) -> Result<PathBuf> {
    let architecture = descriptor(&build.root, device)?.arch;
    if architecture == "arm64" {
        if let Some(tools) = published::tools(build)? {
            return Ok(tools);
        }
    }
    build_tools(build, &architecture)
}

/// A released Pongo: where it is, which release that is, and its SHA-256.
struct Released {
    url: String,
    release: String,
    checksum: String,
}

/// The newest release's Pongo, when this data's recipe is that release's.
///
/// Pongo needs macOS with Xcode and the iPhoneOS SDK to build and is the
/// same for every device, so an unchanged recipe uses the released binary.
/// A checkout says whether its recipe changed since its newest release tag;
/// a copy of a dev build uses the Pongo that dev build was published with.
fn released_pongo(build: &Build) -> Option<Released> {
    let root = &build.root;
    let described = root.join(".git").exists().then(|| {
        crate::sources::git(root, &["describe", "--tags", "--abbrev=0", "--match", "v*"], &[]).ok()
    });
    let (base, release) = if let Some(Some(tag)) = described {
        let mut unchanged = vec!["diff", "--quiet", &tag, "--"];
        unchanged.extend(build.contract.pongo.iter().map(String::as_str));
        if !crate::sources::git_ok(root, &unchanged) {
            return None;
        }
        (format!("{RELEASES}/{tag}"), tag)
    } else if let Some(None) = described {
        // A checkout without its tags (a shallow clone): the newest
        // release's own recipe, from its source archive, says.
        return newest_release_pongo(build);
    } else {
        let tag = crate::snapshot::record(root)?["tag"].as_str()?.to_owned();
        (format!("{RELEASES}/{tag}"), tag)
    };
    let text = published::fetch(&format!("{base}/SHA256SUMS"), 1 << 20).ok()?;
    let checksum = published::sums(&String::from_utf8_lossy(&text)).remove("pongo.bin")?;
    Some(Released {
        url: format!("{base}/pongo.bin"),
        release,
        checksum,
    })
}

/// The newest release's Pongo, when that release's recipe is the data's.
fn newest_release_pongo(build: &Build) -> Option<Released> {
    let base = "https://github.com/OrchardLinux/orchard/releases/latest/download";
    let text = published::fetch(&format!("{base}/SHA256SUMS"), 1 << 20).ok()?;
    let sums = published::sums(&String::from_utf8_lossy(&text));
    let source = "orchard-source.tar.gz";
    let archive = build.store.fetch(&format!("{base}/{source}"), sums.get(source)?, 64 << 20).ok()?;
    let unpacked = tempfile::tempdir().ok()?;
    published::extract(&archive, "", unpacked.path()).ok()?;
    let paths: Vec<&str> = build.contract.pongo.iter().map(String::as_str).collect();
    let theirs = crate::recipes::key(unpacked.path(), &paths, crate::recipes::IGNORE).ok()?;
    if theirs != key_of(build, &build.contract.pongo).ok()? {
        return None;
    }
    Some(Released {
        url: format!("{base}/pongo.bin"),
        release: "the newest release".to_owned(),
        checksum: sums.get("pongo.bin")?.clone(),
    })
}

/// Pongo, released or built here: `pongo.bin`.
pub fn pongo(build: &Build) -> Result<PathBuf> {
    if let Some(released) = released_pongo(build) {
        let Released {
            url,
            release,
            checksum,
        } = &released;
        let entry = build.component(
            "pongo",
            &mut || Ok(Key::plain(format!("release-{checksum}"))),
            &mut |stage| {
                build.say(format!(
                    "Using the released Pongo of {release}; its recipe is unchanged"
                ));
                build
                    .explain
                    .note(format!("Pongo: downloaded from {url} (sha256 {checksum})"));
                let file = build.store.fetch(url, checksum, 64 << 20)?;
                crate::link_or_copy(&file, &stage.join("pongo.bin"))
            },
        )?;
        return Ok(entry.join("pongo.bin"));
    }
    let key = key_of(build, &build.contract.pongo)?;
    let entry = build.component(
        "pongo",
        &mut || Ok(Key::plain(&key)),
        &mut |stage| {
            let xcode = std::process::Command::new("xcrun").arg("--version").output().is_ok_and(|o| o.status.success());
            if !cfg!(target_os = "macos") || !xcode {
                return Err(Error::new(
                    Code::Unsupported,
                    "Pongo's recipe (boot/quiet/build-pongo.py, pongo.patch) differs from the latest release, \
                     and building it needs macOS with Xcode and the iPhoneOS SDK",
                )
                .hint("pass --pongo FILE to use another, or build on a Mac"));
            }
            let work = build.cache.recipe_work("pongo", &key)?;
            let output = stage.join("pongo.bin");
            let mut args: Vec<&OsStr> = vec!["--work-dir".as_ref(), work.as_os_str(), "--output".as_ref(), output.as_os_str()];
            if work.join("source").exists() {
                args.push("--resume".as_ref());
            }
            build.python(&build.root.join("boot/quiet/build-pongo.py"), &args)
        },
    )?;
    Ok(entry.join("pongo.bin"))
}

/// orchard's m1n1, built here: `m1n1.bin`. One m1n1 starts every Apple
/// device; the board only picks its device tree. Its source is
/// OrchardLinux/m1n1 at the commit the recipe's `upstream.lock` names.
pub fn build_m1n1(build: &Build) -> Result<PathBuf> {
    let root = &build.root;
    if !root.join("boot/m1n1/upstream.lock").is_file() {
        return Err(Error::new(
            Code::NotFound,
            "the data names no m1n1 commit (boot/m1n1/upstream.lock)",
        )
        .hint("supply --loader FILE"));
    }
    // Older data kept m1n1 as patch layers on another base: built without
    // them it would be an m1n1 that starts no device.
    if root.join("boot/m1n1/series").exists() {
        return Err(Error::new(
            Code::Unsupported,
            "this data keeps m1n1 as patch files (boot/m1n1/series), which this orchard no longer applies",
        )
        .hint("use newer orchard data, or supply --loader FILE"));
    }
    let inputs = build.contract.m1n1.clone();
    let entry = build.component(
        "m1n1",
        &mut || Ok(Key::plain(key_of(build, &inputs)?)),
        &mut |stage| {
            // One tree per m1n1 commit: a moved lock starts a fresh tree
            // instead of resuming one the recipe would refuse. Crates are shared.
            let key = key_of(build, &inputs)?;
            let work = build.cache.recipe_work("m1n1", &key)?;
            let (output, cargo) = (
                stage.join("m1n1.bin"),
                build.cache.work().join(".cargo-m1n1"),
            );
            let builder = root.join("boot/m1n1/build");
            // Quiet, as CI builds it: black, no m1n1 logo, until m1n1 paints the system's splash.
            let mut argv: Vec<&OsStr> = vec![
                builder.as_os_str(),
                "apple".as_ref(),
                "--output".as_ref(),
                output.as_os_str(),
                "--work-dir".as_ref(),
                work.as_os_str(),
                "--cargo-dir".as_ref(),
                cargo.as_os_str(),
                "--extra-cflags".as_ref(),
                "-DQUIET_BOOT".as_ref(),
            ];
            if work.join("applied-patches").is_file() {
                argv.push("--resume".as_ref());
            } else if work.exists() {
                // An earlier attempt stopped before its source was ready.
                std::fs::remove_dir_all(&work).context(work.display())?;
            }
            build.command(&argv, &[])
        },
    )?;
    Ok(entry.join("m1n1.bin"))
}

/// Whether a payload for `board` is Cascadia's: the boot route the board
/// takes by default (orchard's `routes.toml`) ends in Cascadia's loader. On
/// the 32-bit boards that route is the patched iBSS, which ends in m1n1's
/// 32-bit build, as `run` starts them; Cascadia's `autogo` is taken only by
/// name. Board data older than `routes.toml` keeps the older rule: a board
/// with a Cascadia profile.
pub fn takes_cascadia(root: &Path, described: &crate::platform::Descriptor, board: &str) -> Result<bool> {
    if described.arch != "arm" {
        return Ok(false);
    }
    let catalog = Catalog::open(root)?;
    if !routes::present(&catalog) {
        return Ok(cascadia_profile(root, board).is_ok());
    }
    let chip = catalog.board_chip(&catalog.board(board)?)?;
    let routes = routes::read(&catalog)?;
    let route = routes.pick(Kind::Boot, &chip, None, None)?;
    Ok(route.ends.as_deref() == Some("cascadia"))
}

/// A board's profile for Cascadia's loader.
pub fn cascadia_profile(root: &Path, board: &str) -> Result<PathBuf> {
    let path = root.join("devices").join(board).join("cascadia.toml");
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => Ok(path),
        _ => Err(invalid(format!("{board} has no cascadia handoff profile"))),
    }
}

/// A 32-bit board's Cascadia loader, built for its profile: `loader.bin`.
pub fn cascadia_loader(build: &Build, board: &str) -> Result<PathBuf> {
    let root = &build.root;
    let profile = cascadia_profile(root, board)?;
    let inputs = build.contract.cascadia(
        &profile
            .strip_prefix(root)
            .unwrap_or(&profile)
            .to_string_lossy(),
    );
    let entry = build.component(
        &format!("loader-cascadia-{board}"),
        &mut || Ok(Key::plain(key_of(build, &inputs)?)),
        &mut |stage| {
            // Not by its first line: the system's python3 can be too old for it.
            build.python(
                &root.join("boot/cascadia/build"),
                &[
                    OsStr::new("--profile"),
                    profile.as_os_str(),
                    "--output".as_ref(),
                    stage.as_os_str(),
                ],
            )
        },
    )?;
    Ok(entry.join("loader.bin"))
}

/// m1n1's 32-bit build, which the m1n1 producer writes beside `m1n1.bin`.
pub fn m1n1_armv7(m1n1: &Path) -> Result<PathBuf> {
    let path = m1n1.with_file_name("m1n1-armv7.macho");
    if !path.is_file() {
        return Err(Error::new(Code::NotFound, format!("missing component {}", path.display())));
    }
    Ok(path)
}

/// A board-specific ARMv7 loader where the producer writes one beside the
/// generic build. Keep the generic build for every other board: early
/// watchdog and breadcrumb MMIO addresses are not portable between the
/// A5-A6X chips.
pub fn m1n1_armv7_for(m1n1: &Path, board: &str) -> Result<PathBuf> {
    let specific = m1n1.with_file_name(format!("m1n1-armv7-{board}.macho"));
    if specific.is_file() {
        return Ok(specific);
    }
    m1n1_armv7(m1n1)
}

/// Components given on the command line; each bypasses its producer.
#[derive(Debug, Clone, Default)]
pub struct Given {
    /// A staged kernel, device tree and module tree.
    pub kernel: Option<PathBuf>,
    pub busybox: Option<PathBuf>,
    pub loader: Option<PathBuf>,
    pub pongo: Option<PathBuf>,
    /// A developer's kernel tree to build the kernel from.
    pub kernel_tree: Option<PathBuf>,
}

/// What a payload is assembled from.
#[derive(Debug, Clone)]
pub struct Components {
    pub kernel: PathBuf,
    pub busybox: PathBuf,
    pub loader: PathBuf,
    /// None for the 32-bit boards, which Pongo does not start.
    pub pongo: Option<PathBuf>,
}

/// The components of a payload for `device`, built or reused.
pub fn prepare(build: &Build, device: &str, given: &Given) -> Result<Components> {
    let described = descriptor(&build.root, device)?;
    if given.kernel.is_some() && given.kernel_tree.is_some() {
        return Err(invalid(
            "give a staged kernel (--kernel-dir) or a kernel tree (--kernel), not both",
        ));
    }
    let cascadia = takes_cascadia(&build.root, &described, device)?;
    let arm = described.arch == "arm";
    if given.pongo.is_some() && arm {
        return Err(invalid(
            "the 32-bit boards start from Apple's iBoot stages, not through Pongo",
        ));
    }
    let tree = match &given.kernel_tree {
        Some(tree) => Some(kernel::check_tree(build, device, tree)?),
        None => None,
    };
    let absolute = |path: &PathBuf| path.canonicalize().context(path.display());
    let pongo = match (&given.pongo, arm) {
        (Some(pongo), _) => Some(absolute(pongo)?),
        (None, true) => None,
        (None, false) => Some(pongo(build)?),
    };
    let kernel = match &given.kernel {
        Some(kernel) => absolute(kernel)?,
        None if tree.is_some() => kernel::prepare(build, device, tree.as_deref())?,
        // A board with modules of its own gets them built from the data
        // where the published kernel's key does not cover their recipe.
        None if build.contract.board_modules.is_none() && build.root.join("kernel/modules").join(device).is_dir() => {
            kernel::prepare(build, device, None)?
        }
        // The dev build's when it was built from this state of the data.
        None => match published::kernel(build, &described.platform)? {
            Some(kernel) => kernel,
            None => kernel::prepare(build, device, None)?,
        },
    };
    let busybox = match &given.busybox {
        Some(busybox) => absolute(busybox)?,
        None => build_tools(build, &described.arch)?.join("busybox"),
    };
    let loader = match (&given.loader, cascadia) {
        (Some(loader), _) => absolute(loader)?,
        (None, true) => cascadia_loader(build, device)?,
        // The dev build's when it was built from these recipes.
        (None, false) if arm => match published::m1n1_armv7_for(build, device)? {
            Some(loader) => loader,
            None => m1n1_armv7_for(&build_m1n1(build)?, device)?,
        },
        (None, false) => match published::m1n1(build)? {
            Some(loader) => loader,
            None => build_m1n1(build)?,
        },
    };
    Ok(Components {
        kernel,
        busybox,
        loader,
        pongo,
    })
}

/// Pongo, orchard's m1n1 and the static tools, which every arm64 platform
/// shares: `(pongo, m1n1, tools directory)`.
pub fn shared(build: &Build) -> Result<(PathBuf, PathBuf, PathBuf)> {
    // The dev build's m1n1 and tools when built from the same recipes; built here otherwise.
    let loader = match published::m1n1(build)? {
        Some(loader) => loader,
        None => build_m1n1(build)?,
    };
    let tools = match published::tools(build)? {
        Some(tools) => tools,
        None => build_tools(build, "arm64")?,
    };
    Ok((pongo(build)?, loader, tools))
}

#[cfg(test)]
mod ram_tools_tests {
    use super::*;

    #[test]
    fn an_armv7_board_gets_its_specific_loader_without_changing_the_generic_one() {
        let dir = tempfile::tempdir().unwrap();
        let m1n1 = dir.path().join("m1n1.bin");
        let generic = dir.path().join("m1n1-armv7.macho");
        let n42 = dir.path().join("m1n1-armv7-n42.macho");
        for path in [&m1n1, &generic, &n42] {
            std::fs::write(path, path.file_name().unwrap().as_encoded_bytes()).unwrap();
        }
        assert_eq!(m1n1_armv7_for(&m1n1, "n42").unwrap(), n42);
        assert_eq!(m1n1_armv7_for(&m1n1, "p105").unwrap(), generic);
    }

    fn tools_directory(names: &[&str], list: Option<&str>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for name in names {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        if let Some(list) = list {
            std::fs::write(dir.path().join(RAM_TOOLS), list).unwrap();
        }
        dir
    }

    const LIST: &str = r#"schema = 1
[tools.dropbear]
path = "usr/sbin/dropbear"
mode = 0o755
[tools.orchard-new]
path = "usr/libexec/orchard/orchard-new"
mode = 0o700
"#;

    #[test]
    fn tools_with_a_list_give_exactly_what_it_names() {
        // sfdisk is there and in the fallback list, but this list leaves it out.
        let dir = tools_directory(
            &["busybox", "dropbear", "sfdisk", "orchard-new"],
            Some(LIST),
        );
        let tool = |name: &str, path: &str, mode| RamTool {
            name: name.to_owned(),
            path: path.to_owned(),
            mode,
        };
        assert_eq!(
            ram_tools(dir.path()).unwrap(),
            [
                tool("dropbear", "usr/sbin/dropbear", 0o755),
                tool("orchard-new", "usr/libexec/orchard/orchard-new", 0o700),
            ]
        );
        // A tool the list names has to be there.
        std::fs::remove_file(dir.path().join("orchard-new")).unwrap();
        let error = ram_tools(dir.path()).unwrap_err();
        assert!(
            error.message.contains("names orchard-new"),
            "{}",
            error.message
        );
    }

    #[test]
    fn tools_without_a_list_give_the_fallback_ones_they_have() {
        let dir = tools_directory(
            &["busybox", "dropbear", "dropbearkey", "iw", "orchard-new"],
            None,
        );
        let placed: Vec<(String, String, u32)> = ram_tools(dir.path())
            .unwrap()
            .into_iter()
            .map(|t| (t.name, t.path, t.mode))
            .collect();
        let expected = [
            ("dropbear", "usr/sbin/dropbear"),
            ("dropbearkey", "usr/bin/dropbearkey"),
            ("iw", "usr/sbin/iw"),
        ]
        .map(|(n, p)| (n.to_owned(), p.to_owned(), 0o755));
        assert_eq!(placed, expected);
    }

    #[test]
    fn a_bad_list_is_refused() {
        for (list, message) in [
            (
                "schema = 2\n[tools.a]\npath = \"usr/a\"\nmode = 0o755\n",
                "schema",
            ),
            ("schema = 1\n", "no [tools.NAME]"),
            (
                "schema = 1\n[tools.a]\npath = \"usr/a\"\n",
                "a path and a mode",
            ),
            (
                "schema = 1\n[tools.a]\npath = \"../a\"\nmode = 0o755\n",
                "relative path",
            ),
            (
                "schema = 1\n[tools.a]\npath = \"/usr/a\"\nmode = 0o755\n",
                "relative path",
            ),
            (
                "schema = 1\n[tools.\"..\"]\npath = \"usr/a\"\nmode = 0o755\n",
                "plain name",
            ),
            (
                "schema = 1\n[tools.a]\npath = \"usr/a\"\nmode = 0o4755\n",
                "beyond 0o777",
            ),
            (
                "schema = 1\n[tools.a]\npath = \"usr/a\"\nmode = -1\n",
                "beyond 0o777",
            ),
            ("schema = [", "unreadable"),
        ] {
            let dir = tools_directory(&["a"], Some(list));
            let error = ram_tools(dir.path()).unwrap_err();
            assert!(error.message.contains(message), "{list}: {}", error.message);
        }
    }
}
