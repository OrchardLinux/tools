//! The install tools made here from an orchard checkout: what `install`
//! puts into the install system in place of the published
//! `install-tools(-armv7).tar.gz`, so a change to the install system (the
//! boot hook `run`, the USB receiver, `install_device.py`) can be installed
//! before orchard publishes it.
//!
//! orchard's CI makes the published archive with
//! `producers/platforms_index.py`'s `write_install_tools`, from the static
//! tools of the root's architecture and the files of
//! `boot/initramfs/install`. This runs that same function of the checkout
//! (its text, not a copy of it) on the static tools a build of the checkout
//! uses for the board (`components::tools`), so the archive is the one CI
//! would publish from this state of the checkout.
//!
//! The archive is reproducible, so it is kept under its SHA-256
//! (`work/install-tools/ARCH/SHA256/NAME`): the same checkout gives the same
//! file, and another checkout's archive stays beside it.
use crate::platform::descriptor;
use crate::{components, invalid, json, sources, Build, Staged};
use orchard_cache::{Code, Context, Error, Result};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Install tools made on this computer from an orchard checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallTools {
    /// The root architecture they are for (orchard's kernel ARCH: arm64, arm).
    pub architecture: String,
    /// The archive, named as orchard publishes it.
    pub file: PathBuf,
    pub bytes: u64,
    pub sha256: String,
    /// The checkout they were made from.
    pub checkout: PathBuf,
    /// Its commit, where it is a git checkout.
    pub commit: Option<String>,
    /// Whether what the archive is made from differs from that commit.
    pub changed: bool,
}

impl InstallTools {
    /// Whether these are the 32-bit root's tools.
    pub fn arm(&self) -> bool {
        self.architecture == "arm"
    }

    /// Where they come from, for the person: the checkout, its commit and
    /// whether it has changes beyond it.
    pub fn origin(&self) -> String {
        let commit = match &self.commit {
            Some(commit) => format!(" at {}", &commit[..commit.len().min(12)]),
            None => String::new(),
        };
        let changed = if self.changed { " with uncommitted changes" } else { "" };
        format!("the orchard checkout {}{commit}{changed}", self.checkout.display())
    }
}

/// The name orchard publishes the install tools of `architecture` under.
pub fn file_name(architecture: &str) -> &'static str {
    match architecture {
        "arm" => "install-tools-armv7.tar.gz",
        _ => "install-tools.tar.gz",
    }
}

/// Whether `root` is an orchard checkout whose install tools can be made
/// here: a git checkout with the recipe orchard's CI makes them with.
pub fn is_checkout(root: &Path) -> bool {
    root.join(".git").exists() && root.join("producers/platforms_index.py").is_file()
}

/// What orchard's CI runs to make the archive, called on the checkout's own
/// recipe: `write_install_tools(TOOLS, OUTPUT)` of the file in argv[1].
const DRIVER: &str = "import importlib.util as u, pathlib as p, sys; \
s = u.spec_from_file_location('orchard_platforms_index', sys.argv[1]); \
m = u.module_from_spec(s); s.loader.exec_module(m); \
m.write_install_tools(p.Path(sys.argv[2]), p.Path(sys.argv[3]))";

/// The paths of the checkout the archive is made from: the install system's
/// files, the static tools' recipe and the recipe that packs them.
fn inputs(build: &Build) -> Vec<String> {
    let mut paths = vec!["boot/initramfs/install".to_owned(), "producers/platforms_index.py".to_owned()];
    paths.extend(build.contract.tools.iter().cloned());
    paths
}

/// The install tools of `board`'s root architecture, made from the checkout
/// `build` reads. The caller holds the cache's lock while they are in use.
pub fn build(build: &Build, board: &str) -> Result<InstallTools> {
    if !is_checkout(&build.root) {
        return Err(invalid(format!(
            "{} is not an orchard checkout: install tools are made only from one",
            build.root.display()
        ))
        .hint("point ORCHARD_DATA or --data at an orchard git checkout"));
    }
    let architecture = descriptor(&build.root, board)?.arch;
    let tools = components::tools(build, board)?;
    let mut made = assemble(build, &architecture, &tools)?;
    made.commit = sources::git(&build.root, &["rev-parse", "HEAD"], &[]).ok().filter(|c| !c.is_empty());
    let mut status = vec!["status".to_owned(), "--porcelain".to_owned(), "--".to_owned()];
    status.extend(inputs(build));
    made.changed = sources::git(&build.root, &status, &[]).map_or(true, |out| !out.is_empty());
    Ok(made)
}

/// Runs the checkout's recipe on the static tools in `tools` and keeps the
/// archive under its SHA-256.
fn assemble(build: &Build, architecture: &str, tools: &Path) -> Result<InstallTools> {
    let recipe = build.producer("platforms_index.py");
    if !recipe.is_file() {
        return Err(Error::new(Code::NotFound, "this orchard has no producers/platforms_index.py to make install tools with")
            .context(build.root.display()));
    }
    let name = file_name(architecture);
    let work = build.cache.recipe_work("install-tools", architecture)?;
    std::fs::create_dir_all(&work).context(work.display())?;
    // The recipe refuses to write over an archive, so it writes beside the kept ones.
    let stage = tempfile::Builder::new().prefix("stage-").tempdir_in(&work).context(work.display())?;
    let _staged = Staged::new(stage.path());
    let output = stage.path().join(name);
    build.command(
        &[
            build.python.as_os_str(),
            OsStr::new("-c"),
            OsStr::new(DRIVER),
            recipe.as_os_str(),
            tools.as_os_str(),
            output.as_os_str(),
        ],
        &[],
    )?;
    let data = std::fs::read(&output).context(output.display())?;
    if data.is_empty() {
        return Err(Error::new(Code::Format, "the recipe made an empty archive").context(output.display()));
    }
    let sha256 = json::sha256(&data);
    let kept = work.join(&sha256);
    let file = kept.join(name);
    if !file.is_file() {
        std::fs::create_dir_all(&kept).context(kept.display())?;
        std::fs::rename(&output, &file).context(file.display())?;
    }
    Ok(InstallTools {
        architecture: architecture.to_owned(),
        file,
        bytes: data.len() as u64,
        sha256,
        checkout: build.root.clone(),
        commit: None,
        changed: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::tests::fixture;

    /// orchard's recipe, reduced to the function this calls: the tools'
    /// names and contents, then the install files', in order.
    const RECIPE: &str = r#"from pathlib import Path
ROOT = Path(__file__).resolve().parents[1]
def write_install_tools(tools, output):
    data = b''.join(path.name.encode() + b'=' + path.read_bytes() + b';'
                    for path in [*sorted(tools.iterdir()), *sorted((ROOT / 'boot/initramfs/install').iterdir())])
    with output.open('xb') as stream:
        stream.write(data)
"#;

    fn quiet(_: &str) {}

    #[test]
    fn install_tools_are_made_by_the_checkouts_recipe_and_kept_by_content() {
        let Some(fixture) = fixture() else { return };
        std::fs::write(fixture.root.join("producers/platforms_index.py"), RECIPE).unwrap();
        let install = fixture.root.join("boot/initramfs/install");
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join("run"), "hook").unwrap();
        let tools = tempfile::tempdir().unwrap();
        std::fs::write(tools.path().join("orchard-install-usb"), "receiver").unwrap();
        let build = Build::new(&fixture.root, &fixture.store, &quiet).unwrap();
        let made = assemble(&build, "arm", tools.path()).unwrap();
        let data = std::fs::read(&made.file).unwrap();
        assert_eq!(data, b"orchard-install-usb=receiver;run=hook;");
        assert_eq!((made.bytes, made.sha256.clone()), (data.len() as u64, json::sha256(&data)));
        assert!(made.arm());
        // Named as orchard publishes it, kept under its SHA-256.
        assert_eq!(made.file.file_name().unwrap(), "install-tools-armv7.tar.gz");
        let work = build.cache.work().join("install-tools").join("arm");
        assert_eq!(made.file.parent().unwrap(), work.join(&made.sha256));
        // The same inputs give the same file; nothing is left beside it.
        assert_eq!(assemble(&build, "arm", tools.path()).unwrap(), made);
        let mut left: Vec<_> = std::fs::read_dir(&work).unwrap().map(|item| item.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, [made.sha256.as_str()]);
        // A change to the install files is a new archive beside the first.
        std::fs::write(install.join("run"), "new hook").unwrap();
        let changed = assemble(&build, "arm", tools.path()).unwrap();
        assert_ne!(changed.sha256, made.sha256);
        assert!(made.file.is_file() && changed.file.is_file());
        assert_eq!(assemble(&build, "arm64", tools.path()).unwrap().file.file_name().unwrap(), "install-tools.tar.gz");
    }

    #[test]
    fn a_failing_recipe_is_an_error_not_a_fallback() {
        let Some(fixture) = fixture() else { return };
        let tools = tempfile::tempdir().unwrap();
        let build = Build::new(&fixture.root, &fixture.store, &quiet).unwrap();
        // No recipe at all.
        let _ = std::fs::remove_file(fixture.root.join("producers/platforms_index.py"));
        assert_eq!(assemble(&build, "arm", tools.path()).unwrap_err().code, Code::NotFound);
        // A recipe without the function CI calls.
        std::fs::write(fixture.root.join("producers/platforms_index.py"), "pass\n").unwrap();
        assert!(assemble(&build, "arm", tools.path()).is_err());
        let work = build.cache.work().join("install-tools").join("arm");
        assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
    }

    #[test]
    fn only_a_git_checkout_with_the_recipe_makes_install_tools() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_checkout(dir.path()));
        std::fs::create_dir_all(dir.path().join("producers")).unwrap();
        std::fs::write(dir.path().join("producers/platforms_index.py"), "").unwrap();
        // A dev build's copy of the recipes has no .git.
        assert!(!is_checkout(dir.path()));
        // A worktree's .git is a file.
        std::fs::write(dir.path().join(".git"), "gitdir: elsewhere").unwrap();
        assert!(is_checkout(dir.path()));
        assert_eq!(file_name("arm64"), "install-tools.tar.gz");
    }
}
