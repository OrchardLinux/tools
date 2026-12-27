//! `orchard kernel`: a development kernel beside an installed system's own,
//! over SSH as the user its install let this computer sign in as, with sudo.
//! The device side is `dev-kernel.sh` (its header says how the entry stays
//! out of the system's own kernel updates and never becomes the default);
//! `orchard launch --entry dev-TOKEN-RELEASE` starts it.
use crate::args::{Global, ReachArgs};
use crate::output::{Output, Report};
use orchard_cache::{Code, Context, Error, Result};
use serde::Serialize;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// The device side, run as root.
const SCRIPT: &str = include_str!("dev-kernel.sh");
/// The device side of `orchard kernel update`, run as root.
const UPDATE: &str = include_str!("update-kernel.sh");

/// What `orchard kernel add` puts on the system.
pub struct Add<'a> {
    /// The kernel image (a 32-bit zImage or an arm64 Image).
    pub kernel: &'a Path,
    /// Its modules, as `make modules_install` leaves them:
    /// `…/lib/modules/RELEASE`, whose name is the kernel's release.
    pub modules: &'a Path,
    /// An initrd made for this kernel; without one, `add` makes it from the
    /// system's own ([`matching_initrd`]).
    pub initrd: Option<&'a Path>,
    /// A device tree instead of the system's own entry's.
    pub dtb: Option<&'a Path>,
    /// Kernel arguments after the system's own.
    pub options: Option<&'a str>,
}

#[derive(Serialize)]
struct Added {
    entry: String,
    release: String,
}

impl Report for Added {
    fn human(&self) -> Vec<u8> {
        format!("Added {}. Start it with: orchard launch --entry {}\n", self.entry, self.entry).into_bytes()
    }
}

#[derive(Serialize)]
struct Updated {
    release: String,
}

impl Report for Updated {
    fn human(&self) -> Vec<u8> {
        format!("{} is the system's kernel now. Restart the device to start it.\n", self.release).into_bytes()
    }
}

#[derive(Serialize)]
struct Removed {
    release: String,
}

impl Report for Removed {
    fn human(&self) -> Vec<u8> {
        format!("Removed the development kernel {}\n", self.release).into_bytes()
    }
}

#[derive(Serialize)]
struct Listed {
    entries: Vec<Entry>,
}

#[derive(Serialize)]
struct Entry {
    entry: String,
    release: String,
}

impl Report for Listed {
    fn human(&self) -> Vec<u8> {
        if self.entries.is_empty() {
            return b"No development kernels\n".to_vec();
        }
        self.entries.iter().map(|e| format!("{}  {}\n", e.entry, e.release)).collect::<String>().into_bytes()
    }
}

/// A kernel release as a directory name and an entry id can carry it.
fn valid_release(release: &str) -> bool {
    !release.is_empty() && !release.starts_with('.') && release.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

/// The release a modules directory is for: its name.
fn release_of(modules: &Path) -> Result<String> {
    let release = modules.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
    if !valid_release(&release) {
        return Err(Error::new(Code::InvalidInput, format!("{}: the modules directory is named after the kernel release (lib/modules/RELEASE)", modules.display())));
    }
    if !modules.join("modules.order").is_file() && !modules.join("modules.dep").is_file() {
        return Err(Error::new(Code::InvalidInput, format!("{}: no modules.order or modules.dep; give the directory make modules_install made", modules.display())));
    }
    Ok(release)
}

/// Why `add` can't make the kernel's initrd itself, and what to do instead.
fn no_initrd(release: &str, why: impl std::fmt::Display) -> Error {
    Error::new(Code::Unsupported, format!("can't make an initrd for {release}: {why}"))
        .hint(format!("give one made for {release} with --initrd FILE"))
}

/// The name a module goes by in modules.dep and the initrd's lists:
/// `kernel/drivers/nvme/host/nvme-apple.ko.zst` and `nvme_apple` are both
/// nvme-apple.
fn module_name(path: &str) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.split(".ko").next().unwrap_or(file).replace('_', "-")
}

/// orchard's initrd for the development kernel `release`, made from
/// `template`, the initrd of one of the system's own kernels: its BusyBox,
/// init and settings as they are, with the modules it loads (its storage
/// modules for the root, and the USB gadget's) taken from `modules` instead,
/// with their dependencies, as orchard's platform layer makes it
/// (producers/platform_layer.py, initrd). The system's own initrd holds only
/// its own kernel's modules: a kernel of another release could not load its
/// root's driver from it and would wait for the root for ever
/// (OrchardLinux/orchard#914).
pub fn matching_initrd(template: &[u8], modules: &Path, release: &str) -> Result<Vec<u8>> {
    use orchard_formats::cpio;
    let entries = cpio::read(template).map_err(|e| no_initrd(release, format!("the system's initrd: {e}")))?;
    let text = |path: &str| entries.iter().find(|e| e.path == path).map(|e| String::from_utf8_lossy(&e.data).into_owned());
    let Some(storage) = text("etc/orchard/modules") else {
        return Err(no_initrd(release, "the system's initrd is not orchard's (it has no etc/orchard/modules)"));
    };
    let usb = text("etc/orchard/usb-modules").unwrap_or_default();
    let dep = std::fs::read_to_string(modules.join("modules.dep"))
        .map_err(|_| no_initrd(release, format!("{} has no modules.dep (run depmod, or make modules_install)", modules.display())))?;
    let mut depends = std::collections::BTreeMap::new();
    for line in dep.lines() {
        if let Some((name, needs)) = line.split_once(':') {
            depends.insert(name.trim().to_owned(), needs.split_whitespace().map(str::to_owned).collect::<Vec<_>>());
        }
    }
    let by_name: std::collections::BTreeMap<String, &String> = depends.keys().map(|path| (module_name(path), path)).collect();
    let builtin: std::collections::BTreeSet<String> =
        std::fs::read_to_string(modules.join("modules.builtin")).unwrap_or_default().lines().map(module_name).collect();

    // Its storage modules: each a module of this kernel, or built in (then
    // there is nothing to load); without it the root never comes up.
    let mut loaded = Vec::new();
    for name in storage.split_whitespace() {
        if by_name.contains_key(&module_name(name)) {
            loaded.push(name);
        } else if !builtin.contains(&module_name(name)) {
            return Err(no_initrd(release, format!("the system's root needs {name}, which this kernel has neither as a module nor built in")));
        }
    }
    // The USB gadget's, where this kernel has them as modules, as the
    // platform layer takes them.
    let usb: Vec<&str> = usb.split_whitespace().filter(|name| by_name.contains_key(&module_name(name))).collect();
    let mut wanted = std::collections::BTreeSet::new();
    let mut pending: Vec<&String> = loaded.iter().chain(&usb).map(|name| by_name[&module_name(name)]).collect();
    while let Some(path) = pending.pop() {
        if wanted.insert(path.clone()) {
            for need in depends.get(path).into_iter().flatten() {
                match depends.get_key_value(need) {
                    Some((key, _)) => pending.push(key),
                    None => return Err(no_initrd(release, format!("{path} needs {need}, which modules.dep does not list"))),
                }
            }
        }
    }

    // The system's initrd without its modules and module lists, then this
    // kernel's.
    let mut nodes = Vec::new();
    for entry in &entries {
        let path = entry.path.as_str();
        if path.starts_with("lib/modules/") || path == "etc/orchard/modules" || path == "etc/orchard/usb-modules" {
            continue;
        }
        match entry.mode & 0o170000 {
            0o040000 => nodes.push(cpio::Node::Directory { path, mode: entry.mode }),
            0o100000 => nodes.push(cpio::Node::File { path, mode: entry.mode, data: &entry.data }),
            _ => return Err(no_initrd(release, format!("the system's initrd has {path}, which is neither a file nor a directory"))),
        }
    }
    let base = format!("lib/modules/{release}");
    let mut files = Vec::new();
    let mut dependency_lines = String::new();
    for path in &wanted {
        if path.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
            return Err(no_initrd(release, format!("modules.dep names {path}")));
        }
        let data = std::fs::read(modules.join(path)).map_err(|e| no_initrd(release, format!("{}: {e}", modules.join(path).display())))?;
        files.push((format!("{base}/{path}"), data));
        dependency_lines.push_str(format!("{path}: {}", depends[path].join(" ")).trim_end());
        dependency_lines.push('\n');
    }
    files.push((format!("{base}/modules.dep"), dependency_lines.into_bytes()));
    files.push(("etc/orchard/modules".to_owned(), loaded.iter().map(|n| format!("{n}\n")).collect::<String>().into_bytes()));
    if !usb.is_empty() {
        files.push(("etc/orchard/usb-modules".to_owned(), usb.iter().map(|n| format!("{n}\n")).collect::<String>().into_bytes()));
    }
    nodes.push(cpio::Node::Directory { path: &base, mode: 0o755 });
    nodes.extend(files.iter().map(|(path, data)| cpio::Node::File { path, mode: 0o644, data }));
    let archive = cpio::write_nodes(&nodes).map_err(|e| no_initrd(release, e))?;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&archive).context("gzip")?;
    Ok(encoder.finish().context("gzip")?)
}

/// The device user's password for sudo, from `--password-file FILE` (`-`:
/// the first line of stdin), never from the command line itself.
pub fn password(path: &Path) -> Result<String> {
    let text = if path.as_os_str() == "-" {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::stdin().lock(), &mut line).context("stdin")?;
        line
    } else {
        std::fs::read_to_string(path).context(path.display())?
    };
    Ok(text.lines().next().unwrap_or_default().to_owned())
}

/// How sudo runs `line` as root: reading the password from stdin when one
/// was given (no prompt), asking at a terminal, and never waiting for one
/// without either.
fn sudo_line(sudo: &str, password: bool, tty: bool, line: &str) -> String {
    match (password, tty) {
        (true, _) => format!("{sudo} -S -p '' {line}"),
        (false, true) => format!("{sudo} {line}"),
        (false, false) => format!("{sudo} -n {line}"),
    }
}

/// Why the change did not go through: what sudo and the script said.
fn refused(stderr: &str, password: bool) -> Error {
    let said = stderr.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("; ");
    let said = if said.is_empty() { "no reason given".to_owned() } else { said };
    let error = Error::new(Code::Refused, format!("the change on the system did not go through: {said}"));
    let sudo_wants_password = ["password is required", "a terminal is required", "no password was provided", "incorrect password", "Sorry, try again"].iter().any(|s| stderr.contains(s));
    match (sudo_wants_password, password) {
        (true, false) => error.hint("sudo needs the device user's password: run it at a terminal, or give it with --password-file FILE (- for stdin)"),
        (true, true) => error.hint("sudo turned down the password from --password-file"),
        _ => error,
    }
}

/// The installed system, reached over SSH.
struct System {
    argv: Vec<std::ffi::OsString>,
    /// The device user's password for sudo, if given.
    password: Option<String>,
    /// The sudo to run (a stand-in in the tests).
    sudo: String,
}

impl System {
    fn reach(global: &Global, reach: &ReachArgs, password: Option<String>) -> Result<System> {
        let cache = orchard_cache::store::Store::open(global.cache.as_deref())?.dir().to_owned();
        let reach = orchard_remote::Reach { user: reach.user.clone(), host: reach.host.clone(), ram: false, device: global.selector(None) };
        Ok(System { argv: orchard_remote::connect(&cache, &reach)?, password, sudo: "sudo".to_owned() })
    }

    fn ssh(&self, tty: bool, line: &str) -> Command {
        let (address, options) = self.argv.split_last().expect("ssh and its address");
        let mut ssh = Command::new(&options[0]);
        ssh.args(&options[1..]);
        if tty {
            ssh.arg("-t");
        }
        ssh.arg(address).arg(format!("export PATH=/usr/sbin:/usr/bin:/sbin:/bin; {line}"));
        ssh
    }

    /// Runs `line`; its output.
    fn output(&self, line: &str) -> Result<String> {
        let out = self.ssh(false, line).stdin(Stdio::null()).output().context("ssh")?;
        if !out.status.success() {
            return Err(Error::new(Code::Refused, format!("{line}: {}", String::from_utf8_lossy(&out.stderr).trim())));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    /// The file at `path` on the system, as it is.
    fn read(&self, path: &str) -> Result<Vec<u8>> {
        let out = self.ssh(false, &format!("cat '{path}'")).stdin(Stdio::null()).output().context("ssh")?;
        if !out.status.success() {
            return Err(Error::new(Code::Refused, format!("reading {path} on the system failed: {}", String::from_utf8_lossy(&out.stderr).trim())));
        }
        Ok(out.stdout)
    }

    /// Writes `data` to `path` on the system.
    fn write(&self, path: &str, data: &[u8]) -> Result<()> {
        let mut child = self.ssh(false, &format!("cat > '{path}'")).stdin(Stdio::piped()).spawn().context("ssh")?;
        child.stdin.take().expect("piped").write_all(data).context("ssh")?;
        match child.wait().context("ssh")?.success() {
            true => Ok(()),
            false => Err(Error::new(Code::Refused, format!("writing {path} on the system failed"))),
        }
    }

    /// The directory `dir` (its parent, then its name) into `to` on the system.
    fn copy_dir(&self, dir: &Path, to: &str) -> Result<()> {
        let parent = dir.parent().unwrap_or(Path::new("."));
        let name = dir.file_name().expect("a named directory");
        let mut tar = Command::new("tar")
            .env("COPYFILE_DISABLE", "1")
            .arg("-C")
            .arg(parent)
            .arg("-cf")
            .arg("-")
            .arg(name)
            .stdout(Stdio::piped())
            .spawn()
            .context("tar")?;
        let ok = self.ssh(false, &format!("mkdir -p '{to}' && tar -C '{to}' -xf - --no-same-owner")).stdin(tar.stdout.take().expect("piped")).status().context("ssh")?.success();
        let packed = tar.wait().context("tar")?.success();
        match ok && packed {
            true => Ok(()),
            false => Err(Error::new(Code::Refused, format!("copying {} to the system failed", dir.display()))),
        }
    }

    /// dev-kernel.sh with `args` as root; its output. sudo takes the
    /// password given (--password-file) on stdin, or asks at a terminal (the
    /// script's lines and reasons then show there), and must not need one
    /// otherwise: then sudo's and the script's reasons come back in the
    /// error, which --json carries too. `ask`: whether a terminal may be
    /// used for all of it (not when its output is needed).
    fn as_root(&self, global: &Global, script_at: &str, args: &str, ask: bool) -> Result<String> {
        let tty = ask && !global.json && std::io::IsTerminal::is_terminal(&std::io::stdin()) && std::io::IsTerminal::is_terminal(&std::io::stderr());
        let line = sudo_line(&self.sudo, self.password.is_some(), tty, &format!("sh '{script_at}' {args}"));
        if tty && self.password.is_none() {
            let status = self.ssh(true, &line).status().context("ssh")?;
            return match status.code() {
                Some(0) => Ok(String::new()),
                _ => Err(Error::new(Code::Refused, "the change on the system did not go through (its reason is above)")),
            };
        }
        let mut child = self.ssh(false, &line).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("ssh")?;
        let mut stdin = child.stdin.take().expect("piped");
        if let Some(password) = &self.password {
            // sudo may not read it (a cached sign-in); that's fine.
            let _ = stdin.write_all(format!("{password}\n").as_bytes());
        }
        drop(stdin);
        let out = child.wait_with_output().context("ssh")?;
        let said = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        match out.status.success() {
            true => Ok(said),
            false => Err(refused(&String::from_utf8_lossy(&out.stderr), self.password.is_some())),
        }
    }

    /// A new folder in /var/tmp (on the root's disk; /tmp is RAM on small
    /// devices) with dev-kernel.sh in it.
    fn stage(&self) -> Result<String> {
        let stage = self.output("mktemp -d /var/tmp/orchard-kernel.XXXXXX")?;
        if !stage.starts_with("/var/tmp/orchard-kernel.") || stage.contains('\'') {
            return Err(Error::new(Code::Format, format!("mktemp gave {stage:?}")));
        }
        self.write(&format!("{stage}/dev-kernel.sh"), SCRIPT.as_bytes())?;
        Ok(stage)
    }

    fn clean(&self, stage: &str) {
        let _ = self.output(&format!("rm -rf '{stage}'"));
    }
}

pub fn add(global: &Global, reach: &ReachArgs, add: &Add, password: Option<String>) -> Result<Output> {
    let release = release_of(add.modules)?;
    let kernel = std::fs::read(add.kernel).context(add.kernel.display())?;
    let read = |path: Option<&Path>| path.map(|p| std::fs::read(p).context(p.display())).transpose();
    let (initrd, dtb) = (read(add.initrd)?, read(add.dtb)?);
    let system = System::reach(global, reach, password)?;
    let stage = system.stage()?;
    let staged = (|| {
        crate::output::progress(global, &format!("Copying the modules of {release}"));
        system.copy_dir(add.modules, &format!("{stage}/modules"))?;
        crate::output::progress(global, "Copying the kernel");
        system.write(&format!("{stage}/linux"), &kernel)?;
        // The system's own initrd holds only its own kernel's modules: one
        // for this kernel is made from it unless --initrd gives one.
        let initrd = match &initrd {
            Some(initrd) => initrd.clone(),
            None => {
                crate::output::progress(global, &format!("Making an initrd for {release} from the system's own"));
                let template = system.output(&format!("sh '{stage}/dev-kernel.sh' template"))?;
                if !template.starts_with("/usr/lib/modules/") || !template.ends_with("/initrd") || template.contains('\'') || template.contains('\n') {
                    return Err(Error::new(Code::Format, format!("the system named its initrd {template:?}")));
                }
                matching_initrd(&system.read(&template)?, add.modules, &release)?
            }
        };
        system.write(&format!("{stage}/initrd"), &initrd)?;
        if let Some(dtb) = &dtb {
            system.write(&format!("{stage}/devicetree"), dtb)?;
        }
        if let Some(options) = add.options {
            system.write(&format!("{stage}/options"), options.as_bytes())?;
        }
        let said = system.as_root(global, &format!("{stage}/dev-kernel.sh"), &format!("add '{release}' '{stage}'"), true)?;
        said.lines().for_each(|l| crate::output::progress(global, l));
        // The id the script wrote, once it checked the entry as m1n1 will.
        system.output(&format!("cat '{stage}/entry'"))
    })();
    system.clean(&stage);
    let entry = staged?;
    if !entry.starts_with("dev-") || !entry.ends_with(&format!("-{release}")) {
        return Err(Error::new(Code::Format, format!("the system named the entry {entry:?}")));
    }
    Ok(Added { entry, release }.into())
}

/// Replaces the system's own kernel with the one built from `tree`, as an
/// install puts it down (the platform layer), and leaves the rest alone.
pub fn update(global: &Global, reach: &ReachArgs, tree: &Path, password: Option<String>) -> Result<Output> {
    let (parts, _held) = super::build::local_parts(global, global.device.board.as_deref(), Some(tree), false).map_err(|(_, e)| e)?;
    let layer = parts.layer.expect("built from the tree");
    let packed = std::fs::read(&layer.file).context(layer.file.display())?;
    let system = System::reach(global, reach, password)?;
    let stage = system.stage()?;
    let done = (|| {
        crate::output::progress(global, &format!("Copying the kernel {}", layer.kernel_release));
        system.write(&format!("{stage}/layer.tar.gz"), &packed)?;
        system.write(&format!("{stage}/update-kernel.sh"), UPDATE.as_bytes())?;
        system.output(&format!("mkdir '{stage}/work'"))?;
        system.as_root(global, &format!("{stage}/update-kernel.sh"), &format!("'{stage}/layer.tar.gz' '{stage}/work'"), true)
    })();
    system.clean(&stage);
    done?.lines().for_each(|l| crate::output::progress(global, l));
    Ok(Updated { release: layer.kernel_release }.into())
}

pub fn remove(global: &Global, reach: &ReachArgs, release: &str, password: Option<String>) -> Result<Output> {
    if !valid_release(release) {
        return Err(Error::new(Code::InvalidInput, format!("{release:?} is not a kernel release")));
    }
    let system = System::reach(global, reach, password)?;
    let stage = system.stage()?;
    let done = system.as_root(global, &format!("{stage}/dev-kernel.sh"), &format!("remove '{release}'"), true);
    system.clean(&stage);
    done?.lines().for_each(|l| crate::output::progress(global, l));
    Ok(Removed { release: release.to_owned() }.into())
}

pub fn list(global: &Global, reach: &ReachArgs, password: Option<String>) -> Result<Output> {
    let system = System::reach(global, reach, password)?;
    let stage = system.stage()?;
    // The entries are readable by anyone (the boot partition may need
    // mounting, or the system's configuration writing once: then as root).
    let listed = listed(global, &system, &stage);
    system.clean(&stage);
    Ok(Listed { entries: entries(&listed?) }.into())
}

/// `dev-kernel.sh list` in `stage`, as the user, else as root: then its lines
/// go to a file in the stage (the user's, written by the user's shell), so
/// sudo may ask at a terminal, as for add and remove.
fn listed(global: &Global, system: &System, stage: &str) -> Result<String> {
    let script = format!("{stage}/dev-kernel.sh");
    system
        .output(&format!("sh '{script}' list 2>/dev/null"))
        .or_else(|_| system.as_root(global, &script, &format!("list > '{stage}/listed'"), true).and_then(|_| system.output(&format!("cat '{stage}/listed'"))))
}

/// The `ID RELEASE` lines of `dev-kernel.sh list`, without its remarks.
fn entries(listed: &str) -> Vec<Entry> {
    listed
        .lines()
        .filter(|l| l.starts_with("dev-"))
        .filter_map(|l| l.split_once(' '))
        .map(|(entry, release)| Entry { entry: entry.to_owned(), release: release.to_owned() })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A system's root as the installer leaves it: its configuration, its
    /// kernel's modules and its entry.
    fn system(root: &Path) {
        let w = |path: &str, text: &[u8]| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        w("etc/orchard/boot-entry", b"token=omarchy-a-1a2b\ntitle=Omarchy A\nsort_key=omarchy-a\ndevicetree=s5l8950x-n42.dtb\noptions=root=PARTUUID=1a2b rw\nboot_partuuid=\n");
        w("usr/lib/modules/6.12.0/vmlinuz", b"OWN");
        w("usr/lib/modules/6.12.0/initrd", b"INITRD");
        w("boot/omarchy-a-1a2b/6.12.0/linux", &zimage());
        w("boot/omarchy-a-1a2b/6.12.0/initrd", b"INITRD");
        w("boot/omarchy-a-1a2b/6.12.0/s5l8950x-n42.dtb", DTB);
        w("boot/omarchy-a-1a2b/6.12.0/splash", b"SPLASH");
        w(
            "boot/loader/entries/omarchy-a-1a2b-6.12.0.conf",
            b"title Omarchy A\nversion 6.12.0\nsort-key omarchy-a\nlinux /omarchy-a-1a2b/6.12.0/linux\ninitrd /omarchy-a-1a2b/6.12.0/initrd\ndevicetree /omarchy-a-1a2b/6.12.0/s5l8950x-n42.dtb\noptions root=PARTUUID=1a2b rw\narchitecture arm\n",
        );
        w("boot/loader/loader.conf", b"default omarchy-a-1a2b-*\n");
        // As on the device (Arch): /lib is usr/lib, where a host's depmod
        // looks for the modules under its -b root.
        #[cfg(unix)]
        std::os::unix::fs::symlink("usr/lib", root.join("lib")).unwrap();
    }

    /// A device tree's first bytes (its magic).
    const DTB: &[u8] = b"\xd0\x0d\xfe\xedDTB";

    /// A 32-bit zImage's header (its magic at 0x24).
    fn zimage() -> Vec<u8> {
        let mut zimage = vec![0u8; 0x40];
        zimage[0x24..0x28].copy_from_slice(&[0x18, 0x28, 0x6f, 0x01]);
        zimage
    }

    fn stage(dir: &Path, release: &str) {
        std::fs::create_dir_all(dir.join("modules").join(release).join("kernel")).unwrap();
        std::fs::write(dir.join("modules").join(release).join("modules.order"), b"").unwrap();
        std::fs::write(dir.join("linux"), zimage()).unwrap();
        std::fs::write(dir.join("initrd"), b"DEVINITRD").unwrap();
        std::fs::write(dir.join("options"), b"loglevel=7").unwrap();
    }

    fn run(root: &Path, args: &[&str]) -> std::process::Output {
        let script = root.join("dev-kernel.sh");
        std::fs::write(&script, SCRIPT).unwrap();
        Command::new("sh").arg(&script).args(args).env("ROOT", root).output().unwrap()
    }

    /// Runs the update of a system's 6.12.0 with a layer of the same release;
    /// `sync` is what the system's boot-entries does.
    #[cfg(unix)]
    fn updated(name: &str, sync: &str) -> (std::path::PathBuf, std::process::Output) {
        let root = std::env::temp_dir().join(format!("orchard-update-kernel-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        system(&root);
        let w = |path: &str, text: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        w("usr/lib/orchard/boot-entries", sync);
        w("home/tablet/notes", "MINE");
        w("layer/usr/lib/modules/6.12.0/vmlinuz", "NEW");
        w("layer/usr/lib/orchard/platform", "NEW");
        w("bin/depmod", "#!/bin/sh\n");
        w("bin/pacman", "#!/bin/sh\nexit 1\n");
        for tool in ["bin/depmod", "bin/pacman"] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(root.join(tool), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let layer = root.join("layer.tar.gz");
        assert!(Command::new("tar").arg("-czf").arg(&layer).arg("-C").arg(root.join("layer")).arg("usr").status().unwrap().success());
        std::fs::create_dir(root.join("work")).unwrap();
        // The script puts the system's directories first in PATH: the
        // stand-ins have to come before them.
        let script = root.join("update-kernel.sh");
        std::fs::write(&script, UPDATE.replace("export PATH=\"", &format!("export PATH=\"{}:", root.join("bin").display()))).unwrap();
        let out = Command::new("sh").arg(&script).arg(&layer).arg(root.join("work")).env("ROOT", &root).output().unwrap();
        (root, out)
    }

    #[cfg(unix)]
    #[test]
    fn an_update_replaces_the_kernel_and_keeps_the_data() {
        let (root, out) = updated("new", "exit 0\n");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read(root.join("usr/lib/modules/6.12.0/vmlinuz")).unwrap(), b"NEW");
        assert!(!root.join("usr/lib/modules/6.12.0/initrd").exists(), "nothing of the old kernel stays");
        assert_eq!(std::fs::read(root.join("usr/lib/orchard/platform")).unwrap(), b"NEW");
        assert_eq!(std::fs::read(root.join("home/tablet/notes")).unwrap(), b"MINE");
        assert!(!root.join("work").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_update_that_cannot_start_puts_the_old_kernel_back() {
        let (root, out) = updated("back", "exit 1\n");
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("the old kernel is back"));
        assert_eq!(std::fs::read(root.join("usr/lib/modules/6.12.0/vmlinuz")).unwrap(), b"OWN");
        assert_eq!(std::fs::read(root.join("usr/lib/modules/6.12.0/initrd")).unwrap(), b"INITRD");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_development_entry_sits_beside_the_system_and_comes_off_again() {
        let root = std::env::temp_dir().join(format!("orchard-dev-kernel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        system(&root);
        let staged = root.join("stage");
        stage(&staged, "6.12.0-dev1");
        let out = run(&root, &["add", "6.12.0-dev1", staged.to_str().unwrap()]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let entry = std::fs::read_to_string(root.join("boot/loader/entries/dev-omarchy-a-1a2b-6.12.0-dev1.conf")).unwrap();
        assert_eq!(
            entry,
            "title Omarchy A dev1\nversion 6.12.0-dev1\nsort-key omarchy-a-dev\nlinux /omarchy-a-1a2b-dev/6.12.0-dev1/linux\n\
             initrd /omarchy-a-1a2b-dev/6.12.0-dev1/initrd\ndevicetree /omarchy-a-1a2b-dev/6.12.0-dev1/s5l8950x-n42.dtb\n\
             options root=PARTUUID=1a2b rw loglevel=7\narchitecture arm\n"
        );
        let dev = root.join("boot/omarchy-a-1a2b-dev/6.12.0-dev1");
        assert_eq!(std::fs::read(dev.join("initrd")).unwrap(), b"DEVINITRD", "the initrd made for it");
        assert_eq!(std::fs::read(dev.join("splash")).unwrap(), b"SPLASH");
        assert!(root.join("usr/lib/modules/6.12.0-dev1/.orchard-dev").is_file());
        assert!(!root.join("usr/lib/modules/6.12.0-dev1/vmlinuz").exists(), "boot-entries sync must not see a kernel there");
        assert_eq!(std::fs::read_to_string(root.join("boot/loader/loader.conf")).unwrap(), "default omarchy-a-1a2b-*\n", "the default stays");
        let listed = run(&root, &["list"]);
        assert_eq!(String::from_utf8_lossy(&listed.stdout), "dev-omarchy-a-1a2b-6.12.0-dev1 6.12.0-dev1\n");

        // The installed kernel's release is never written over.
        stage(&staged, "6.12.0");
        let out = run(&root, &["add", "6.12.0", staged.to_str().unwrap()]);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("installed itself"), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read(root.join("usr/lib/modules/6.12.0/vmlinuz")).unwrap(), b"OWN");

        let out = run(&root, &["remove", "6.12.0-dev1"]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(!root.join("boot/loader/entries/dev-omarchy-a-1a2b-6.12.0-dev1.conf").exists());
        assert!(!root.join("boot/omarchy-a-1a2b-dev").exists());
        assert!(!root.join("usr/lib/modules/6.12.0-dev1").exists());
        assert!(root.join("boot/loader/entries/omarchy-a-1a2b-6.12.0.conf").is_file(), "the system's own entry stays");
        // Its own modules are never removed.
        assert!(!run(&root, &["remove", "6.12.0"]).status.success());
        assert!(root.join("usr/lib/modules/6.12.0/vmlinuz").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_modules_directory_names_the_release() {
        assert!(valid_release("6.12.0-dev1+"));
        assert!(!valid_release("../x") && !valid_release(".hidden") && !valid_release("a b") && !valid_release(""));
    }

    /// A fresh system root of its own for a test.
    fn fresh(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("orchard-dev-kernel-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        system(&root);
        root
    }

    fn stderr(out: &std::process::Output) -> String {
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    #[test]
    fn a_given_device_tree_keeps_the_boards_file_name() {
        // m1n1 lists an entry only if its devicetree is *-BOARD.dtb: a
        // staged `devicetree` must not keep that name.
        let root = fresh("dtb");
        let staged = root.join("stage");
        stage(&staged, "6.12.0-dev1");
        std::fs::write(staged.join("devicetree"), b"\xd0\x0d\xfe\xedMINE").unwrap();
        let out = run(&root, &["add", "6.12.0-dev1", staged.to_str().unwrap()]);
        assert!(out.status.success(), "{}", stderr(&out));
        let entry = std::fs::read_to_string(root.join("boot/loader/entries/dev-omarchy-a-1a2b-6.12.0-dev1.conf")).unwrap();
        assert!(entry.contains("\ndevicetree /omarchy-a-1a2b-dev/6.12.0-dev1/s5l8950x-n42.dtb\n"), "{entry}");
        let dev = root.join("boot/omarchy-a-1a2b-dev/6.12.0-dev1");
        assert_eq!(std::fs::read(dev.join("s5l8950x-n42.dtb")).unwrap(), b"\xd0\x0d\xfe\xedMINE");
        assert!(!dev.join("devicetree").exists());
        assert_eq!(std::fs::read_to_string(staged.join("entry")).unwrap(), "dev-omarchy-a-1a2b-6.12.0-dev1\n", "the id for orchard kernel add");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_entry_m1n1_would_not_list_or_boot_is_taken_off_with_its_reasons() {
        let root = fresh("verify");
        let staged = root.join("stage");
        let entry = root.join("boot/loader/entries/dev-omarchy-a-1a2b-6.12.0-dev1.conf");
        let fails = |what: &str| {
            let out = run(&root, &["add", "6.12.0-dev1", staged.to_str().unwrap()]);
            assert!(!out.status.success(), "{what}");
            assert!(stderr(&out).contains("m1n1 would not list or boot dev-omarchy-a-1a2b-6.12.0-dev1"), "{}", stderr(&out));
            assert!(stderr(&out).contains(what), "{}", stderr(&out));
            assert!(!entry.exists() && !entry.with_extension("conf.new").exists());
            assert!(!root.join("boot/omarchy-a-1a2b-dev").exists());
            assert!(!root.join("usr/lib/modules/6.12.0-dev1").exists());
        };
        // An arm64 Image where this system's m1n1 boots 32-bit kernels.
        stage(&staged, "6.12.0-dev1");
        let mut image = vec![0u8; 0x40];
        image[56..60].copy_from_slice(b"ARM\x64");
        std::fs::write(staged.join("linux"), image).unwrap();
        fails("architecture is aa64, and this system's m1n1 boots arm");
        // A device tree that isn't one.
        stage(&staged, "6.12.0-dev1");
        std::fs::write(staged.join("devicetree"), b"not one").unwrap();
        fails("s5l8950x-n42.dtb: not a device tree");
        // Options naming another root.
        stage(&staged, "6.12.0-dev1");
        std::fs::write(staged.join("options"), b"root=PARTUUID=9f9f").unwrap();
        fails("options name root=PARTUUID=9f9f, not this system's root (1a2b)");

        // A release m1n1 reads as a boot counter (+3).
        stage(&staged, "6.12.0+3");
        let out = run(&root, &["add", "6.12.0+3", staged.to_str().unwrap()]);
        assert!(!out.status.success());
        assert!(stderr(&out).contains("as a boot counter"), "{}", stderr(&out));
        assert!(!root.join("boot/loader/entries/dev-omarchy-a-1a2b-6.12.0+3.conf").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_system_without_its_configuration_is_found_by_its_entry() {
        // An older installer wrote no /etc/orchard/boot-entry: the entry
        // that starts the running system (its root=PARTUUID=) says the same.
        let root = fresh("derive");
        std::fs::remove_file(root.join("etc/orchard/boot-entry")).unwrap();
        // Another system on the same boot partition is not this one.
        std::fs::write(
            root.join("boot/loader/entries/other-9f9f-6.1.0.conf"),
            "title Other\nversion 6.1.0\nlinux /other-9f9f/6.1.0/linux\ndevicetree /other-9f9f/6.1.0/s5l8950x-n42.dtb\noptions root=PARTUUID=9f9f rw\n",
        )
        .unwrap();
        std::fs::write(root.join("etc/fstab"), "PARTUUID=b007 /boot vfat fmask=0077,dmask=0077 0 2\n").unwrap();
        let staged = root.join("stage");
        stage(&staged, "6.12.0-dev1");

        // Without root=PARTUUID= on the command line it can't tell which.
        let out = run(&root, &["add", "6.12.0-dev1", staged.to_str().unwrap()]);
        assert!(!out.status.success());
        assert!(stderr(&out).contains("no root=PARTUUID="), "{}", stderr(&out));

        std::fs::create_dir_all(root.join("proc")).unwrap();
        std::fs::write(root.join("proc/cmdline"), "root=PARTUUID=1a2b rw quiet\n").unwrap();
        let out = run(&root, &["add", "6.12.0-dev1", staged.to_str().unwrap()]);
        assert!(out.status.success(), "{}", stderr(&out));
        assert!(String::from_utf8_lossy(&out.stdout).contains("wrote it from its entry omarchy-a-1a2b-6.12.0.conf"));
        assert_eq!(
            std::fs::read_to_string(root.join("etc/orchard/boot-entry")).unwrap(),
            "# This system's boot entry: read by /usr/lib/orchard/boot-entries (docs/boot-contract.md).\n\
             token=omarchy-a-1a2b\ntitle=Omarchy A\nsort_key=omarchy-a\ndevicetree=s5l8950x-n42.dtb\noptions=root=PARTUUID=1a2b rw\nboot_partuuid=b007\n"
        );
        assert!(root.join("boot/loader/entries/dev-omarchy-a-1a2b-6.12.0-dev1.conf").is_file());
        let listed = run(&root, &["list"]);
        assert_eq!(entries(&String::from_utf8_lossy(&listed.stdout)).len(), 1);

        // A system no entry starts was not installed by Orchard.
        let root2 = fresh("derive-none");
        std::fs::remove_file(root2.join("etc/orchard/boot-entry")).unwrap();
        std::fs::create_dir_all(root2.join("proc")).unwrap();
        std::fs::write(root2.join("proc/cmdline"), "root=PARTUUID=4444 rw\n").unwrap();
        stage(&root2.join("stage"), "6.12.0-dev1");
        let out = run(&root2, &["add", "6.12.0-dev1", root2.join("stage").to_str().unwrap()]);
        assert!(!out.status.success());
        assert!(stderr(&out).contains("it was not installed by Orchard"), "{}", stderr(&out));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&root2);
    }

    #[test]
    fn the_title_has_a_short_word_and_never_the_full_release() {
        // dev-kernel.sh's short(), run on its own.
        let start = SCRIPT.find("\nshort() {").unwrap();
        let end = start + SCRIPT[start..].find("\n}\n").unwrap() + 3;
        let short = |release: &str, system: &str| {
            let out = Command::new("sh").arg("-c").arg(format!("{}short \"$1\" \"$2\"", &SCRIPT[start..end])).arg("sh").arg(release).arg(system).output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        assert_eq!(short("7.3.0-rc1-dev-flip2-orchard-apple-16k", "7.2.0-orchard-apple-16k"), "dev-flip2");
        assert_eq!(short("6.12.0-dev1", "6.12.0"), "dev1");
        assert_eq!(short("6.18.2-flip2-orchard", "6.18.2-orchard"), "dev-flip2");
        assert_eq!(short("6.18.3-orchard", "6.18.2-orchard"), "dev");
        assert_eq!(short("6.18.3", "6.18.2-orchard"), "dev");
    }

    #[test]
    fn the_list_leaves_the_scripts_remarks_out() {
        let listed = "orchard-kernel: this system had no /etc/orchard/boot-entry (an older installer's): wrote it\ndev-a-1-6.12.0-dev1 6.12.0-dev1\n";
        let got = entries(listed);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].entry.as_str(), got[0].release.as_str()), ("dev-a-1-6.12.0-dev1", "6.12.0-dev1"));
    }

    #[test]
    fn sudo_takes_the_password_on_stdin_and_never_waits_without_a_terminal() {
        assert_eq!(sudo_line("sudo", true, true, "sh x"), "sudo -S -p '' sh x");
        assert_eq!(sudo_line("sudo", false, true, "sh x"), "sudo sh x");
        assert_eq!(sudo_line("sudo", false, false, "sh x"), "sudo -n sh x");
    }

    /// The device side through `sh -c` in place of ssh, with a sudo that
    /// wants the password `secret`, as the device user's sudo does.
    fn device(name: &str, password: Option<&str>) -> (System, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("orchard-dev-kernel-sudo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sudo = dir.join("sudo");
        std::fs::write(
            &sudo,
            "#!/bin/sh\ncase $1 in\n-n) echo 'sudo: a password is required' >&2; exit 1 ;;\n\
             -S) shift 3; IFS= read -r p; [ \"$p\" = secret ] || { echo 'Sorry, try again.' >&2; echo 'sudo: 1 incorrect password attempt' >&2; exit 1; }; exec \"$@\" ;;\nesac\nexit 2\n",
        )
        .unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&sudo, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("script.sh"), "echo 'orchard-kernel: entry dev-x'\n[ \"$1\" = ok ] || { echo 'orchard-kernel: m1n1 would not list or boot dev-x' >&2; exit 1; }\n").unwrap();
        let system = System { argv: vec!["sh".into(), "-c".into()], password: password.map(str::to_owned), sudo: sudo.to_str().unwrap().to_owned() };
        (system, dir)
    }

    fn quiet() -> Global {
        Global { json: true, data: None, cache: None, device: Default::default() }
    }

    #[test]
    fn sudos_and_the_scripts_reasons_reach_the_user() {
        // No terminal, no password: sudo's own reason, and how to give one.
        let (system, dir) = device("none", None);
        let script = dir.join("script.sh");
        let err = system.as_root(&quiet(), script.to_str().unwrap(), "ok", true).unwrap_err();
        assert_eq!(err.code, Code::Refused);
        assert!(err.to_string().contains("sudo: a password is required"), "{err}");
        assert!(format!("{err:?}").contains("--password-file"), "{err:?}");

        // The password from --password-file goes to sudo on stdin.
        let (system, dir) = device("given", Some("secret"));
        let script = dir.join("script.sh");
        assert_eq!(system.as_root(&quiet(), script.to_str().unwrap(), "ok", true).unwrap(), "orchard-kernel: entry dev-x");
        // The script's own reason comes through as well.
        let err = system.as_root(&quiet(), script.to_str().unwrap(), "bad", true).unwrap_err();
        assert!(err.to_string().contains("m1n1 would not list or boot dev-x"), "{err}");

        // A wrong one: sudo's words, and which password it was.
        let (system, dir) = device("wrong", Some("nope"));
        let err = system.as_root(&quiet(), dir.join("script.sh").to_str().unwrap(), "ok", true).unwrap_err();
        assert!(err.to_string().contains("incorrect password attempt"), "{err}");
        assert!(format!("{err:?}").contains("turned down the password from --password-file"), "{err:?}");
        for name in ["none", "given", "wrong"] {
            let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("orchard-dev-kernel-sudo-{name}-{}", std::process::id())));
        }
    }

    #[test]
    fn the_password_file_gives_its_first_line() {
        let file = std::env::temp_dir().join(format!("orchard-dev-kernel-password-{}", std::process::id()));
        std::fs::write(&file, "secret\nmore\n").unwrap();
        assert_eq!(password(&file).unwrap(), "secret");
        let _ = std::fs::remove_file(&file);
        assert!(password(Path::new("/nonexistent/orchard-password")).is_err());
    }
    #[test]
    fn without_an_initrd_of_its_own_the_entry_is_refused() {
        // The system's own initrd holds only its own kernel's modules
        // (orchard#914): the script never falls back to it.
        let root = fresh("no-initrd");
        let staged = root.join("stage");
        stage(&staged, "6.12.0-dev1");
        std::fs::remove_file(staged.join("initrd")).unwrap();
        let out = run(&root, &["add", "6.12.0-dev1", staged.to_str().unwrap()]);
        assert!(!out.status.success());
        assert!(stderr(&out).contains("the system's own holds only its own kernel's modules"), "{}", stderr(&out));
        assert!(!root.join("boot/loader/entries/dev-omarchy-a-1a2b-6.12.0-dev1.conf").exists());
        assert!(!root.join("usr/lib/modules/6.12.0-dev1").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_template_is_a_system_kernels_initrd_never_a_development_ones() {
        let root = fresh("template");
        let out = run(&root, &["template"]);
        assert!(out.status.success(), "{}", stderr(&out));
        assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{}/usr/lib/modules/6.12.0/initrd\n", root.display()));
        // A development kernel's modules (marked) are not the system's.
        let dev = root.join("usr/lib/modules/7.0.0-dev");
        std::fs::create_dir_all(&dev).unwrap();
        for file in ["vmlinuz", "initrd", ".orchard-dev"] {
            std::fs::write(dev.join(file), b"").unwrap();
        }
        assert_eq!(String::from_utf8_lossy(&run(&root, &["template"]).stdout), format!("{}/usr/lib/modules/6.12.0/initrd\n", root.display()));
        std::fs::remove_file(root.join("usr/lib/modules/6.12.0/initrd")).unwrap();
        let out = run(&root, &["template"]);
        assert!(!out.status.success());
        assert!(stderr(&out).contains("no kernel of this system has its initrd"), "{}", stderr(&out));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// orchard's initrd for the system's kernel 6.12.0, as the platform layer
    /// makes it: init, BusyBox, its storage and USB modules and their lists.
    fn system_initrd() -> Vec<u8> {
        use orchard_formats::cpio::Node;
        let archive = orchard_formats::cpio::write_nodes(&[
            Node::Directory { path: "newroot", mode: 0o755 },
            Node::File { path: "init", mode: 0o755, data: b"#!/bin/busybox sh\n" },
            Node::File { path: "bin/busybox", mode: 0o755, data: b"BUSYBOX" },
            Node::File { path: "etc/orchard/usb-identity", mode: 0o644, data: b"ID" },
            Node::File { path: "etc/orchard/modules", mode: 0o644, data: b"nvme\nnvme-apple\n" },
            Node::File { path: "etc/orchard/usb-modules", mode: 0o644, data: b"libcomposite\nusb_f_ncm\n" },
            Node::File { path: "lib/modules/6.12.0/kernel/nvme-apple.ko", mode: 0o644, data: b"OLD" },
            Node::File { path: "lib/modules/6.12.0/modules.dep", mode: 0o644, data: b"kernel/nvme-apple.ko:\n" },
        ])
        .unwrap();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&archive).unwrap();
        encoder.finish().unwrap()
    }

    /// A development kernel's modules, as make modules_install leaves them.
    fn dev_modules(name: &str, dep: &str, builtin: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("orchard-dev-kernel-initrd-{name}-{}", std::process::id())).join("7.3.0-dev");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("kernel/drivers/nvme/host")).unwrap();
        std::fs::create_dir_all(dir.join("kernel/drivers/usb/gadget")).unwrap();
        std::fs::write(dir.join("modules.dep"), dep).unwrap();
        std::fs::write(dir.join("modules.builtin"), builtin).unwrap();
        for line in dep.lines() {
            let path = line.split(':').next().unwrap();
            std::fs::write(dir.join(path), format!("NEW {path}")).unwrap();
        }
        dir
    }

    #[test]
    fn the_initrd_made_for_a_kernel_carries_its_own_modules() {
        let modules = dev_modules(
            "ok",
            "kernel/drivers/nvme/host/nvme-apple.ko.zst: kernel/drivers/nvme/host/nvme-core.ko.zst\n\
             kernel/drivers/nvme/host/nvme-core.ko.zst:\n\
             kernel/drivers/usb/gadget/libcomposite.ko.zst:\n\
             kernel/drivers/usb/gadget/unrelated.ko.zst:\n",
            // nvme is built in: nothing to load. usb_f_ncm is absent: left out.
            "kernel/drivers/nvme/host/nvme.ko\n",
        );
        let made = matching_initrd(&system_initrd(), &modules, "7.3.0-dev").unwrap();
        assert_eq!(&made[..2], &[0x1f, 0x8b], "gzip-compressed, as orchard's own");
        let entries = orchard_formats::cpio::read(&made).unwrap();
        let file = |path: &str| entries.iter().find(|e| e.path == path).map(|e| (e.mode, String::from_utf8_lossy(&e.data).into_owned()));
        assert_eq!(file("init"), Some((0o100755, "#!/bin/busybox sh\n".into())));
        assert_eq!(file("bin/busybox"), Some((0o100755, "BUSYBOX".into())));
        assert_eq!(file("etc/orchard/usb-identity").unwrap().1, "ID");
        assert_eq!(file("newroot").unwrap().0, 0o040755);
        assert_eq!(file("etc/orchard/modules").unwrap().1, "nvme-apple\n");
        assert_eq!(file("etc/orchard/usb-modules").unwrap().1, "libcomposite\n");
        assert_eq!(
            file("lib/modules/7.3.0-dev/modules.dep").unwrap().1,
            "kernel/drivers/nvme/host/nvme-apple.ko.zst: kernel/drivers/nvme/host/nvme-core.ko.zst\n\
             kernel/drivers/nvme/host/nvme-core.ko.zst:\n\
             kernel/drivers/usb/gadget/libcomposite.ko.zst:\n"
        );
        assert_eq!(file("lib/modules/7.3.0-dev/kernel/drivers/nvme/host/nvme-core.ko.zst").unwrap().1, "NEW kernel/drivers/nvme/host/nvme-core.ko.zst");
        assert!(file("lib/modules/7.3.0-dev/kernel/drivers/usb/gadget/unrelated.ko.zst").is_none());
        assert!(!entries.iter().any(|e| e.path.starts_with("lib/modules/6.12.0")), "none of the system kernel's modules");
        let _ = std::fs::remove_dir_all(modules.parent().unwrap());
    }

    #[test]
    fn a_kernel_without_the_roots_storage_driver_gets_no_initrd() {
        let modules = dev_modules("missing", "kernel/drivers/usb/gadget/libcomposite.ko:\n", "kernel/drivers/nvme/host/nvme.ko\n");
        let err = matching_initrd(&system_initrd(), &modules, "7.3.0-dev").unwrap_err();
        assert!(err.to_string().contains("the system's root needs nvme-apple, which this kernel has neither as a module nor built in"), "{err}");
        assert!(format!("{err:?}").contains("--initrd"), "{err:?}");
        // Nor without modules.dep, nor from an initrd that isn't orchard's.
        std::fs::remove_file(modules.join("modules.dep")).unwrap();
        assert!(matching_initrd(&system_initrd(), &modules, "7.3.0-dev").unwrap_err().to_string().contains("has no modules.dep"));
        let other = orchard_formats::cpio::write(&[orchard_formats::cpio::File { path: "init", data: b"" }]).unwrap();
        assert!(matching_initrd(&other, &modules, "7.3.0-dev").unwrap_err().to_string().contains("is not orchard's"));
        let _ = std::fs::remove_dir_all(modules.parent().unwrap());
    }

    #[test]
    fn the_list_as_root_asks_sudo_and_comes_back_through_a_file() {
        // Unreadable as the user (the boot partition), so as root, whose
        // lines go to the stage's file.
        let dir = std::env::temp_dir().join(format!("orchard-dev-kernel-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sudo = dir.join("sudo");
        std::fs::write(&sudo, "#!/bin/sh\n[ \"$1\" = -S ] || exit 1\nshift 3\nIFS= read -r p\n[ \"$p\" = secret ] || exit 1\nAS_ROOT=1 exec \"$@\"\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&sudo, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("dev-kernel.sh"), "[ -n \"${AS_ROOT:-}\" ] || { echo 'not root' >&2; exit 1; }\necho 'dev-a-1-6.1-x 6.1-x'\n").unwrap();
        let system = System { argv: vec!["sh".into(), "-c".into()], password: Some("secret".into()), sudo: sudo.to_str().unwrap().to_owned() };
        let got = listed(&quiet(), &system, dir.to_str().unwrap()).unwrap();
        assert_eq!(entries(&got).len(), 1, "{got}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
