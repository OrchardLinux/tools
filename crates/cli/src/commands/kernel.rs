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

/// What `orchard kernel add` puts on the system.
pub struct Add<'a> {
    /// The kernel image (a 32-bit zImage or an arm64 Image).
    pub kernel: &'a Path,
    /// Its modules, as `make modules_install` leaves them:
    /// `…/lib/modules/RELEASE`, whose name is the kernel's release.
    pub modules: &'a Path,
    /// An initrd instead of the system's own entry's.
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

/// The installed system, reached over SSH.
struct System {
    argv: Vec<std::ffi::OsString>,
}

impl System {
    fn reach(global: &Global, reach: &ReachArgs) -> Result<System> {
        let cache = orchard_cache::store::Store::open(global.cache.as_deref())?.dir().to_owned();
        let reach = orchard_remote::Reach { user: reach.user.clone(), host: reach.host.clone(), ram: false, device: global.device.selector(None) };
        Ok(System { argv: orchard_remote::connect(&cache, &reach)? })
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

    /// dev-kernel.sh with `args` as root: sudo asks for the user's password
    /// at a terminal, and must not need one without.
    fn as_root(&self, script_at: &str, args: &str) -> Result<()> {
        let tty = super::term::Term::new(None).tty;
        let sudo = if tty { "sudo" } else { "sudo -n" };
        let status = self.ssh(tty, &format!("{sudo} sh '{script_at}' {args}")).status().context("ssh")?;
        match status.code() {
            Some(0) => Ok(()),
            _ => Err(Error::new(Code::Refused, "the change on the system did not go through (its reason is above)")),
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

pub fn add(global: &Global, reach: &ReachArgs, add: &Add) -> Result<Output> {
    let release = release_of(add.modules)?;
    let kernel = std::fs::read(add.kernel).context(add.kernel.display())?;
    let read = |path: Option<&Path>| path.map(|p| std::fs::read(p).context(p.display())).transpose();
    let (initrd, dtb) = (read(add.initrd)?, read(add.dtb)?);
    let system = System::reach(global, reach)?;
    let config = system.output("cat /etc/orchard/boot-entry").map_err(|_| Error::new(Code::Unsupported, "the system has no /etc/orchard/boot-entry: it was not installed by Orchard"))?;
    let token = config.lines().find_map(|l| l.strip_prefix("token=")).unwrap_or_default().to_owned();
    let stage = system.stage()?;
    let staged = (|| {
        crate::output::progress(global, &format!("Copying the modules of {release}"));
        system.copy_dir(add.modules, &format!("{stage}/modules"))?;
        crate::output::progress(global, "Copying the kernel");
        system.write(&format!("{stage}/linux"), &kernel)?;
        if let Some(initrd) = &initrd {
            system.write(&format!("{stage}/initrd"), initrd)?;
        }
        if let Some(dtb) = &dtb {
            system.write(&format!("{stage}/devicetree"), dtb)?;
        }
        if let Some(options) = add.options {
            system.write(&format!("{stage}/options"), options.as_bytes())?;
        }
        system.as_root(&format!("{stage}/dev-kernel.sh"), &format!("add '{release}' '{stage}'"))
    })();
    system.clean(&stage);
    staged?;
    Ok(Added { entry: format!("dev-{token}-{release}"), release }.into())
}

pub fn remove(global: &Global, reach: &ReachArgs, release: &str) -> Result<Output> {
    if !valid_release(release) {
        return Err(Error::new(Code::InvalidInput, format!("{release:?} is not a kernel release")));
    }
    let system = System::reach(global, reach)?;
    let stage = system.stage()?;
    let done = system.as_root(&format!("{stage}/dev-kernel.sh"), &format!("remove '{release}'"));
    system.clean(&stage);
    done?;
    Ok(Removed { release: release.to_owned() }.into())
}

pub fn list(global: &Global, reach: &ReachArgs) -> Result<Output> {
    let system = System::reach(global, reach)?;
    let stage = system.stage()?;
    // The entries are readable by anyone (the boot partition may need mounting: then as root).
    let listed = system.output(&format!("sh '{stage}/dev-kernel.sh' list 2>/dev/null || sudo -n sh '{stage}/dev-kernel.sh' list"));
    system.clean(&stage);
    let entries = listed?
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(entry, release)| Entry { entry: entry.to_owned(), release: release.to_owned() })
        .collect();
    Ok(Listed { entries }.into())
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
        w("boot/omarchy-a-1a2b/6.12.0/linux", b"OWN");
        w("boot/omarchy-a-1a2b/6.12.0/initrd", b"INITRD");
        w("boot/omarchy-a-1a2b/6.12.0/s5l8950x-n42.dtb", b"DTB");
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

    fn stage(dir: &Path, release: &str) {
        std::fs::create_dir_all(dir.join("modules").join(release).join("kernel")).unwrap();
        std::fs::write(dir.join("modules").join(release).join("modules.order"), b"").unwrap();
        let mut zimage = vec![0u8; 0x40];
        zimage[0x24..0x28].copy_from_slice(&[0x18, 0x28, 0x6f, 0x01]);
        std::fs::write(dir.join("linux"), zimage).unwrap();
        std::fs::write(dir.join("options"), b"loglevel=7").unwrap();
    }

    fn run(root: &Path, args: &[&str]) -> std::process::Output {
        let script = root.join("dev-kernel.sh");
        std::fs::write(&script, SCRIPT).unwrap();
        Command::new("sh").arg(&script).args(args).env("ROOT", root).output().unwrap()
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
            "title Omarchy A (6.12.0-dev1)\nversion 6.12.0-dev1\nsort-key omarchy-a-dev\nlinux /omarchy-a-1a2b-dev/6.12.0-dev1/linux\n\
             initrd /omarchy-a-1a2b-dev/6.12.0-dev1/initrd\ndevicetree /omarchy-a-1a2b-dev/6.12.0-dev1/s5l8950x-n42.dtb\n\
             options root=PARTUUID=1a2b rw loglevel=7\narchitecture arm\n"
        );
        let dev = root.join("boot/omarchy-a-1a2b-dev/6.12.0-dev1");
        assert_eq!(std::fs::read(dev.join("initrd")).unwrap(), b"INITRD", "the system's own initrd");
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
}
