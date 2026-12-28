//! Restarting a running system into recovery mode, where the guided way
//! into DFU mode goes on as it does from iOS.
//!
//! The boot ROM enters DFU mode only from the buttons, but iBoot stops in
//! recovery mode by itself when its `auto-boot` setting is off. iBoot keeps
//! its settings in an 8 KiB NVMe namespace (namespace 5 on an iPad 6), so
//! the system sets `auto-boot=false` there, as root, and restarts. Once the
//! device is seen in recovery mode the runtime switches auto-boot on again.
//!
//! A RAM payload is root on its USB serial console; an installed system is
//! reached over SSH and asked through sudo: with the password the caller was
//! given ([`Restart::unlock`]), else `sudo -n`, which fails rather than ask
//! for one. The namespace is chosen by its contents, never by
//! number: only an 8 KiB namespace that holds a whole, checked NVRAM bank
//! is written, and only one. Where the kernel refuses to write it (its
//! write gate) nothing has changed and the caller shows the button steps.
use crate::serial::{quote, Console, Tty};
use crate::{connect, Reach, Target};
use orchard_cache::{Code, Error, Result};
use orchard_device::select::Selector;
use orchard_formats::apple_nvram::Bank;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// The size of one NVRAM bank, and of the namespace that holds it.
const BANK: usize = 0x2000;
/// Where the new bank waits on the device before it is written.
const STAGED: &str = "/run/orchard-nvram";
const STEP: Duration = Duration::from_secs(30);

/// The whole-disk NVMe namespaces of one bank's size, by name.
const LIST: &str = "for b in /sys/class/block/nvme*n*; do [ -e \"$b/partition\" ] && continue; \
                    [ \"$(cat \"$b/size\")\" = 16 ] && echo \"${b##*/}\"; done; true";

/// What is done as root on the system.
trait Root {
    /// A shell script's exit status and output.
    fn run(&mut self, script: &str) -> Result<(i32, String)>;
    /// The first `size` bytes of a file.
    fn read(&mut self, path: &str, size: usize) -> Result<Vec<u8>>;
    /// Writes a file only root reads.
    fn send(&mut self, to: &str, data: &[u8]) -> Result<()>;
}

/// A RAM payload's serial console: a root shell.
struct Serial(Console<Tty>);

impl Root for Serial {
    fn run(&mut self, script: &str) -> Result<(i32, String)> {
        self.0.run(script, STEP).map(|(code, out)| (i32::from(code), out))
    }

    fn read(&mut self, path: &str, size: usize) -> Result<Vec<u8>> {
        self.0.capture_exact(&format!("dd if={} bs={size} count=1 2>/dev/null", quote(path)), size, STEP)
    }

    fn send(&mut self, to: &str, data: &[u8]) -> Result<()> {
        self.0.send_file(to, data, STEP)
    }
}

/// An installed system over SSH, root through sudo.
struct Sudo {
    ssh: Vec<OsString>,
    /// Its user's password, where sudo asks for one: given on stdin each
    /// time, ahead of the command's own input, and kept nowhere.
    password: Option<String>,
}

impl Sudo {
    fn command(&self, script: &str) -> Command {
        let mut command = Command::new(&self.ssh[0]);
        command.args(&self.ssh[1..]).arg(format!("{} sh -c {}", sudo(self.password.is_some()), quote(script)));
        command
    }

    /// Runs `script` with the password's line and `input` on stdin.
    fn ran(&self, script: &str, input: &[u8]) -> Result<std::process::Output> {
        use std::io::Write;
        let mut child = self.command(script).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(ssh_failed)?;
        let mut stdin = child.stdin.take().expect("piped");
        let mut given = self.password.as_ref().map(|p| format!("{p}\n").into_bytes()).unwrap_or_default();
        given.extend_from_slice(input);
        // A sudo that refuses hangs up without reading: its status says so.
        let _ = stdin.write_all(&given);
        drop(stdin);
        child.wait_with_output().map_err(ssh_failed)
    }
}

fn ssh_failed(e: std::io::Error) -> Error {
    Error::new(Code::NotFound, e.to_string()).context("ssh")
}

impl Root for Sudo {
    fn run(&mut self, script: &str) -> Result<(i32, String)> {
        let output = self.ran(script, b"")?;
        let mut said = String::from_utf8_lossy(&output.stdout).into_owned();
        // What sudo itself says (its first-time lecture) is no answer.
        if !output.status.success() {
            said += &String::from_utf8_lossy(&output.stderr);
        }
        Ok((output.status.code().unwrap_or(255), said))
    }

    fn read(&mut self, path: &str, size: usize) -> Result<Vec<u8>> {
        let output = self.ran(&format!("dd if={} bs={size} count=1 2>/dev/null", quote(path)), b"")?;
        match output.status.success() {
            true => Ok(output.stdout),
            false => Err(refused(&String::from_utf8_lossy(&output.stderr))),
        }
    }

    fn send(&mut self, to: &str, data: &[u8]) -> Result<()> {
        let output = self.ran(&format!("umask 077; cat > {}", quote(to)), data)?;
        match output.status.success() {
            true => Ok(()),
            false => Err(refused(&String::from_utf8_lossy(&output.stderr))),
        }
    }
}

/// sudo as it is asked: in English, so its answers can be read; with a
/// password always for it (`-k`: an answer it still remembered would leave
/// the password's line to the command), without one never.
fn sudo(password: bool) -> &'static str {
    match password {
        true => "LC_ALL=C sudo -k -S -p ''",
        false => "LC_ALL=C sudo -n",
    }
}

/// What sudo made of a password: its exit status and what it said. None:
/// it is not the password that kept it.
fn taken(code: i32, said: &str) -> Option<bool> {
    match code {
        0 => Some(true),
        _ if ["incorrect password", "try again", "no password was provided"].iter().any(|no| said.contains(no)) => Some(false),
        _ => None,
    }
}

/// Why a command as root didn't run: sudo wanting a password, mostly.
fn refused(said: &str) -> Error {
    match said.contains("password") {
        true => Error::new(Code::Refused, "sudo on the device asks for a password, so Orchard can't restart it into recovery mode"),
        false => Error::new(Code::Refused, format!("the device refused: {}", said.trim())),
    }
}

/// Whether `name` can be a block device's name, as it goes into a script.
fn plain(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn sha256(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// The script that writes the staged bank to `name`, checked before and
/// after, and leaves the namespace read-only if it was. Exit 3: the kernel
/// refused the write; 4: what is there afterwards is not what was sent.
fn write_script(name: &str, sha: &str) -> String {
    format!(
        "n=/dev/{name}; f={STAGED}; \
         [ \"$(sha256sum < $f | cut -d' ' -f1)\" = {sha} ] || {{ rm -f $f; exit 2; }}; \
         ro=$(cat /sys/class/block/{name}/ro); [ \"$ro\" = 0 ] || blockdev --setrw $n; \
         dd if=$f of=$n bs={BANK} count=1 conv=fsync 2>/dev/null; w=$?; rm -f $f; \
         blockdev --flushbufs $n; \
         [ \"$(dd if=$n bs={BANK} count=1 2>/dev/null | sha256sum | cut -d' ' -f1)\" = {sha} ]; c=$?; \
         [ \"$ro\" = 0 ] || blockdev --setro $n; \
         [ $w = 0 ] || exit 3; [ $c = 0 ] || exit 4"
    )
}

/// Restarts after the answer has gone out, detached from the session that
/// asked (BusyBox may lack nohup): systemd's way where it runs.
const RESTART: &str = "sync; (trap '' HUP; sleep 1; if [ -d /run/systemd/system ]; then systemctl reboot; else reboot -f; fi) </dev/null >/dev/null 2>&1 &";

/// Sets `auto-boot=false` in the one NVRAM bank on the system and restarts it.
fn restart_with(root: &mut dyn Root) -> Result<()> {
    let (code, listed) = root.run(LIST)?;
    if code != 0 {
        return Err(refused(&listed));
    }
    let mut banks = Vec::new();
    for name in listed.lines().map(str::trim).filter(|n| plain(n)) {
        let bytes = root.read(&format!("/dev/{name}"), BANK)?;
        if let Ok(bank) = Bank::parse(&bytes) {
            banks.push((name.to_owned(), bank));
        }
    }
    let (name, mut bank) = match banks.len() {
        1 => banks.remove(0),
        0 => return Err(Error::new(Code::NotFound, "no NVRAM was found on the device's storage")),
        n => return Err(Error::new(Code::Ambiguous, format!("{n} NVRAM stores were found; Orchard writes none of them"))),
    };
    bank.set("auto-boot", "false").map_err(|e| Error::new(Code::Format, e.to_string()))?;
    let sha = sha256(bank.bytes());
    root.send(STAGED, bank.bytes())?;
    match root.run(&write_script(&name, &sha))? {
        (0, _) => {}
        (3, _) => return Err(Error::new(Code::Refused, "the device's kernel doesn't allow writing iBoot's settings; nothing changed")),
        (4, _) => return Err(Error::new(Code::Io, "iBoot's settings read back differently after the write")),
        (code, said) => return Err(refused(&format!("exit {code} {said}"))),
    }
    let (code, said) = root.run(RESTART)?;
    match code {
        0 => Ok(()),
        _ => Err(refused(&said)),
    }
}

/// A running system that was reached, to be restarted into recovery mode.
pub struct Restart(By);

enum By {
    Serial(Serial),
    Sudo(Sudo),
}

impl Restart {
    /// Reaches the RAM payload or installed system that `device` means.
    pub fn reach(cache: &Path, device: &Selector) -> Result<Restart> {
        let target: Target = crate::target(device)?;
        if target.payload() {
            return Ok(Restart(By::Serial(Serial(crate::console(&target)?))));
        }
        let ssh = connect(cache, &Reach { device: device.clone(), ..Reach::default() })?;
        Ok(Restart(By::Sudo(Sudo { ssh, password: None })))
    }

    /// The user it is asked as; None: root already.
    pub fn user(&self) -> Option<String> {
        let By::Sudo(sudo) = &self.0 else { return None };
        sudo.ssh.last().and_then(|address| address.to_str()).and_then(|address| address.split_once('@')).map(|(user, _)| user.to_owned())
    }

    /// Whether the user's password has to be given first ([`Restart::unlock`]).
    pub fn needs_password(&mut self) -> Result<bool> {
        let By::Sudo(sudo) = &mut self.0 else { return Ok(false) };
        match sudo.run("true")? {
            (0, _) => Ok(false),
            (1, _) => Ok(true),
            (_, said) => Err(refused(&said)),
        }
    }

    /// Takes the user's password; false: it is not the one.
    pub fn unlock(&mut self, password: &str) -> Result<bool> {
        let By::Sudo(sudo) = &mut self.0 else { return Ok(true) };
        sudo.password = Some(password.to_owned());
        let (code, said) = sudo.run("true")?;
        let taken = taken(code, &said);
        if taken != Some(true) {
            sudo.password = None;
        }
        taken.ok_or_else(|| Error::new(Code::Refused, format!("the device refused: {}", said.trim())))
    }

    /// Switches iBoot's auto-boot off and restarts the system.
    pub fn go(&mut self) -> Result<()> {
        match &mut self.0 {
            By::Serial(serial) => restart_with(serial),
            By::Sudo(sudo) => restart_with(sudo),
        }
    }
}

/// Restarts the running RAM payload or installed system that `device`
/// means into recovery mode, where that takes no password.
pub fn restart_into_recovery(cache: &Path, device: &Selector) -> Result<()> {
    Restart::reach(cache, device)?.go()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// A system as the scripts see it: its namespaces and what was run.
    #[derive(Default)]
    struct Fake {
        disks: BTreeMap<String, Vec<u8>>,
        staged: Option<Vec<u8>>,
        ran: Vec<String>,
        /// The write script's exit status.
        write: i32,
    }

    impl Root for Fake {
        fn run(&mut self, script: &str) -> Result<(i32, String)> {
            self.ran.push(script.to_owned());
            if script == LIST {
                return Ok((0, self.disks.keys().map(|k| format!("{k}\n")).collect()));
            }
            if let Some(rest) = script.strip_prefix("n=/dev/") {
                let name = rest.split(';').next().unwrap().to_owned();
                if self.write == 0 {
                    let staged = self.staged.take().unwrap();
                    self.disks.insert(name, staged);
                }
                return Ok((self.write, String::new()));
            }
            Ok((0, String::new()))
        }

        fn read(&mut self, path: &str, size: usize) -> Result<Vec<u8>> {
            Ok(self.disks[path.strip_prefix("/dev/").unwrap()][..size].to_vec())
        }

        fn send(&mut self, to: &str, data: &[u8]) -> Result<()> {
            assert_eq!(to, STAGED);
            self.staged = Some(data.to_vec());
            Ok(())
        }
    }

    /// An 8 KiB bank with made-up settings, as Bank::parse accepts it.
    fn bank(entries: &str) -> Vec<u8> {
        fn header(signature: u8, units: u16, name: &str) -> Vec<u8> {
            let mut h = vec![signature, 0];
            h.extend_from_slice(&units.to_le_bytes());
            let mut n = name.as_bytes().to_vec();
            n.resize(12, 0);
            h.extend(n);
            let mut sum = 0u8;
            for (_, &b) in h.iter().enumerate().filter(|(i, _)| *i != 1) {
                let (s, c) = sum.overflowing_add(b);
                sum = s.wrapping_add(u8::from(c));
            }
            h[1] = sum;
            h
        }
        let mut b = header(0x5a, 2, "nvram");
        b.resize(0x20, 0);
        b.extend(header(0x70, 0x80, "common"));
        let mut common = entries.replace(' ', "\0").into_bytes();
        common.push(0);
        common.resize(0x7f0, 0);
        b.extend(common);
        b.extend(header(0x7f, 0x17e, "free"));
        b.resize(BANK, 0);
        let (mut a, mut s) = (1u32, 0u32);
        for &x in &b[0x14..] {
            a = (a + u32::from(x)) % 65521;
            s = (s + a) % 65521;
        }
        b[0x10..0x14].copy_from_slice(&((s << 16) | a).to_le_bytes());
        b
    }

    #[test]
    fn the_one_nvram_namespace_gets_auto_boot_off_and_the_system_restarts() {
        let mut fake = Fake::default();
        fake.disks.insert("nvme0n4".into(), vec![0x55; BANK]);
        fake.disks.insert("nvme0n5".into(), bank("boot-args= auto-boot=true"));
        restart_with(&mut fake).unwrap();
        let written = Bank::parse(&fake.disks["nvme0n5"]).unwrap();
        assert_eq!(written.get("auto-boot"), Some(&b"false"[..]));
        assert_eq!(fake.disks["nvme0n4"], vec![0x55; BANK]);
        assert_eq!(fake.ran.last().unwrap(), RESTART);
        assert!(fake.ran.iter().any(|s| s.starts_with("n=/dev/nvme0n5;") && s.contains(&sha256(&fake.disks["nvme0n5"]))));
    }

    #[test]
    fn without_exactly_one_bank_nothing_is_written() {
        let mut none = Fake::default();
        none.disks.insert("nvme0n4".into(), vec![0; BANK]);
        assert_eq!(restart_with(&mut none).unwrap_err().code, Code::NotFound);
        let mut two = Fake::default();
        two.disks.insert("nvme0n4".into(), bank("auto-boot=true"));
        two.disks.insert("nvme0n5".into(), bank("auto-boot=true"));
        assert_eq!(restart_with(&mut two).unwrap_err().code, Code::Ambiguous);
        for fake in [none, two] {
            assert!(fake.staged.is_none() && !fake.ran.iter().any(|s| s == RESTART));
        }
    }

    #[test]
    fn a_refused_write_does_not_restart() {
        let mut fake = Fake { write: 3, ..Fake::default() };
        fake.disks.insert("nvme0n5".into(), bank("auto-boot=true"));
        let error = restart_with(&mut fake).unwrap_err();
        assert_eq!(error.code, Code::Refused);
        assert!(!fake.ran.iter().any(|s| s == RESTART));
    }

    /// The command line as a shell runs it, with a sudo that wants "right"
    /// and one line of stdin for it, as sudo reads it.
    #[test]
    fn a_password_goes_to_sudo_and_never_into_what_is_sent() {
        let dir = std::env::temp_dir().join(format!("orchard-sudo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("sudo");
        std::fs::write(&fake, "#!/bin/sh\n[ \"$1\" = -n ] && { echo 'sudo: a password is required' >&2; exit 1; }\nshift 4\nIFS= read -r p\necho lecture >&2\n[ \"$p\" = right ] || { echo 'sudo: 1 incorrect password attempt' >&2; exit 1; }\nexec \"$@\"\n").unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        // In ssh's place: a shell that finds that sudo.
        let path = format!("PATH={}:/usr/bin:/bin", dir.display());
        let ssh = ["env", &path, "sh", "-c", "eval \"$1\"", "tablet@172.16.42.1"].map(OsString::from).to_vec();
        let mut restart = Restart(By::Sudo(Sudo { ssh, password: None }));
        assert_eq!(restart.user().as_deref(), Some("tablet"));
        assert!(restart.needs_password().unwrap());
        assert!(!restart.unlock("wrong").unwrap());
        assert!(restart.unlock("right").unwrap());
        let By::Sudo(sudo) = &mut restart.0 else { unreachable!() };
        assert_eq!(sudo.run("echo nvme0n5").unwrap(), (0, "nvme0n5\n".into()), "the lecture is no answer");
        let to = dir.join("bank");
        sudo.send(to.to_str().unwrap(), b"\x5a\n\0bank").unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"\x5a\n\0bank");
        assert_eq!(sudo.read(to.to_str().unwrap(), 3).unwrap(), b"\x5a\n\0");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_wrong_password_is_told_from_a_refusal() {
        assert_eq!(taken(0, ""), Some(true));
        assert_eq!(taken(1, "Sorry, try again.\nsudo: no password was provided"), Some(false));
        assert_eq!(taken(1, "tablet is not in the sudoers file."), None);
    }

    #[test]
    fn the_write_script_checks_before_and_after() {
        let script = write_script("nvme0n5", "ab");
        assert!(script.contains("blockdev --setrw $n") && script.contains("blockdev --setro $n"));
        assert!(script.contains("conv=fsync") && script.contains("exit 3") && script.contains("exit 4"));
        assert!(!plain("nvme0n5;reboot") && plain("nvme0n5"));
    }
}
