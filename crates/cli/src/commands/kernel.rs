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
        let reach = orchard_remote::Reach { user: reach.user.clone(), host: reach.host.clone(), ram: false, device: global.device.selector(None) };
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
        if let Some(initrd) = &initrd {
            system.write(&format!("{stage}/initrd"), initrd)?;
        }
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
    let script = format!("{stage}/dev-kernel.sh");
    let listed = system.output(&format!("sh '{script}' list 2>/dev/null")).or_else(|_| system.as_root(global, &script, "list", false));
    system.clean(&stage);
    Ok(Listed { entries: entries(&listed?) }.into())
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
            "title Omarchy A dev1\nversion 6.12.0-dev1\nsort-key omarchy-a-dev\nlinux /omarchy-a-1a2b-dev/6.12.0-dev1/linux\n\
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
}
