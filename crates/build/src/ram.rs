//! A RAM payload: a project's `init` and `rootfs/` packed with the kernel,
//! every board's device tree and the loader into `out/PLATFORM/linux.bin`.
//!
//! Device startup belongs to the project's `/init`. The components come
//! from the cache; the image itself is made by orchard's assembly producers
//! (`initramfs.py`, `assemble.py`, `cascadia.py`), so its format is theirs.
use crate::components::{self, cascadia_profile, takes_cascadia, Given};
use crate::platform::{boards, descriptor, Descriptor};
use crate::project::{self, Choice, Project};
use crate::{copy_tree, explain, invalid, read_text, recipes, write_text, Build};
use orchard_cache::component::digest;
use orchard_cache::{Code, Context, Error, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The largest image Pongo's uploader takes.
const LIMIT: u64 = 128 << 20;
const SESSION_FILES: [&str; 2] = ["usb-session", "usb-identity"];
const AUTHORIZED: &str = "etc/orchard/authorized_keys";

/// A built payload.
#[derive(Debug, Clone)]
pub struct Built {
    /// `DIRECTORY/out/PLATFORM`.
    pub output: PathBuf,
    pub platform: String,
    pub boards: Vec<String>,
    pub kernel_release: String,
    /// What the build ran, as a script.
    pub commands: PathBuf,
}

/// Builds `directory/init` plus the optional `directory/rootfs/` for every
/// board of one platform, into `directory/out/PLATFORM/`.
pub fn build_directory(
    build: &Build,
    directory: &Path,
    choice: &Choice,
    given: &Given,
) -> Result<Built> {
    let directory = directory.canonicalize().context(directory.display())?;
    let mut built = assemble_directory(build, &directory, choice, given)?;
    built.commands = built.output.join("commands.sh");
    let name = built
        .output
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let title = format!("orchard build {} ({name})", directory.display());
    write_text(
        &built.commands,
        &explain::script(&build.explain.steps(), &title, &build.python),
    )?;
    Ok(built)
}

fn assemble_directory(
    build: &Build,
    directory: &Path,
    choice: &Choice,
    given: &Given,
) -> Result<Built> {
    let root = &build.root;
    let settings = match project::read(directory)? {
        Project::Payload(settings) => settings,
        Project::Release(_) => {
            return Err(invalid(format!(
                "{} describes a distribution, not a RAM payload",
                directory.join(project::NAME).display()
            )))
        }
    };
    let platform = project::platform(directory, root, choice)?;
    let described = descriptor(root, &platform)?;
    let mut platform_boards = boards(root, &platform)?;
    let chosen = project::board(directory, root, &platform, choice)?;
    if described.arch == "arm" {
        let board = chosen
            .clone()
            .expect("a 32-bit platform needs a chosen board");
        platform_boards.retain(|name, _| *name == board);
    }
    // The kernel's board layer carries one board's external modules: the
    // chosen board's, else the first's.
    let board = chosen.unwrap_or_else(|| {
        platform_boards
            .keys()
            .next()
            .expect("a platform has a board")
            .clone()
    });
    let output = directory.join("out").join(&platform);
    std::fs::create_dir_all(&output).context(output.display())?;
    let _ = std::fs::remove_file(output.join("build.json"));
    let init = directory.join("init");
    if !init.is_file() {
        return Err(invalid(format!(
            "missing device startup script: {}",
            init.display()
        )));
    }
    let overlay = directory.join("rootfs");
    let mut files = overlay_files(&overlay)?;
    let tools = components::tools(build, &board)?;
    // The static tools the project asks for (all without `tools`), placed
    // as orchard's RAM tools list says; the project's own rootfs/ files
    // come first.
    let chosen = chosen_tools(
        components::ram_tools(&tools)?,
        &settings,
        &directory.join(project::NAME),
    )?;
    let mut modes = BTreeMap::new();
    for tool in chosen {
        if !files.contains_key(&tool.path) {
            files.insert(tool.path.clone(), tools.join(&tool.name));
            modes.insert(tool.path, tool.mode);
        }
    }
    if settings.transport {
        for (destination, source) in session_files(build)? {
            if files.contains_key(&destination) {
                return Err(invalid(format!(
                    "rootfs/ provides {destination}; set transport = false under [payload] in orchard.toml to supply your own"
                )));
            }
            files.insert(destination, source);
        }
    }
    let mut given = given.clone();
    if given.kernel.is_none() {
        given.kernel_tree = project::kernel_tree(directory, given.kernel_tree.as_deref())?;
        if let Some(tree) = &given.kernel_tree {
            build.say(format!("Kernel from the tree {}", tree.display()));
        } else if platform_boards.len() > 1 {
            build.say(format!(
                "Kernel layer of {board}: its external modules are the payload's"
            ));
        }
    }
    if given.busybox.is_none() {
        given.busybox = Some(tools.join("busybox"));
    }
    let parts = components::prepare(build, &board, &given)?;
    let name = directory.file_name().unwrap_or_default().to_string_lossy();
    let hostname: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    let hostname: String = hostname.trim_matches(['-', '_']).chars().take(63).collect();
    let payload = Payload {
        described: &described,
        boards: &platform_boards,
        parts: &parts,
        init: &init,
        files: &files,
        modes: &modes,
        hostname: if hostname.is_empty() {
            "orchard-ram"
        } else {
            &hostname
        },
        modules: settings.modules,
        bootargs: "console=tty0 loglevel=7 rdinit=/init",
    };
    let mut receipt = assemble(build, &output, &payload)?;
    // Added and removed overlay files count too, not only changes to old ones.
    receipt["overlay"] =
        json!({"path": overlay, "sha256": recipes::key(directory, &["rootfs"], &[])?});
    receipt["firmware"] = json!(settings.firmware);
    if settings.firmware {
        let run = output.join("run.toml");
        let text = std::fs::read_to_string(&run).context(run.display())?;
        write_text(&run, &format!("{text}firmware = true\n"))?;
    }
    receipt["kernel_tree"] = json!(given.kernel_tree);
    write_text(&output.join("build.json"), &pretty(&receipt))?;
    build.say(format!(
        "Built {}. No device was accessed.",
        output.join("linux.bin").display()
    ));
    Ok(Built {
        output,
        platform,
        boards: platform_boards.into_keys().collect(),
        kernel_release: receipt["kernel_release"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        commands: PathBuf::new(),
    })
}

/// The tools of orchard's RAM tools list `listed` the payload `settings`
/// ask for, in their order: all of them without `tools`. A name the list
/// lacks is refused, and so is a USB session without its SSH server.
fn chosen_tools(
    listed: Vec<components::RamTool>,
    settings: &project::Payload,
    file: &Path,
) -> Result<Vec<components::RamTool>> {
    let Some(wanted) = &settings.tools else {
        return Ok(listed);
    };
    let names = || {
        let names: Vec<&str> = listed.iter().map(|tool| tool.name.as_str()).collect();
        if names.is_empty() {
            "none".to_owned()
        } else {
            names.join(", ")
        }
    };
    let mut chosen = Vec::new();
    for name in wanted {
        let Some(tool) = listed.iter().find(|tool| tool.name == *name) else {
            return Err(invalid(format!(
                "{}: tools names {name}, which orchard's RAM tools list \
                 (boot/initramfs/recovery/ram-tools.toml) lacks; it has {}",
                file.display(),
                names()
            )));
        };
        chosen.push(tool.clone());
    }
    // The USB session helper starts Dropbear for `orchard shell` and `exec`.
    let ssh = ["dropbear", "dropbearkey"];
    if settings.transport && !ssh.iter().all(|n| wanted.iter().any(|w| w == n)) {
        return Err(invalid(format!(
            "{}: the USB session helper needs dropbear and dropbearkey in tools",
            file.display()
        ))
        .hint(
            "add them to tools, or set transport = false under [payload] to leave the session out",
        ));
    }
    Ok(chosen)
}

fn pretty(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).expect("a receipt serializes");
    text.push('\n');
    text
}

/// `destination → file` for the regular files under a project's `rootfs/`.
fn overlay_files(overlay: &Path) -> Result<BTreeMap<String, PathBuf>> {
    fn walk(directory: &Path, overlay: &Path, files: &mut BTreeMap<String, PathBuf>) -> Result<()> {
        for item in std::fs::read_dir(directory).context(directory.display())? {
            let path = item?.path();
            let meta = std::fs::symlink_metadata(&path).context(path.display())?;
            if meta.is_symlink() {
                return Err(invalid(format!(
                    "links in rootfs are not supported yet: {}",
                    path.display()
                )));
            }
            if meta.is_dir() {
                walk(&path, overlay, files)?;
            } else if meta.is_file() {
                let name = path
                    .strip_prefix(overlay)
                    .expect("under the overlay")
                    .to_string_lossy()
                    .into_owned();
                files.insert(name, path);
            }
        }
        Ok(())
    }
    let mut files = BTreeMap::new();
    match std::fs::symlink_metadata(overlay) {
        Err(_) => {}
        Ok(meta) if meta.is_dir() => walk(overlay, overlay, &mut files)?,
        Ok(_) => {
            return Err(invalid(format!(
                "expected a regular rootfs directory: {}",
                overlay.display()
            )))
        }
    }
    Ok(files)
}

/// The files that give a payload its USB session (network, SSH): orchard's
/// helper scripts and this computer's key for RAM payloads.
fn session_files(build: &Build) -> Result<Vec<(String, PathBuf)>> {
    let mut files = Vec::new();
    for name in SESSION_FILES {
        let found = ["boot/session", "src/orchard"]
            .iter()
            .map(|d| build.root.join(d).join(name))
            .find(|p| p.is_file());
        let Some(path) = found else {
            return Err(Error::new(
                Code::NotFound,
                format!("the data has no {name} for the USB session"),
            )
            .hint("set transport = false under [payload] in orchard.toml to build without it"));
        };
        files.push((format!("usr/libexec/orchard/{name}"), path));
    }
    files.push((AUTHORIZED.to_owned(), authorized_keys(build.cache.root())?));
    Ok(files)
}

/// The keys a payload lets in: this computer's key for RAM payloads, made
/// once in the cache and never leaving the host, and the one orchard's
/// Python tool made, while its `shell` and `exec` are in use.
fn authorized_keys(cache: &Path) -> Result<PathBuf> {
    let directory = cache.join("private/ram-ssh");
    std::fs::create_dir_all(&directory).context(directory.display())?;
    for private in [cache.join("private"), directory.clone()] {
        if std::fs::symlink_metadata(&private)
            .context(private.display())?
            .is_symlink()
        {
            return Err(invalid(format!(
                "linked private state refused: {}",
                private.display()
            )));
        }
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700))
            .context(private.display())?;
    }
    let key = directory.join("id_ed25519");
    if std::fs::symlink_metadata(&key).is_ok_and(|m| m.is_symlink()) {
        return Err(invalid("linked RAM SSH key refused"));
    }
    if !key.exists() {
        let made = std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "orchard-ram", "-f"])
            .arg(&key)
            .output()
            .map_err(|e| {
                Error::new(
                    Code::NotFound,
                    format!("ssh-keygen is needed for the USB session: {e}"),
                )
            })?;
        if !made.status.success() {
            return Err(Error::new(
                Code::Io,
                "ssh-keygen could not make this computer's RAM key",
            ));
        }
    }
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))
        .context(key.display())?;
    let mut lines = vec![read_text(&key.with_extension("pub"))?.trim().to_owned()];
    if let Some(other) = python_key().and_then(|path| std::fs::read_to_string(path).ok()) {
        if !lines.contains(&other.trim().to_owned()) {
            lines.push(other.trim().to_owned());
        }
    }
    let text = lines.join("\n") + "\n";
    let path = directory.join("authorized_keys");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(&text) {
        // Whole at once: another build may be copying it.
        let mut file = tempfile::NamedTempFile::new_in(&directory).context(directory.display())?;
        std::io::Write::write_all(&mut file, text.as_bytes()).context(path.display())?;
        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o644))
            .context(path.display())?;
        file.persist(&path)
            .map_err(|e| Error::from(e.error).context(path.display()))?;
    }
    Ok(path)
}

fn python_key() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let store = match std::env::var_os("ORCHARD_HOME") {
        Some(path) => PathBuf::from(path),
        None if cfg!(target_os = "macos") => home?.join("Library/Application Support/Orchard"),
        None => match std::env::var_os("XDG_DATA_HOME") {
            Some(data) => PathBuf::from(data).join("orchard"),
            None => home?.join(".local/share/orchard"),
        },
    };
    Some(store.join("private/ram-ssh/id_ed25519.pub"))
}

struct Payload<'a> {
    described: &'a Descriptor,
    /// Each board and its device tree; the loader picks the booted board's.
    boards: &'a BTreeMap<String, String>,
    parts: &'a components::Components,
    init: &'a Path,
    /// RAM-root destinations and the files that go there.
    files: &'a BTreeMap<String, PathBuf>,
    /// The modes of those the tools list sets; the others keep their file's.
    modes: &'a BTreeMap<String, u32>,
    hostname: &'a str,
    modules: bool,
    bootargs: &'a str,
}

/// Lays out the RAM root, has the producers pack it and assemble the image,
/// and returns the build's receipt.
fn assemble(build: &Build, output: &Path, payload: &Payload) -> Result<Value> {
    let Payload {
        described,
        boards,
        parts,
        ..
    } = payload;
    let first = boards.keys().next().expect("a payload has a board");
    let cascadia = takes_cascadia(&build.root, described, first)?;
    if described.arch == "arm" && boards.len() != 1 {
        return Err(invalid("a 32-bit RAM payload requires one selected board"));
    }
    let profile = match cascadia {
        true => Some(cascadia_profile(&build.root, first)?),
        false => None,
    };
    let arm = described.arch == "arm";
    if parts.pongo.is_none() && !arm {
        return Err(invalid("an m1n1 RAM payload requires Pongo"));
    }
    check_busybox(&parts.busybox, &described.arch)?;
    let release = read_text(&parts.kernel.join("kernel.release"))?
        .trim()
        .to_owned();
    if release.is_empty() || release.contains('/') || release.split_whitespace().count() != 1 {
        return Err(
            Error::new(Code::Format, "invalid kernel.release").context(parts.kernel.display())
        );
    }
    let kernel = parts.kernel.join(&described.image);
    let dtbs: Vec<PathBuf> = boards
        .values()
        .map(|dtb| parts.kernel.join("dtbs").join(format!("{dtb}.dtb")))
        .collect();
    if let Some(missing) = dtbs.iter().find(|path| !path.is_file()) {
        let name = missing.file_name().unwrap_or_default().to_string_lossy();
        return Err(Error::new(
            Code::NotFound,
            format!("the kernel bundle lacks {name}"),
        ));
    }
    if arm {
        check_compatible(&dtbs[0], &build.root, first)?;
    }
    let temporary = tempfile::Builder::new()
        .prefix("build-")
        .tempdir_in(output)
        .context(output.display())?;
    let work = temporary.path();
    let _staged = crate::Staged::new(work);
    let root = work.join("root");
    for name in [
        "bin", "sbin", "usr/bin", "usr/sbin", "dev", "proc", "sys", "run", "tmp", "root", "etc",
    ] {
        std::fs::create_dir_all(root.join(name)).context(root.display())?;
    }
    let place = |from: &Path, to: &Path, mode: u32| -> Result<()> {
        std::fs::copy(from, to).context(from.display())?;
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(mode)).context(to.display())
    };
    place(&parts.busybox, &root.join("bin/busybox"), 0o755)?;
    place(payload.init, &root.join("init"), 0o755)?;
    write_text(
        &root.join("etc/hostname"),
        &format!("{}\n", payload.hostname),
    )?;
    if payload.modules {
        let tree = parts.kernel.join("lib/modules").join(&release);
        if !tree.join("modules.dep").is_file() {
            return Err(Error::new(
                Code::NotFound,
                "the kernel bundle has no staged module tree for its release",
            ));
        }
        copy_tree(&tree, &root.join("lib/modules").join(&release), false)?;
    }
    for (destination, source) in payload.files {
        let plain = !destination.is_empty()
            && destination
                .split('/')
                .all(|part| !["", ".", ".."].contains(&part));
        if !plain {
            return Err(invalid(format!("invalid RAM-root path: {destination}")));
        }
        let target = root.join(destination);
        if std::fs::symlink_metadata(&target).is_ok() {
            return Err(invalid(format!("conflicting RAM-root path: {destination}")));
        }
        let parent = target.parent().expect("inside the root");
        let mut linked = parent.ancestors().take_while(|p| p.starts_with(&root));
        if linked.any(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink())) {
            return Err(invalid(format!("linked RAM-root parent: {destination}")));
        }
        std::fs::create_dir_all(parent).context(parent.display())?;
        let mode = match payload.modes.get(destination) {
            Some(mode) => *mode,
            None => {
                std::fs::metadata(source)
                    .context(source.display())?
                    .permissions()
                    .mode()
                    & 0o777
            }
        };
        place(source, &target, mode)?;
    }
    build.explain.note(format!(
        "root ({}): orchard laid out BusyBox at bin/busybox, init, etc/hostname{} and {} files (rootfs/, the static \
         tools and the session helper); any directory of that shape works",
        root.display(),
        if payload.modules { ", the kernel modules" } else { "" },
        payload.files.len()
    ));
    let initramfs = work.join("initramfs.cpio.gz");
    build.python(
        &build.producer("initramfs.py"),
        &[
            OsStr::new("--root"),
            root.as_os_str(),
            "--output".as_ref(),
            initramfs.as_os_str(),
        ],
    )?;
    let image = work.join("linux.bin");
    let assembly = Assembly {
        bootargs: payload.bootargs,
        loader: &parts.loader,
        dtbs: &dtbs,
        kernel: &kernel,
        initramfs: &initramfs,
        profile: profile.as_deref(),
        output: &image,
    };
    match arm && !cascadia {
        true => pack_armv7(build, &assembly)?,
        false => run_assembly(build, &assembly)?,
    }
    if std::fs::metadata(&image).context(image.display())?.len() > LIMIT {
        return Err(Error::new(
            Code::TooLarge,
            "the payload exceeds the Pongo uploader limit (128 MiB)",
        ));
    }
    let mut names = vec!["linux.bin"];
    if let Some(pongo) = &parts.pongo {
        std::fs::copy(pongo, work.join("pongo.bin")).context(pongo.display())?;
        names.push("pongo.bin");
    }
    let mut inputs: Vec<&Path> = vec![payload.init, &parts.busybox, &parts.loader, &kernel];
    inputs.extend(dtbs.iter().map(PathBuf::as_path));
    inputs.extend(profile.as_deref());
    inputs.extend(payload.files.values().map(PathBuf::as_path));
    let mut sources = serde_json::Map::new();
    for input in inputs {
        let path = input.canonicalize().context(input.display())?;
        sources.insert(path.to_string_lossy().into_owned(), json!(digest(&path)?));
    }
    let mut hashes = serde_json::Map::new();
    for name in &names {
        hashes.insert((*name).to_owned(), json!(digest(&work.join(name))?));
    }
    let mut receipt = json!({
        "kind": "orchard.ram-build",
        "platform": described.platform,
        "boards": boards.keys().collect::<Vec<_>>(),
        "kernel_release": release,
        "hardware_tested": false,
        // What `run` needs to add a board's firmware layer.
        "assembly": {"loader": parts.loader, "kernel": kernel, "dtbs": dtbs, "bootargs": payload.bootargs},
        "files": hashes,
        "sources": sources,
    });
    if let Some(profile) = &profile {
        receipt["loader_format"] = json!("cascadia");
        receipt["boot_method"] = json!("recovery-autogo");
        receipt["assembly"]["profile"] = json!(profile);
    }
    if arm && !cascadia {
        receipt["loader_format"] = json!("m1n1-armv7");
    }
    names.extend(["linux.bin.json", "initramfs.cpio.gz"]);
    for name in names {
        std::fs::rename(work.join(name), output.join(name)).context(output.join(name).display())?;
    }
    // `run`'s own options for this build, written down: `orchard run DIR`.
    let mut run = toml::Table::new();
    run.insert("kernel".into(), kernel.to_string_lossy().into_owned().into());
    run.insert("dtb".into(), dtbs.iter().map(|d| toml::Value::from(d.to_string_lossy().into_owned())).collect::<Vec<_>>().into());
    run.insert("initramfs".into(), "initramfs.cpio.gz".into());
    // A 32-bit board takes its command line from the device tree.
    if !payload.bootargs.is_empty() && !arm {
        run.insert("bootargs".into(), payload.bootargs.to_owned().into());
    }
    // Cascadia's loader starts the bundle on the 32-bit boards (the autogo route).
    if profile.is_some() {
        run.insert("loader".into(), parts.loader.to_string_lossy().into_owned().into());
    }
    // The 32-bit m1n1 this payload was packed behind, so `run` starts the same one.
    if arm && !cascadia {
        run.insert("m1n1".into(), parts.loader.to_string_lossy().into_owned().into());
    }
    write_text(&output.join("run.toml"), &run.to_string())?;
    Ok(receipt)
}

/// What the assembly producers are given.
pub struct Assembly<'a> {
    pub bootargs: &'a str,
    pub loader: &'a Path,
    pub dtbs: &'a [PathBuf],
    pub kernel: &'a Path,
    pub initramfs: &'a Path,
    /// A 32-bit board's Cascadia profile; its payload keeps the board
    /// tree's own boot arguments.
    pub profile: Option<&'a Path>,
    pub output: &'a Path,
}

/// Packs the payload behind m1n1's 32-bit Mach-O build, whose last segment
/// has to cover it: the packer `run` uses, which orchard has no producer for.
fn pack_armv7(build: &Build, assembly: &Assembly) -> Result<()> {
    let read = |path: &Path| std::fs::read(path).context(path.display());
    let m1n1 = read(assembly.loader)?;
    if !orchard_formats::m1n1::is_macho_arm(&m1n1) {
        return Err(invalid(
            "this board takes m1n1's 32-bit Mach-O build (m1n1-armv7.macho) as its loader",
        ));
    }
    let dtbs = assembly.dtbs.iter().map(|path| read(path)).collect::<Result<Vec<_>>>()?;
    let dtbs: Vec<&[u8]> = dtbs.iter().map(Vec::as_slice).collect();
    let image = orchard_formats::m1n1::pack(
        &m1n1,
        &orchard_formats::m1n1::Payload {
            logo: None,
            // The board tree's own, which name the USB console.
            bootargs: None,
            dtbs: &dtbs,
            kernel: &read(assembly.kernel)?,
            initramfs: Some(&read(assembly.initramfs)?),
        },
    )
    .map_err(|e| Error::new(Code::Format, e.to_string()))?;
    std::fs::write(assembly.output, &image).context(assembly.output.display())?;
    let described = json!({"schema": 1, "architecture": "arm", "loader_format": "m1n1-armv7", "bytes": image.len()});
    let receipt = assembly.output.with_extension("bin.json");
    write_text(&receipt, &pretty(&described))?;
    build.explain.note(format!(
        "{}: orchard packed the device tree, kernel and RAM disk behind {} itself",
        assembly.output.display(),
        assembly.loader.display()
    ));
    Ok(())
}

/// Has orchard's producer assemble the image: m1n1's payload format, or
/// Cascadia's for a board with a profile.
pub fn run_assembly(build: &Build, assembly: &Assembly) -> Result<()> {
    if assembly.bootargs.contains(['\n', '\r']) {
        return Err(invalid("boot arguments are one line"));
    }
    let mut args: Vec<&OsStr> = Vec::new();
    let elf = assembly.loader.with_extension("elf");
    let script = match assembly.profile {
        Some(profile) => {
            args.extend([
                "--profile".as_ref(),
                profile.as_os_str(),
                "--loader".as_ref(),
                assembly.loader.as_os_str(),
            ]);
            if elf.is_file() {
                args.extend(["--loader-elf".as_ref(), elf.as_os_str()]);
            }
            args.extend(["--dtb".as_ref(), assembly.dtbs[0].as_os_str()]);
            "cascadia.py"
        }
        None => {
            args.extend([
                "--bootargs".as_ref(),
                assembly.bootargs.as_ref(),
                "--loader".as_ref(),
                assembly.loader.as_os_str(),
            ]);
            for dtb in assembly.dtbs {
                args.extend(["--dtb".as_ref(), dtb.as_os_str()]);
            }
            "assemble.py"
        }
    };
    args.extend([
        "--kernel".as_ref(),
        assembly.kernel.as_os_str(),
        "--initramfs".as_ref(),
        assembly.initramfs.as_os_str(),
        "--output".as_ref(),
        assembly.output.as_os_str(),
    ]);
    build.python(&build.producer(script), &args)
}

/// BusyBox has to be a static executable of the payload's architecture: a
/// RAM root has no loader or libraries for it.
pub fn check_busybox(path: &Path, architecture: &str) -> Result<()> {
    let data = std::fs::read(path).context(path.display())?;
    let wrong = |what: &str| Error::new(Code::Format, what.to_owned()).context(path.display());
    let u16_at = |at: usize| {
        data.get(at..at + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    let u32_at = |at: usize| {
        data.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("four bytes")))
    };
    let u64_at = |at: usize| {
        data.get(at..at + 8)
            .map(|b| u64::from_le_bytes(b.try_into().expect("eight bytes")))
    };
    let (wide, machine, what) = match architecture {
        "arm" => (
            false,
            40,
            "BusyBox must be static ARM EABI5 hard-float ELF32",
        ),
        _ => (true, 183, "BusyBox must be little-endian AArch64 ELF64"),
    };
    let class = if wide { 2 } else { 1 };
    if data.len() < 64
        || data[..4] != *b"\x7fELF"
        || data[4] != class
        || data[5] != 1
        || u16_at(18) != Some(machine)
    {
        return Err(wrong(what));
    }
    if !wide {
        let flags = u32_at(36).unwrap_or(0);
        if flags >> 24 != 5 || flags & 0x400 == 0 || flags & 0x200 != 0 {
            return Err(wrong(what));
        }
    }
    let (offset, size, count) = match wide {
        true => (
            u64_at(32).unwrap_or(0),
            u16_at(54).unwrap_or(0),
            u16_at(56).unwrap_or(0),
        ),
        false => (
            u64::from(u32_at(28).unwrap_or(0)),
            u16_at(42).unwrap_or(0),
            u16_at(44).unwrap_or(0),
        ),
    };
    let minimum = if wide { 56 } else { 32 };
    let end = offset.saturating_add(u64::from(size) * u64::from(count));
    if size < minimum || end > data.len() as u64 {
        return Err(wrong("malformed BusyBox ELF program headers"));
    }
    // PT_DYNAMIC (2) or PT_INTERP (3) means it needs a dynamic loader.
    let dynamic = (0..count).any(|i| {
        matches!(
            u32_at(offset as usize + usize::from(i) * usize::from(size)),
            Some(2 | 3)
        )
    });
    if dynamic {
        return Err(wrong(
            "BusyBox must be static (no DYNAMIC or INTERP segment)",
        ));
    }
    Ok(())
}

/// Binds a board's Cascadia profile to the device tree before assembly: the
/// tree has to name the board.
fn check_compatible(dtb: &Path, root: &Path, board: &str) -> Result<()> {
    let path = root.join("devices").join(board).join("device.toml");
    let file: toml::Table = toml::from_str(&read_text(&path)?)
        .map_err(|e| Error::new(Code::Format, e.message().to_owned()).context(path.display()))?;
    let expected: Vec<&str> = file
        .get("device")
        .and_then(|d| d.get("dt_compatible"))
        .and_then(toml::Value::as_array)
        .map(|names| names.iter().filter_map(toml::Value::as_str).collect())
        .unwrap_or_default();
    let tree = orchard_formats::fdt::Tree::read(&std::fs::read(dtb).context(dtb.display())?)
        .context(dtb.display())?;
    let compatible = tree
        .root
        .properties
        .iter()
        .find(|(name, _)| name == "compatible")
        .map(|(_, value)| value.as_slice());
    let Some(value) = compatible.filter(|v| v.ends_with(&[0])) else {
        return Err(Error::new(
            Code::Format,
            "the board's device tree has no complete compatible list",
        ));
    };
    let named = value[..value.len() - 1]
        .split(|&b| b == 0)
        .any(|name| expected.iter().any(|e| e.as_bytes() == name));
    if !named {
        return Err(invalid(
            "the device tree's compatible differs from the selected board",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 32-bit board's payload is for the loader its default boot route
    /// ends in, whatever Cascadia profile it has; the 64-bit platforms never
    /// take Cascadia's.
    #[test]
    fn the_boot_route_decides_the_loader() {
        let data = crate::platform::tests::data();
        let root = data.path();
        let write = |path: &str, text: &str| std::fs::write(root.join(path), text).unwrap();
        std::fs::create_dir_all(root.join("chips")).unwrap();
        write("chips/s5l8950x.toml", "cpid = 0x8950\nname = \"A6\"\nsoc = \"s5l8950x\"\n");
        write("devices/cc3/cascadia.toml", "");
        let routes = |first: &str, second: &str| {
            format!(
                "schema = 1\n[boot.{first}]\nends = \"{first}\"\nfits = [{{ chips = [\"s5l8950x\"] }}]\nsource = \"s\"\n\
                 [boot.{second}]\nends = \"{second}\"\nnamed = true\nfits = [{{ chips = [\"s5l8950x\"] }}]\nsource = \"s\"\n"
            )
        };
        let small = crate::platform::descriptor(root, "cc3").unwrap();
        // Older data: the board's Cascadia profile decides.
        assert!(takes_cascadia(root, &small, "cc3").unwrap());
        write("routes.toml", &routes("m1n1", "cascadia"));
        assert!(!takes_cascadia(root, &small, "cc3").unwrap());
        write("routes.toml", &routes("cascadia", "m1n1"));
        assert!(takes_cascadia(root, &small, "cc3").unwrap());
        let wide = crate::platform::descriptor(root, "aa1").unwrap();
        assert!(!takes_cascadia(root, &wide, "aa1").unwrap());
    }

    /// A minimal ELF64 header with one program header of `kind`.
    fn elf64(machine: u16, kind: u32) -> Vec<u8> {
        let mut data = vec![0u8; 64 + 56];
        data[..6].copy_from_slice(b"\x7fELF\x02\x01");
        data[18..20].copy_from_slice(&machine.to_le_bytes());
        data[32..40].copy_from_slice(&64u64.to_le_bytes());
        data[54..56].copy_from_slice(&56u16.to_le_bytes());
        data[56..58].copy_from_slice(&1u16.to_le_bytes());
        data[64..68].copy_from_slice(&kind.to_le_bytes());
        data
    }

    fn elf32(flags: u32, kind: u32) -> Vec<u8> {
        let mut data = vec![0u8; 64 + 32];
        data[..6].copy_from_slice(b"\x7fELF\x01\x01");
        data[18..20].copy_from_slice(&40u16.to_le_bytes());
        data[28..32].copy_from_slice(&52u32.to_le_bytes());
        data[36..40].copy_from_slice(&flags.to_le_bytes());
        data[42..44].copy_from_slice(&32u16.to_le_bytes());
        data[44..46].copy_from_slice(&1u16.to_le_bytes());
        data[52..56].copy_from_slice(&kind.to_le_bytes());
        data
    }

    #[test]
    fn busybox_has_to_be_static_and_of_the_architecture() {
        let dir = tempfile::tempdir().unwrap();
        let check = |data: Vec<u8>, architecture: &str| {
            let path = dir.path().join("busybox");
            std::fs::write(&path, data).unwrap();
            check_busybox(&path, architecture).map_err(|e| e.message)
        };
        assert!(check(elf64(183, 1), "arm64").is_ok());
        assert!(check(elf64(183, 3), "arm64")
            .unwrap_err()
            .contains("must be static"));
        assert!(check(elf64(62, 1), "arm64")
            .unwrap_err()
            .contains("AArch64"));
        assert!(check(b"#!/bin/sh\n".to_vec(), "arm64")
            .unwrap_err()
            .contains("AArch64"));
        let hard_float = 5 << 24 | 0x400;
        assert!(check(elf32(hard_float, 1), "arm").is_ok());
        assert!(check(elf32(5 << 24 | 0x200, 1), "arm")
            .unwrap_err()
            .contains("hard-float"));
        assert!(check(elf32(hard_float, 2), "arm")
            .unwrap_err()
            .contains("must be static"));
        assert!(check(elf64(183, 1), "arm").unwrap_err().contains("ELF32"));
    }

    #[test]
    fn an_overlay_is_regular_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let overlay = dir.path().join("rootfs");
        assert!(overlay_files(&overlay).unwrap().is_empty());
        std::fs::create_dir_all(overlay.join("etc/a")).unwrap();
        std::fs::write(overlay.join("etc/a/b"), "b").unwrap();
        std::fs::write(overlay.join("top"), "t").unwrap();
        let files = overlay_files(&overlay).unwrap();
        assert_eq!(files.keys().collect::<Vec<_>>(), ["etc/a/b", "top"]);
        std::os::unix::fs::symlink("top", overlay.join("link")).unwrap();
        assert!(overlay_files(&overlay)
            .unwrap_err()
            .message
            .contains("links in rootfs"));
    }

    #[test]
    fn a_payload_carries_the_tools_its_project_names() {
        let tool = |name: &str| components::RamTool {
            name: name.to_owned(),
            path: format!("usr/sbin/{name}"),
            mode: 0o755,
        };
        let listed = || ["dropbear", "dropbearkey", "iw", "sfdisk"].map(tool).to_vec();
        let file = Path::new("p/orchard.toml");
        let settings = |transport, tools: Option<&[&str]>| project::Payload {
            transport,
            tools: tools.map(|t| t.iter().map(|n| (*n).to_owned()).collect()),
            ..project::Payload::default()
        };
        let names = |chosen: Vec<components::RamTool>| -> Vec<String> {
            chosen.into_iter().map(|t| t.name).collect()
        };
        // Without tools, every tool of orchard's list.
        let all = chosen_tools(listed(), &settings(true, None), file).unwrap();
        assert_eq!(names(all), ["dropbear", "dropbearkey", "iw", "sfdisk"]);
        // With it, exactly those, in its order; none at all is fine too.
        let some = settings(true, Some(&["iw", "dropbearkey", "dropbear"]));
        let some = chosen_tools(listed(), &some, file).unwrap();
        assert_eq!(names(some), ["iw", "dropbearkey", "dropbear"]);
        assert!(chosen_tools(listed(), &settings(false, Some(&[])), file)
            .unwrap()
            .is_empty());
        // A name orchard's list lacks names the list and what it has.
        let unknown = settings(false, Some(&["iw", "kexec"]));
        let error = chosen_tools(listed(), &unknown, file).unwrap_err();
        for part in [
            "p/orchard.toml",
            "tools names kexec",
            "ram-tools.toml",
            "dropbear, dropbearkey, iw, sfdisk",
        ] {
            assert!(error.message.contains(part), "{part}: {}", error.message);
        }
        // The USB session's SSH server comes with it.
        let error = chosen_tools(listed(), &settings(true, Some(&["iw"])), file).unwrap_err();
        assert!(
            error.message.contains("needs dropbear and dropbearkey"),
            "{}",
            error.message
        );
    }

    #[test]
    fn this_computers_ram_key_is_made_once_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let first = authorized_keys(dir.path()).unwrap();
        let text = std::fs::read_to_string(&first).unwrap();
        assert!(
            text.starts_with("ssh-ed25519 ") && text.contains("orchard-ram"),
            "{text}"
        );
        let key = dir.path().join("private/ram-ssh/id_ed25519");
        assert_eq!(
            std::fs::metadata(&key).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(dir.path().join("private"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let private = std::fs::read(&key).unwrap();
        authorized_keys(dir.path()).unwrap();
        assert_eq!(std::fs::read(&key).unwrap(), private);
    }

    /// The assembly producers and the tools recipe, reduced: the initramfs
    /// is a listing of the root, the image the names of what went in.
    fn producers(root: &Path) {
        let script = |path: &str, text: &str| {
            std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            std::fs::write(root.join(path), text).unwrap();
            std::fs::set_permissions(root.join(path), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        };
        script(
            "producers/initramfs.py",
            r#"import pathlib, sys
args = sys.argv[1:]
root, output = pathlib.Path(args[args.index('--root') + 1]), pathlib.Path(args[args.index('--output') + 1])
lines = ['%s %o' % (p.relative_to(root).as_posix(), p.stat().st_mode & 0o777) for p in sorted(root.rglob('*')) if p.is_file()]
output.write_text('\n'.join(lines) + '\n')
"#,
        );
        script(
            "producers/assemble.py",
            r#"import pathlib, sys
args = sys.argv[1:]
output = pathlib.Path(args[args.index('--output') + 1])
named = [pathlib.Path(args[i + 1]).name for i, a in enumerate(args) if a in ('--loader', '--dtb', '--kernel', '--initramfs')]
output.write_text(args[args.index('--bootargs') + 1] + '\n' + '\n'.join(named) + '\n')
pathlib.Path(str(output) + '.json').write_text('{}\n')
"#,
        );
        script(
            "boot/initramfs/recovery/build-tools",
            r#"#!/bin/sh
set -eu
mkdir -p "$OMA_RECOVERY_TOOLS_WORK/bin"
"$ORCHARD_PYTHON" - "$OMA_RECOVERY_TOOLS_WORK/bin" <<'PY'
import pathlib, struct, sys
elf = bytearray(120)
elf[:6] = b'\x7fELF\x02\x01'
struct.pack_into('<H', elf, 18, 183)
struct.pack_into('<Q', elf, 32, 64)
struct.pack_into('<HH', elf, 54, 56, 1)
struct.pack_into('<I', elf, 64, 1)
for name in ('busybox', 'dropbear', 'dropbearkey', 'wpa_supplicant', 'wpa_cli', 'iw', 'orchard-write',
             'orchard-install-usb', 'resize2fs', 'tune2fs', 'sfdisk', 'orchard-warm-restart', 'orchard-new'):
    (pathlib.Path(sys.argv[1]) / name).write_bytes(bytes(elf) + name.encode())
# orchard's RAM tools list: what a payload carries is what it names.
(pathlib.Path(sys.argv[1]) / 'ram-tools.toml').write_text('''schema = 1
[tools.dropbear]
path = "usr/sbin/dropbear"
mode = 0o755
[tools.wpa_cli]
path = "usr/bin/wpa_cli"
mode = 0o755
[tools.sfdisk]
path = "usr/sbin/sfdisk"
mode = 0o755
[tools.orchard-warm-restart]
path = "usr/sbin/orchard-warm-restart"
mode = 0o755
[tools.orchard-new]
path = "usr/libexec/orchard/orchard-new"
mode = 0o700
''')
PY
"#,
        );
        script("boot/initramfs/recovery/check-tools.py", "");
    }

    #[test]
    fn a_payload_is_built_from_a_project_for_every_board_of_its_platform() {
        let Some(fixture) = crate::kernel::tests::fixture() else {
            return;
        };
        std::env::set_var("ORCHARD_PUBLISHED", "off");
        producers(&fixture.root);
        let say = |_: &str| {};
        let build = Build::new(&fixture.root, &fixture.store, &say).unwrap();
        let project = tempfile::tempdir().unwrap();
        let directory = project.path().join("my payload");
        std::fs::create_dir_all(directory.join("rootfs/etc")).unwrap();
        std::fs::write(directory.join("init"), "#!/bin/sh\n").unwrap();
        std::fs::write(directory.join("rootfs/etc/motd"), "hello\n").unwrap();
        std::fs::write(
            directory.join("orchard.toml"),
            "name = \"p\"\n[payload]\ntransport = false\nmodules = true\n",
        )
        .unwrap();
        for name in ["pongo.bin", "m1n1.bin"] {
            std::fs::write(project.path().join(name), name).unwrap();
        }
        let given = Given {
            pongo: Some(project.path().join("pongo.bin")),
            loader: Some(project.path().join("m1n1.bin")),
            ..Given::default()
        };
        let choice = Choice {
            device: Some("bb2"),
            ..Choice::default()
        };
        let built = build_directory(&build, &directory, &choice, &given).unwrap();
        assert_eq!(
            (built.platform.as_str(), built.kernel_release.as_str()),
            ("wide", "6.0-test")
        );
        assert_eq!(built.boards, ["aa1", "bb2"]);

        // The image is for every board of the platform; the root is the
        // project's files, the static tools and the kernel's modules.
        let out = directory.canonicalize().unwrap().join("out/wide");
        let image = std::fs::read_to_string(out.join("linux.bin")).unwrap();
        assert_eq!(
            image,
            "console=tty0 loglevel=7 rdinit=/init\nm1n1.bin\nt32784-aa1.dtb\nt32789-bb2.dtb\nImage.gz\ninitramfs.cpio.gz\n"
        );
        let listing = std::fs::read_to_string(out.join("initramfs.cpio.gz")).unwrap();
        for line in [
            "bin/busybox 755",
            "init 755",
            "etc/hostname 644",
            "etc/motd 644",
            "usr/sbin/dropbear 755",
            "usr/bin/wpa_cli 755",
            "usr/sbin/sfdisk 755",
            "usr/sbin/orchard-warm-restart 755",
            "usr/libexec/orchard/orchard-new 700",
            "lib/modules/6.0-test/kernel/drivers/in-tree.ko 644",
        ] {
            assert!(
                listing.lines().any(|l| l == line),
                "{line} not in:\n{listing}"
            );
        }
        assert!(!listing.contains("usb-session"), "{listing}");
        // Only what the RAM tools list names: not iw, though the tools have it.
        assert!(!listing.contains("usr/sbin/iw "), "{listing}");
        assert_eq!(
            std::fs::read_to_string(out.join("pongo.bin")).unwrap(),
            "pongo.bin"
        );

        // The receipt pins the image and everything it was made from.
        let receipt: Value =
            serde_json::from_str(&std::fs::read_to_string(out.join("build.json")).unwrap())
                .unwrap();
        assert_eq!(receipt["kind"], "orchard.ram-build");
        assert_eq!(receipt["boards"], json!(["aa1", "bb2"]));
        assert_eq!(
            receipt["files"]["linux.bin"],
            digest(&out.join("linux.bin")).unwrap()
        );
        assert_eq!(receipt["assembly"]["dtbs"].as_array().unwrap().len(), 2);
        assert!(receipt["sources"]
            .as_object()
            .unwrap()
            .keys()
            .any(|k| k.ends_with("rootfs/etc/motd")));
        assert_eq!(
            receipt["overlay"]["sha256"],
            recipes::key(&directory, &["rootfs"], &[]).unwrap()
        );

        // The kernel's board layer is the chosen board's, not the first's.
        let names: Vec<String> = build.cache.entries().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["kernel-base-wide", "kernel-bb2", "recovery-tools"]);

        // What ran is written beside the image, as plain commands.
        let commands = std::fs::read_to_string(&built.commands).unwrap();
        for part in [
            "kernel/build bb2 --resume",
            "build-tools --arch arm64",
            "producers/initramfs.py --root '",
            "my payload/out/wide/",
        ] {
            assert!(commands.contains(part), "{part} not in:\n{commands}");
        }

        // Again: nothing is compiled, and the script still says how the
        // reused entries were made.
        crate::kernel::tests::ran(&fixture.root);
        let again = Build::new(&fixture.root, &fixture.store, &say).unwrap();
        build_directory(&again, &directory, &choice, &given).unwrap();
        assert!(crate::kernel::tests::ran(&fixture.root).is_empty());
        let commands = std::fs::read_to_string(&built.commands).unwrap();
        assert!(
            commands.contains("reused from the cache")
                && commands.contains("kernel/build bb2 --resume"),
            "{commands}"
        );

        // A project that names its tools gets exactly those, from the
        // cached tools; its own rootfs/ file still wins over a listed path.
        std::fs::create_dir_all(directory.join("rootfs/usr/bin")).unwrap();
        std::fs::write(directory.join("rootfs/usr/bin/wpa_cli"), "mine\n").unwrap();
        std::fs::write(
            directory.join("orchard.toml"),
            "name = \"p\"\n[payload]\ntransport = false\ntools = [\"wpa_cli\", \"orchard-new\"]\n",
        )
        .unwrap();
        build_directory(&again, &directory, &choice, &given).unwrap();
        let listing = std::fs::read_to_string(out.join("initramfs.cpio.gz")).unwrap();
        for line in ["usr/libexec/orchard/orchard-new 700", "usr/bin/wpa_cli 644"] {
            assert!(listing.lines().any(|l| l == line), "{line} not in:\n{listing}");
        }
        for left_out in [
            "usr/sbin/dropbear ",
            "usr/sbin/sfdisk ",
            "usr/sbin/orchard-warm-restart ",
        ] {
            assert!(!listing.contains(left_out), "{left_out} in:\n{listing}");
        }

        // A project of another kind, or without init, is refused.
        std::fs::remove_file(directory.join("init")).unwrap();
        assert!(build_directory(&again, &directory, &choice, &given)
            .unwrap_err()
            .message
            .contains("missing device startup script"));
    }
}
