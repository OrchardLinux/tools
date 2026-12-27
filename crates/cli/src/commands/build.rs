//! `build` and `inputs`: a project's RAM payload or release, and what a
//! distribution's build takes from orchard finished. Both stream what the
//! producers print to stderr; the result is one document at the end.
use crate::args::Global;
use crate::output::{stderr_line as say, Output, Report};
use orchard_boards::catalog::{Board, Catalog};
use orchard_build::components::Given;
use orchard_build::project::{self, Choice, Release, Tree};
use orchard_build::{distro, examples, explain, inputs, install_tools, kernel, layer, manage, ram, snapshot, upstream, Build};
use orchard_cache::component::{Components, Lock};
use orchard_cache::store::Store;
use orchard_cache::{Code, Context, Error, Result};
use orchard_device::select;
use orchard_usb::{Host, Mode};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub struct BuildArgs {
    /// A payload directory (init, optional rootfs/), a distribution
    /// checkout (orchard.toml [release]), or the name of one of orchard's
    /// examples, such as hardware-check
    #[arg(default_value = ".")]
    directory: PathBuf,
    /// Distribution checkouts: the version to build (default: dev-DATE-TIME)
    #[arg(long)]
    version: Option<String>,
    /// The board named with the shared `--device` (its platform is built;
    /// default: orchard.local.toml, else the attached device), set by
    /// [`BuildArgs::locate`].
    #[arg(skip)]
    device: Option<String>,
    /// The platform to build, such as apple-16k; a distribution checkout
    /// takes it more than once, or all
    #[arg(long)]
    platform: Vec<String>,
    /// Reuse a staged kernel, device tree and module tree
    #[arg(long, conflicts_with = "kernel_tree")]
    kernel_dir: Option<PathBuf>,
    /// Build this kernel tree as it is, with its own defconfig (default:
    /// kernel in orchard.local.toml, else orchard's own kernel)
    #[arg(long = "kernel", alias = "kernel-tree", value_name = "DIR")]
    kernel_tree: Option<PathBuf>,
    /// Build the distribution's Mesa from this Mesa tree as it is, keeping
    /// its build in DIR/.orchard-out/ (default: mesa in orchard.local.toml,
    /// else the Mesa tree the build is started in)
    #[arg(long = "mesa", alias = "mesa-tree", value_name = "DIR")]
    mesa_tree: Option<PathBuf>,
    /// Distribution checkouts: build the image's [orchard] packages from
    /// this checkout of OrchardLinux/packages where it differs from the
    /// published repository
    #[arg(long)]
    packages: Option<PathBuf>,
    /// Reuse this Pongo
    #[arg(long)]
    pongo: Option<PathBuf>,
    /// Reuse this static BusyBox
    #[arg(long)]
    busybox: Option<PathBuf>,
    /// Reuse this loader (m1n1, or on a 32-bit board its 32-bit build)
    #[arg(long)]
    loader: Option<PathBuf>,
    /// Print what the build ran as plain commands
    #[arg(long)]
    explain: bool,
}

#[derive(clap::Args)]
pub struct InputsArgs {
    /// The JSON document to write
    #[arg(long)]
    output: PathBuf,
    /// A platform to resolve; repeat (default: every arm64 platform)
    #[arg(long)]
    platform: Vec<String>,
    /// A platform's staged kernel bundle instead of orchard's
    #[arg(long, value_name = "PLATFORM=DIRECTORY", value_parser = pair)]
    kernel_dir: Vec<(String, PathBuf)>,
    /// orchard's m1n1 to use as it is
    #[arg(long)]
    m1n1: Option<PathBuf>,
    /// The Pongo to use as it is
    #[arg(long)]
    pongo: Option<PathBuf>,
    /// A directory with the static tools to use as they are
    #[arg(long)]
    tools: Option<PathBuf>,
    /// Build the kernels from this kernel tree
    #[arg(long = "kernel", alias = "kernel-tree", value_name = "DIR", env = "ORCHARD_KERNEL_TREE")]
    kernel_tree: Option<PathBuf>,
}

fn pair(text: &str) -> std::result::Result<(String, PathBuf), String> {
    match text.split_once('=') {
        Some((name, path)) if !name.is_empty() && !path.is_empty() => {
            Ok((name.to_owned(), PathBuf::from(path)))
        }
        _ => Err("expected NAME=PATH".into()),
    }
}

/// What a build made.
#[derive(Serialize)]
struct Built {
    /// `payload` or `release`.
    kind: &'static str,
    /// The payload's directory, or the release's index.
    output: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    platform: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    boards: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    /// What the build ran, as a script.
    commands: String,
    #[serde(skip)]
    explain: Option<String>,
}

impl Report for Built {
    fn human(&self) -> Vec<u8> {
        match &self.explain {
            Some(script) => script.clone().into_bytes(),
            None => format!(
                "{}\nWhat it ran, as plain commands: {} (or orchard build --explain)\n",
                self.output, self.commands
            )
            .into_bytes(),
        }
    }
}

/// The board of the one device attached in DFU mode, Pongo or m1n1's
/// proxy, if the data describes it. Only m1n1's proxy is talked to (its
/// serial doesn't name the board; its device tree does).
fn attached_board(global: &Global, root: &Path) -> Option<String> {
    let selector = global.selector(None);
    let devices = select::matching(&mut Host, &selector).ok()?;
    let waiting: Vec<&orchard_usb::Device> = devices.iter().filter(|d| matches!(d.mode, Mode::Dfu | Mode::Pongo | Mode::M1n1)).collect();
    let select::Choice::One(i) = selector.choose(&waiting).ok()? else {
        return None;
    };
    let device = &orchard_device::m1n1_board::with_board(waiting[i]);
    let hex = |text: &Option<String>| {
        text.as_deref()
            .and_then(|t| u32::from_str_radix(t, 16).ok())
    };
    let catalog = Catalog::open(root).ok()?;
    Some(
        catalog
            .board_for(hex(&device.identity.chip)?, hex(&device.identity.board_id)?)
            .ok()?
            .name,
    )
}

impl BuildArgs {
    /// The board named with --device, else in the project's
    /// orchard.local.toml.
    pub fn board(&self) -> Result<Option<String>> {
        match &self.device {
            Some(device) => Ok(Some(device.clone())),
            None => Ok(project::local(&self.directory)?.device),
        }
    }

    /// The Pongo given to use as it is.
    pub fn pongo(&self) -> Option<&Path> {
        self.pongo.as_deref()
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Reads a bare name that is no directory here as orchard's example of
    /// that name, in the recipes in use (the dev build's, or `--data`). A
    /// directory here wins; when an example has its name too, the line
    /// said tells which one is used.
    pub fn locate(mut self, global: &Global, say: &dyn Fn(&str)) -> Result<BuildArgs> {
        self.device = global.device.board.clone();
        let Some(name) = self.directory.to_str().filter(|text| examples::is_name(text)).map(str::to_owned) else {
            return Ok(self);
        };
        let store = Store::open(global.cache.as_deref())?;
        if self.directory.exists() {
            // Only recipes already here: a directory of one's own never
            // waits for a download.
            let root = global.data.clone().or_else(|| snapshot::existing(&store));
            if root.is_some_and(|root| examples::find(&root, &name).is_ok()) {
                say(&format!("{name}: ./{name}, the directory here, not orchard's example"));
            }
            return Ok(self);
        }
        let root = snapshot::resolve(global.data.as_deref(), &store, say)?;
        self.directory = examples::find(&root, &name)?;
        match snapshot::record(&root).and_then(|record| record["tag"].as_str().map(str::to_owned)) {
            Some(tag) => say(&format!("{name}: the dev build's example ({tag})")),
            None => say(&format!("{name}: the example in {}", root.display())),
        }
        Ok(self)
    }

    /// `run`'s other reading of `--kernel`: a path that is no directory is
    /// a finished kernel image to boot, and nothing is built.
    pub fn kernel_image(&self) -> Option<&Path> {
        self.kernel_tree.as_deref().filter(|path| !path.is_dir())
    }
}

pub fn build(global: &Global, args: &BuildArgs) -> Result<Output> {
    built(global, args).map(Into::into)
}

/// Builds the RAM payload of the project in `args`' directory and returns
/// where it is.
pub fn payload(global: &Global, args: &BuildArgs) -> Result<PathBuf> {
    built(global, args).map(|built| PathBuf::from(built.output))
}

/// Where `args`' directory is a distribution checkout: the index of its
/// release, built first when `build`, else the last build's.
pub fn release(global: &Global, args: &BuildArgs, build: bool) -> Result<Option<PathBuf>> {
    let directory = args.directory.canonicalize().context(args.directory.display())?;
    let Some((checkout, _)) = project::find_release(&directory)? else {
        return Ok(None);
    };
    match build {
        true => built(global, args).map(|built| Some(PathBuf::from(built.output))),
        false => distro::latest(&checkout).map(Some),
    }
}

fn built(global: &Global, args: &BuildArgs) -> Result<Built> {
    // A jailbroken iPhone has no Podman, so it cannot compile the kernel,
    // m1n1 and the rest. It boots what a computer built: `orchard install`
    // and `orchard launch` fetch published builds, and `orchard run` takes
    // a prebuilt payload with `--no-build`.
    if cfg!(target_os = "ios") {
        return Err(orchard_cache::Error::new(
            orchard_cache::Code::Unsupported,
            "building is not supported on iOS: the recipes compile in Podman containers",
        )
        .hint("build on a computer; on the phone use orchard install, orchard launch, or orchard run --no-build on a payload a computer built"));
    }
    orchard_build::catch_interrupts();
    let store = Store::open(global.cache.as_deref())?;
    let directory = args
        .directory
        .canonicalize()
        .context(args.directory.display())?;
    let cache = Components::open(store.dir())?;
    manage::fit(&cache, manage::budget(), &say);
    manage::check_free(&[cache.root(), &directory])?;
    // Held from before the recipes are chosen: what deletes recipes and
    // entries waits for it or leaves them alone.
    let _held = cache.lock(false, &say)?;
    let root = snapshot::resolve(global.data.as_deref(), &store, &say)?;
    let build = Build::new(&root, &store, &say)?;
    let attached = attached_board(global, &build.root);
    let usb = orchard_usb::unavailable();
    let choice = Choice {
        platforms: &args.platform,
        device: args.device.as_deref(),
        attached: attached.as_deref(),
        usb: usb.as_deref(),
    };
    let read = |path: &Path| std::fs::read_to_string(path).context(path.display());
    if let Some((checkout, release)) = project::find_release(&directory)? {
        return release_build(&build, &store, args, &choice, &checkout, &release, &checkout, None);
    }
    // No project here: a Mesa tree builds the default distribution with it,
    // a kernel tree the board's kernel. A flag or orchard.local.toml names
    // the tree before the one the build is started in.
    let detected = project::detect_tree(&directory);
    let shown = |tree: &Path| match std::env::current_dir().ok().and_then(|here| here.canonicalize().ok()) {
        Some(here) if here == tree => ".".to_owned(),
        _ => tree.display().to_string(),
    };
    let mesa = match (project::mesa_tree(&directory, args.mesa_tree.as_deref())?, &detected) {
        (Some(tree), _) => Some(tree),
        (None, Some(Tree::Mesa(tree))) => {
            say(&format!("Building with the Mesa tree in {}", shown(tree)));
            Some(tree.clone())
        }
        (None, _) => None,
    };
    if let Some(tree) = mesa {
        manage::check_free(&[&tree])?;
        let (checkout, release, _held) = distribution(&store, &directory, &tree)?;
        return release_build(&build, &store, args, &choice, &checkout, &release, &directory, Some(tree));
    }
    if let (Some(Tree::Kernel(found)), false) = (&detected, directory.join("init").is_file()) {
        let tree = match project::kernel_tree(&directory, args.kernel_tree.as_deref())? {
            Some(tree) => tree,
            None => {
                say(&format!("Building with the kernel tree in {}", shown(found)));
                found.clone()
            }
        };
        let settings = project::local(&directory)?;
        let board = kernel_board(args.device.as_deref().or(settings.device.as_deref()), attached.clone(), usb.clone())?;
        let made = layer::build(&build, &board, &tree)?;
        let commands = kernel::work_directory(&build, &board, Some(&tree))?.join("commands.sh");
        let title = format!("orchard build: the {} kernel of {board} from {}", made.platform, tree.display());
        std::fs::write(&commands, explain::script(&build.explain.steps(), &title, &build.python)).context(commands.display())?;
        say(&format!("Built the platform layer of {} with kernel {}", made.platform, made.kernel_release));
        return Ok(Built {
            kind: "kernel",
            output: made.file.display().to_string(),
            platform: Some(made.platform),
            boards: made.boards,
            version: None,
            explain: if args.explain { Some(read(&commands)?) } else { None },
            commands: commands.display().to_string(),
        });
    }
    for (flag, given) in [
        ("--mesa", args.mesa_tree.is_some()),
        ("--packages", args.packages.is_some()),
        ("--version", args.version.is_some()),
    ] {
        if given {
            return Err(Error::new(
                Code::InvalidInput,
                format!("{flag} is for distribution checkouts (orchard.toml [release])"),
            ));
        }
    }
    let given = Given {
        kernel: args.kernel_dir.clone(),
        busybox: args.busybox.clone(),
        loader: args.loader.clone(),
        pongo: args.pongo.clone(),
        kernel_tree: args.kernel_tree.clone(),
    };
    let built = ram::build_directory(&build, &directory, &choice, &given)?;
    Ok(Built {
        kind: "payload",
        output: built.output.display().to_string(),
        platform: Some(built.platform),
        boards: built.boards,
        version: None,
        explain: if args.explain {
            Some(read(&built.commands)?)
        } else {
            None
        },
        commands: built.commands.display().to_string(),
    })
}

/// The distribution a Mesa tree's build builds: `distribution` in
/// orchard.local.toml, else an Omarchy A checkout beside the tree, else the
/// one kept in the cache (held while the returned lock lives).
fn distribution(store: &Store, directory: &Path, tree: &Path) -> Result<(PathBuf, Release, Option<upstream::Checkout>)> {
    let settings = project::local(directory)?;
    let beside = tree.parent().map(|parent| parent.join(upstream::DISTRIBUTION));
    for (candidate, named) in [(settings.distribution.clone(), true), (beside, false)] {
        let Some(candidate) = candidate.filter(|path| named || path.join(project::NAME).is_file()) else {
            continue;
        };
        let found = candidate.canonicalize().ok().map(|path| project::find_release(&path)).transpose()?.flatten();
        match found {
            Some((checkout, release)) => {
                say(&format!("Distribution: {} in {}", release.name, checkout.display()));
                return Ok((checkout, release, None));
            }
            None if named => {
                return Err(Error::new(
                    Code::InvalidInput,
                    format!(
                        "{}: distribution: {} is not a distribution checkout (orchard.toml [release])",
                        settings.path.unwrap_or_default().display(),
                        candidate.display()
                    ),
                ))
            }
            None => {}
        }
    }
    let held = upstream::checkout(store, upstream::DISTRIBUTION, &say)?;
    match project::find_release(&held.path)? {
        Some((checkout, release)) => Ok((checkout, release, Some(held))),
        None => Err(Error::new(Code::Format, format!("{} is not a distribution checkout", held.path.display()))),
    }
}

/// A distribution's release: `checkout`'s build entry, with the choices
/// (platform, kernel tree, packages) read in `settings`, the directory the
/// build was started in.
#[allow(clippy::too_many_arguments)]
fn release_build(
    build: &Build,
    store: &Store,
    args: &BuildArgs,
    choice: &Choice,
    checkout: &Path,
    release: &Release,
    settings: &Path,
    mesa: Option<PathBuf>,
) -> Result<Built> {
    let payload_only = [
        ("--kernel-dir", args.kernel_dir.is_some()),
        ("--pongo", args.pongo.is_some()),
        ("--busybox", args.busybox.is_some()),
        ("--loader", args.loader.is_some()),
    ];
    if let Some((flag, _)) = payload_only.iter().find(|(_, given)| *given) {
        return Err(Error::new(
            Code::InvalidInput,
            format!("{flag} is for RAM payloads; {} is a distribution checkout (orchard.toml [release])", checkout.display()),
        ));
    }
    let platforms = match release.selects_platform {
        true => Some(project::platforms(settings, &build.root, choice)?),
        false if args.platform.is_empty() && args.device.is_none() => None,
        false => {
            return Err(Error::new(
                Code::InvalidInput,
                format!(
                    "{}'s build entry builds every platform and takes no --platform or --device; update the \
                     distribution (orchard.toml [release] selects-platform = true)",
                    release.name
                ),
            ))
        }
    };
    let mesa = match mesa {
        Some(tree) => Some(tree),
        None => project::mesa_tree(settings, args.mesa_tree.as_deref())?,
    };
    // The packages checkout: given, in the settings, beside the directory
    // started in or beside the distribution's; with a Mesa tree and none of
    // those, the one kept in the cache.
    let mut packages = project::packages(settings, args.packages.as_deref())?;
    let refused = project::local(settings)?.packages == Some(None);
    if packages.is_none() && !refused && settings != checkout {
        packages = project::packages(checkout, None)?;
    }
    let mut held = None;
    if let (Some(_), None) = (&mesa, &packages) {
        if refused {
            return Err(Error::new(
                Code::InvalidInput,
                "a Mesa tree is built with the package repository's recipe, but orchard.local.toml says packages = false",
            ));
        }
        let cached = upstream::checkout(store, upstream::PACKAGES, &say)?;
        packages = Some(cached.path.clone());
        held = Some(cached);
    }
    let request = distro::Request {
        version: args.version.clone(),
        platforms,
        kernel_tree: project::kernel_tree(settings, args.kernel_tree.as_deref())?,
        packages,
        mesa_tree: mesa,
    };
    let built = distro::build(build, checkout, release, &request)?;
    drop(held);
    // A distribution kept in the cache keeps its newest release only.
    if upstream::is_cached(store, checkout) {
        distro::keep_latest(checkout)?;
    }
    let read = |path: &Path| std::fs::read_to_string(path).context(path.display());
    Ok(Built {
        kind: "release",
        output: built.index.display().to_string(),
        platform: None,
        boards: Vec::new(),
        version: Some(built.version),
        explain: if args.explain { Some(read(&built.commands)?) } else { None },
        commands: built.commands.display().to_string(),
    })
}

/// The board a kernel is built for without a project: the one named, else
/// the one attached in DFU or Pongo mode.
fn kernel_board(named: Option<&str>, attached: Option<String>, usb: Option<String>) -> Result<String> {
    if let Some(board) = named.map(str::to_owned).or(attached) {
        return Ok(board);
    }
    Err(Error::new(
        Code::InvalidInput,
        match usb {
            Some(why) => format!("{why}\nTo build the kernel without the device, name its board with --device BOARD."),
            None => "which board is the kernel for? Put the device in DFU mode first, or name its board with --device BOARD".into(),
        },
    ))
}

/// What `install` takes from this computer in place of the chosen Orchard's.
#[derive(Debug, Default)]
pub struct LocalParts {
    /// The platform layer with the kernel built from a kernel tree.
    pub layer: Option<layer::Layer>,
    /// The install tools made from the orchard checkout the data is.
    pub install_tools: Option<install_tools::InstallTools>,
}

/// For `install`: the platform layer of the board's platform with the
/// kernel built from `tree` (`--kernel`), and with `tools` the install tools
/// made from the orchard checkout the data is, built as `build` builds, with
/// its cache, recipes and checks. The board is `device`, else the attached
/// one. Both stay in the cache; the lock that comes with them, held once for
/// both, keeps them there. An error comes with the step it ended
/// (`kernel`, `install-tools`), so the run names what failed.
pub fn local_parts(global: &Global, device: Option<&str>, tree: Option<&Path>, tools: bool) -> std::result::Result<(LocalParts, Lock), (&'static str, Error)> {
    let mut step = if tree.is_some() { "kernel" } else { "install-tools" };
    let made = make_local_parts(global, device, tree, tools, &mut step);
    made.map_err(|e| (step, e))
}

fn make_local_parts(global: &Global, device: Option<&str>, tree: Option<&Path>, tools: bool, step: &mut &'static str) -> Result<(LocalParts, Lock)> {
    orchard_build::catch_interrupts();
    let store = Store::open(global.cache.as_deref())?;
    let cache = Components::open(store.dir())?;
    manage::fit(&cache, manage::budget(), &say);
    manage::check_free(&[cache.root()])?;
    let held = cache.lock(false, &say)?;
    let root = snapshot::resolve(global.data.as_deref(), &store, &say)?;
    let build = Build::new(&root, &store, &say)?;
    let attached = match device {
        Some(_) => None,
        None => attached_board(global, &build.root),
    };
    let board = kernel_board(device, attached, orchard_usb::unavailable())?;
    let mut local = LocalParts::default();
    if let Some(tree) = tree {
        let layer = layer::build(&build, &board, tree)?;
        say(&format!(
            "Built the platform layer of {} with kernel {}: {}",
            layer.platform,
            layer.kernel_release,
            layer.file.display()
        ));
        local.layer = Some(layer);
    }
    if tools {
        *step = "install-tools";
        let made = install_tools::build(&build, &board)?;
        say(&format!("Made the install tools from {}: {}", made.origin(), made.file.display()));
        local.install_tools = Some(made);
    }
    Ok((local, held))
}

/// U-Boot for `board` from the tree `source`, for a phone it goes on.
pub fn uboot(global: &Global, board: &Board, source: &Path) -> Result<Vec<u8>> {
    orchard_build::catch_interrupts();
    let store = Store::open(global.cache.as_deref())?;
    let cache = Components::open(store.dir())?;
    manage::check_free(&[cache.root(), source])?;
    let _held = cache.lock(false, &say)?;
    let root = snapshot::resolve(global.data.as_deref(), &store, &say)?;
    let build = Build::new(&root, &store, &say)?;
    let soc = Catalog::open(&root)?.board_chip(board)?.soc;
    let image = orchard_build::components::uboot_from(&build, &soc, source)?;
    std::fs::read(&image).context(image.display())
}

/// Where an inputs document was written.
#[derive(Serialize)]
struct Resolved {
    output: String,
    platforms: Vec<String>,
}

impl Report for Resolved {
    fn human(&self) -> Vec<u8> {
        format!(
            "orchard inputs for {}: {}\n",
            self.platforms.join(", "),
            self.output
        )
        .into_bytes()
    }
}

pub fn inputs(global: &Global, args: &InputsArgs) -> Result<Output> {
    orchard_build::catch_interrupts();
    let store = Store::open(global.cache.as_deref())?;
    let _held = Components::open(store.dir())?.lock(false, &say)?;
    // Under `build`, the entry's orchard is the data the build was started with.
    let checkout = std::env::var_os("ORCHARD_CHECKOUT").map(PathBuf::from);
    let root = snapshot::resolve(global.data.as_deref().or(checkout.as_deref()), &store, &say)?;
    let build = Build::new(&root, &store, &say)?;
    let request = inputs::Request {
        platforms: args.platform.clone(),
        kernels: args.kernel_dir.iter().cloned().collect(),
        m1n1: args.m1n1.clone(),
        pongo: args.pongo.clone(),
        tools: args.tools.clone(),
        kernel_tree: args.kernel_tree.clone(),
        parts: None,
    };
    let document = inputs::resolve(&build, &request)?;
    if let Some(parent) = args.output.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).context(parent.display())?;
    }
    std::fs::write(&args.output, orchard_build::json::pretty(&document))
        .context(args.output.display())?;
    Ok(Resolved {
        output: args.output.display().to_string(),
        platforms: document["platforms"]
            .as_object()
            .map(|p| p.keys().cloned().collect())
            .unwrap_or_default(),
    }
    .into())
}

/// Where the published components' keys were written.
#[derive(Serialize)]
struct Keys {
    output: String,
    keys: serde_json::Value,
}

impl Report for Keys {
    fn human(&self) -> Vec<u8> {
        orchard_build::json::pretty(&self.keys).into_bytes()
    }
}

pub fn component_keys(global: &Global, output: &Path, platforms: &[String]) -> Result<Output> {
    let store = Store::open(global.cache.as_deref())?;
    let root = snapshot::resolve(global.data.as_deref(), &store, &say)?;
    let build = Build::new(&root, &store, &say)?;
    let platforms = match platforms.is_empty() {
        true => orchard_build::platform::platforms(&build.root, "arm64")?,
        false => platforms.to_vec(),
    };
    let keys = orchard_build::published::keys_document(&build, &platforms)?;
    std::fs::write(output, orchard_build::json::pretty(&keys)).context(output.display())?;
    Ok(Keys {
        output: output.display().to_string(),
        keys,
    }
    .into())
}

#[cfg(test)]
mod tests {
    use crate::args::{Cli, Command};
    use clap::Parser;
    use std::path::Path;

    #[test]
    fn the_kernel_tree_is_named_by_kernel_and_by_its_older_name() {
        for flag in ["--kernel", "--kernel-tree"] {
            let Ok(Command::Build(args)) = Cli::try_parse_from(["orchard", "build", "payload", flag, "linux"]).map(|cli| cli.command) else {
                panic!("build {flag} does not parse");
            };
            assert_eq!(args.kernel_tree.as_deref(), Some(Path::new("linux")), "{flag}");
            let Ok(Command::Inputs(args)) = Cli::try_parse_from(["orchard", "inputs", "--output", "inputs.json", flag, "linux"]).map(|cli| cli.command) else {
                panic!("inputs {flag} does not parse");
            };
            assert_eq!(args.kernel_tree.as_deref(), Some(Path::new("linux")), "{flag}");
        }
        assert!(Cli::try_parse_from(["orchard", "build", "--kernel", "linux", "--kernel-dir", "staged"]).is_err());
        assert!(Cli::try_parse_from(["orchard", "build", "--kernel", "a", "--kernel-tree", "b"]).is_err());
    }

    #[test]
    fn the_mesa_tree_is_named_by_mesa_and_by_mesa_tree() {
        for flag in ["--mesa", "--mesa-tree"] {
            let Ok(Command::Build(args)) = Cli::try_parse_from(["orchard", "build", flag, "../mesa"]).map(|cli| cli.command) else {
                panic!("build {flag} does not parse");
            };
            assert_eq!(args.mesa_tree.as_deref(), Some(Path::new("../mesa")), "{flag}");
        }
    }

    #[test]
    fn a_kernel_without_a_project_is_for_the_named_or_the_attached_board() {
        use super::kernel_board;
        assert_eq!(kernel_board(Some("n841"), Some("j71b".into()), None).unwrap(), "n841");
        assert_eq!(kernel_board(None, Some("j71b".into()), None).unwrap(), "j71b");
        let error = kernel_board(None, None, None).unwrap_err();
        assert_eq!(error.code, orchard_cache::Code::InvalidInput);
        assert!(error.message.contains("DFU mode first") && error.message.contains("--device BOARD"), "{error}");
        let error = kernel_board(None, None, Some("no USB here".into())).unwrap_err();
        assert!(error.message.starts_with("no USB here\n") && error.message.contains("--device BOARD"), "{error}");
    }
}
