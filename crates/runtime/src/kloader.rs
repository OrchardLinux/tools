//! kDFU from a device's own jailbroken iOS, for the 32-bit boards whose
//! board data lists `kdfu` among its `[boot] entries` (the iPhone 5, N42):
//! kloader starts the patched iBSS from a running iOS, and the device comes
//! back on USB in DFU mode with that iBSS running (kDFU). The `ibss` boot
//! route goes on from there ([`crate::ibss::into_ibec`]).
//!
//! Over the cable, one SSH connection to the device's OpenSSH (port 22,
//! root, through usbmuxd) then
//!
//!   1. copies kloader and the board's patched iBSS (`fw build`'s
//!      `ibss.raw`) into a fresh folder in `/tmp`, as new files,
//!   2. runs kloader detached with `-w`: it schedules RTC wakes first (the
//!      iPhone 5 stays dark after kloader's system sleep until something
//!      wakes it) and loads nothing if that fails,
//!   3. returns once kloader says the wakes are set; the device leaves iOS
//!      within seconds and shows up in kDFU 12 to 100 s later.
//!
//! The SSH client is the system's `ssh`, with this program as its
//! ProxyCommand (`usbmux-proxy`), as the checkra1n route does: macOS and
//! Linux ship it, and it still speaks the old algorithms iOS 6 to 9's
//! OpenSSH has (an `ssh-rsa` host key and RSA keys with SHA-1), which only
//! need turning on. A Rust SSH crate would add a crypto stack to every build
//! for one old server.
//!
//! kloader is Orchard's build of winocm's and xerub's source
//! (`vendor/kloader`, GPL-2.0-or-later) with the wake patch
//! (`ios-kloader/build.sh`). The verified build is embedded in Orchard so
//! a person only has to jailbreak iOS and install OpenSSH; `--kloader`
//! remains an override for development.
use crate::exec::Executor;
use crate::usbmux;
use orchard_boards::catalog::Catalog;
use orchard_boards::firmware_build::Boot;
use orchard_boards::{boot_firmware, pack};
use orchard_cache::store::Store;
use orchard_cache::{Code, Error, Result};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The device's SSH server (OpenSSH from Cydia).
pub const SSH_PORT: u16 = 22;
/// How long the SSH server may take to answer: right after iOS starts the
/// device is on USB well before the jailbreak has started sshd.
pub const SSH_WAIT: Duration = Duration::from_secs(90);
/// The step shown while the SSH server is waited for.
pub const SSH_WAITING: &str = "Waiting for iOS's SSH server (iOS may still be starting, up to 90 s)";
/// Seconds after kloader's start at which the device is woken: the iPhone 5
/// agent's schedule (powerd programs the earliest one still ahead when the
/// system sleeps; kDFU showed up 12 to 100 s after kloader).
pub const WAKES: &str = "12,20,30,45,60,90,150,240,420";
/// Where the files go on the device: a new folder each time, so every file
/// is a new one (iOS keeps the old signature of a file written over in
/// place and kills the next start of it).
pub const REMOTE_DIR: &str = "/tmp/orchard-kdfu";
/// What the launch prints once kloader runs with its wakes set.
const STARTED: &str = "ORCHARD-KLOADER-STARTED";
const EXITED: &str = "ORCHARD-KLOADER-EXITED";
/// The default root password of a jailbroken iOS.
pub const DEFAULT_PASSWORD: &str = "alpine";

/// Reproducible output of `ios-kloader/build.sh`, built from the vendored
/// GPL source and Orchard's RTC-wake patch. This is a device executable,
/// independent of the computer that runs Orchard.
const EMBEDDED: &[u8] = include_bytes!("../assets/kloader-armv7-ios");
pub const EMBEDDED_SHA256: &str = "8f838261f82efdacf88784dee23d60cd51683d7a23f4568517590389a9f16d4f";

static PASSWORD: Mutex<Option<String>> = Mutex::new(None);
static BINARY: Mutex<Option<PathBuf>> = Mutex::new(None);
static KEY: Mutex<Option<PathBuf>> = Mutex::new(None);
static RESIZE: Mutex<Option<PathBuf>> = Mutex::new(None);
static SHRINK_ALLOWED: Mutex<bool> = Mutex::new(false);

/// The iPhone 5's iOS-side resize helper (`--ios-resize FILE`, resize-hfs's
/// `device/ios8-n42` build): before kDFU it shrinks Data's filesystem to
/// 3 GiB, which the install then releases from Linux.
pub fn set_resize_helper(path: Option<PathBuf>) {
    *RESIZE.lock().expect("resize helper") = path;
}

/// Whether the shrink may run (`orchard install --split`): it writes iOS's
/// Data filesystem.
pub fn set_shrink_allowed(allowed: bool) {
    *SHRINK_ALLOWED.lock().expect("shrink allowed") = allowed;
}

/// iOS's root password (`--ios-password`, `--ios-password-file`, or what
/// the user typed last), tried when no key signs in.
pub fn set_password(password: Option<String>) {
    *PASSWORD.lock().expect("kloader password") = password;
}

/// The kloader to copy (`--kloader FILE`).
pub fn set_binary(path: Option<PathBuf>) {
    *BINARY.lock().expect("kloader binary") = path;
}

/// A private key that signs in as root (`--ios-key FILE`).
pub fn set_key(path: Option<PathBuf>) {
    *KEY.lock().expect("kloader key") = path;
}

/// How an attempt ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// kloader runs with its wakes set: the device leaves iOS.
    Launched,
    /// No key signs in and no password is known.
    NeedsPassword,
    /// iOS didn't take the password.
    Refused(String),
    Failed(String),
}

fn fail(message: impl Into<String>) -> Error {
    Error::new(Code::Refused, message.into())
}

/// A 32-bit ARM Mach-O executable, thin or in a fat file: what runs on
/// these devices.
pub fn is_armv7_macho(data: &[u8]) -> bool {
    const CPU_TYPE_ARM: u32 = 12;
    let le = |at: usize| data.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let be = |at: usize| data.get(at..at + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap()));
    match (le(0), be(0)) {
        // MH_MAGIC, little-endian: cputype follows.
        (Some(0xfeed_face), _) => le(4) == Some(CPU_TYPE_ARM),
        // FAT_MAGIC, big-endian: nfat_arch, then 20-byte entries.
        (_, Some(0xcafe_babe)) => {
            let count = be(4).unwrap_or(0).min(16) as usize;
            (0..count).any(|i| be(8 + 20 * i) == Some(CPU_TYPE_ARM))
        }
        _ => false,
    }
}

/// A raw iBSS kloader can start: ARM code from its first word (the reset
/// vector `b` over the vector table), not an IMG3 or Mach-O.
pub fn is_raw_arm_image(data: &[u8]) -> bool {
    data.len() > 0x1000 && data.get(..4) == Some(&[0x0e, 0x00, 0x00, 0xea])
}

/// The kloader file a given path names: the file, or `kloader` in the folder
/// (ios-kloader/build.sh's output folder); None when neither is there.
pub fn binary_at(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_owned());
    }
    let inside = path.join("kloader");
    (path.is_dir() && inside.is_file()).then_some(inside)
}

/// The kloader to copy: the one given, else ORCHARD_KLOADER (each a file or
/// its folder), else Orchard's embedded ARMv7 build.
fn kloader() -> Result<Vec<u8>> {
    let given = BINARY.lock().expect("kloader binary").clone().or_else(|| std::env::var_os("ORCHARD_KLOADER").map(PathBuf::from));
    let bytes = match given {
        Some(path) => {
            let file = binary_at(&path).ok_or_else(|| Error::new(Code::NotFound, format!("{}: no kloader there (a file, or a folder with kloader in it)", path.display())))?;
            std::fs::read(&file).map_err(|e| Error::from(e).context(&file.display().to_string()))?
        }
        None => EMBEDDED.to_vec(),
    };
    if !is_armv7_macho(&bytes) {
        return Err(Error::new(Code::Format, "kloader is not a 32-bit ARM executable for iOS"));
    }
    Ok(bytes)
}

/// What kDFU is entered for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    /// m1n1 follows, for this use.
    M1n1(crate::ibss::ArmUse),
    /// Apple's restore system follows, with the resize in it: no m1n1 is
    /// chosen, and the iBSS is the restore system's firmware's, as the
    /// iBEC sent after it is.
    Ramdisk,
}

/// The board's patched iBSS for kloader: `fw build`'s `ibss.raw` (the
/// decrypted iBSS with the chain's patches, signature checks off), of the
/// firmware that what follows (`after`) starts from.
pub fn ibss(executor: &Executor, board: &str, after: After) -> Result<Vec<u8>> {
    let catalog = Catalog::open(&executor.data()?)?;
    let board = catalog.board(board)?;
    let store = Store::open(Some(executor.cache()))?;
    let plan = match after {
        After::M1n1(_) => boot_firmware::Plan::new(&catalog, &board, Some("iboot"))?,
        After::Ramdisk => boot_firmware::Plan::restore(&catalog, &board)?,
    };
    let images = plan.images(&board, &store, &Boot { chain: Some("iboot"), keys: None, im4m: None })?;
    let raw = pack::file(&images, "ibss.raw")?.to_vec();
    if !is_raw_arm_image(&raw) {
        return Err(Error::new(Code::Format, "the chain's ibss.raw is not a raw ARM image kloader can start"));
    }
    Ok(raw)
}

/// The keys tried before a password: the one given (`--ios-key`,
/// ORCHARD_IOS_KEY), then Orchard's key for this computer where there is
/// one. ssh adds the user's own default keys itself.
fn identities(cache: &Path) -> Vec<PathBuf> {
    let given = KEY.lock().expect("kloader key").clone().or_else(|| std::env::var_os("ORCHARD_IOS_KEY").map(PathBuf::from));
    let orchard = cache.join("private/ssh/id_ed25519");
    given.into_iter().chain(orchard.is_file().then_some(orchard)).filter(|p| p.is_file()).collect()
}

/// The ssh arguments for the device `udid`: through `exe usbmux-proxy`,
/// one master connection at `control`, the old algorithms iOS 6 to 9's
/// OpenSSH offers turned on, and either `identities` (keys only, no
/// prompt) or a password from SSH_ASKPASS (`password`).
pub fn ssh_args(exe: &Path, udid: &str, control: &Path, identities: &[PathBuf], password: bool) -> Vec<String> {
    let quoted = format!("'{}'", exe.display().to_string().replace('\'', "'\\''"));
    let mut args: Vec<String> = vec![
        "-T".into(),
        format!("-oProxyCommand={quoted} usbmux-proxy {SSH_PORT} {udid}"),
        format!("-oControlPath={}", control.display()),
        // Its host key is the device's own, made at the jailbreak; nothing is kept.
        "-oStrictHostKeyChecking=no".into(),
        "-oUserKnownHostsFile=/dev/null".into(),
        "-oLogLevel=ERROR".into(),
        "-oHostKeyAlgorithms=+ssh-rsa".into(),
        "-oPubkeyAcceptedAlgorithms=+ssh-rsa".into(),
        "-oServerAliveInterval=5".into(),
        "-oServerAliveCountMax=3".into(),
        "-oConnectTimeout=20".into(),
        "-oNumberOfPasswordPrompts=1".into(),
    ];
    if password {
        args.push("-oPreferredAuthentications=password,keyboard-interactive".into());
        args.push("-oPubkeyAuthentication=no".into());
    } else {
        args.push("-oBatchMode=yes".into());
        args.push("-oPreferredAuthentications=publickey".into());
        for key in identities {
            args.push("-i".into());
            args.push(key.display().to_string());
        }
    }
    args.push("root@iphone".into());
    args
}

/// The shell script that starts kloader on the device, detached (it ends
/// in a system sleep), and waits until it says its wakes are set. Only
/// `sh`, `cat`, `kill` and `sleep` are used: a fresh iOS 8 jailbreak
/// (EverPwnage) has no `nohup`, so a subshell ignores SIGHUP and execs
/// kloader, which keeps the ignored signal.
pub fn launch_script(dir: &str, wakes: &str) -> String {
    format!(
        "cd {dir} || exit 4\n\
         (trap '' HUP; exec ./kloader -w {wakes} ./ibss.bin) > kloader.log 2>&1 < /dev/null &\n\
         pid=$!\n\
         i=0\n\
         while [ $i -lt 30 ]; do\n\
         \x20 case \"$(cat kloader.log 2>/dev/null)\" in *'RTC wakes scheduled'*) echo {STARTED}; exit 0 ;; esac\n\
         \x20 if ! kill -0 $pid 2>/dev/null; then wait $pid; echo \"{EXITED} $?\"; cat kloader.log; exit 5; fi\n\
         \x20 sleep 1\n\
         \x20 i=$((i + 1))\n\
         done\n\
         echo {EXITED} slow; cat kloader.log; exit 6\n"
    )
}

/// What one ssh run gave.
struct Ran {
    /// The exit status; None when it did not end in time.
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// One master SSH connection to the device's server.
struct Ssh {
    dir: PathBuf,
    args: Vec<String>,
    password: bool,
}

impl Ssh {
    /// Signs in with keys, or with `password` when given.
    fn open(cache: &Path, udid: &str, password: Option<&str>) -> Result<std::result::Result<Ssh, String>> {
        // A short folder: the control socket's path must stay under 104 bytes.
        let dir = PathBuf::from(format!("/tmp/orchard-kdfu-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        if let Some(password) = password {
            // The password goes in a file only this user reads, never on a
            // command line.
            let secret = dir.join("password");
            std::fs::write(&secret, password)?;
            let askpass = dir.join("askpass");
            std::fs::write(&askpass, format!("#!/bin/sh\ncat '{}'\n", secret.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600))?;
                std::fs::set_permissions(&askpass, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        let exe = std::env::current_exe()?;
        let args = ssh_args(&exe, udid, &dir.join("ssh.sock"), &identities(cache), password.is_some());
        let ssh = Ssh { dir, args, password: password.is_some() };
        let mut master = ssh.command();
        master.args(["-oControlMaster=yes", "-oControlPersist=yes", "-N", "-f"]);
        let opened = Ssh::wait(master, None, Duration::from_secs(60))?;
        match opened.code {
            Some(0) => Ok(Ok(ssh)),
            _ => {
                let why = opened.stderr.trim().to_owned();
                drop(ssh);
                Ok(Err(if why.is_empty() { "the device's SSH server did not answer in time".into() } else { why }))
            }
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new("ssh");
        command.args(&self.args);
        if self.password {
            command
                .env("SSH_ASKPASS", self.dir.join("askpass"))
                .env("SSH_ASKPASS_REQUIRE", "force")
                .env("DISPLAY", std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into()));
        }
        command
    }

    fn wait(mut command: Command, stdin: Option<&[u8]>, most: Duration) -> Result<Ran> {
        let mut child = command.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| {
            Error::new(Code::NotFound, format!("ssh could not be started: {e}")).hint("install OpenSSH's client (ssh)")
        })?;
        if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
            let _ = pipe.write_all(data);
        }
        let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
        let reader = std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(pipe) = out.as_mut() {
                let _ = pipe.read_to_string(&mut text);
            }
            text
        });
        let until = Instant::now() + most;
        let code = loop {
            match child.try_wait()? {
                Some(status) => break status.code(),
                None if Instant::now() > until => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                None => std::thread::sleep(Duration::from_millis(100)),
            }
        };
        let mut stderr = String::new();
        if let Some(pipe) = err.as_mut() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        let stdout = reader.join().unwrap_or_default();
        Ok(Ran { code, stdout, stderr })
    }

    fn sh(&self, script: &str, stdin: Option<&[u8]>, most: Duration) -> Result<Ran> {
        let mut command = self.command();
        command.arg(script);
        Ssh::wait(command, stdin, most)
    }

    /// What `script` prints, byte for byte.
    fn bytes(&self, script: &str, most: Duration) -> Result<Vec<u8>> {
        let mut command = self.command();
        command.arg(script);
        let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let mut out = child.stdout.take().expect("piped");
        let reader = std::thread::spawn(move || {
            let mut data = Vec::new();
            out.read_to_end(&mut data).map(|_| data)
        });
        let until = Instant::now() + most;
        let done = loop {
            match child.try_wait()? {
                Some(status) => break status.success(),
                None if Instant::now() > until => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        };
        let data = reader.join().map_err(|_| fail("reading from the device ended early"))??;
        done.then_some(data).ok_or_else(|| fail("the device could not send them"))
    }

    fn must(&self, script: &str, what: &str, stdin: Option<&[u8]>) -> Result<()> {
        let ran = self.sh(script, stdin, Duration::from_secs(120))?;
        match ran.code {
            Some(0) => Ok(()),
            _ => Err(fail(format!("{what} failed on the device{}", if ran.stderr.trim().is_empty() { ".".into() } else { format!(": {}", ran.stderr.trim()) }))),
        }
    }
}

impl Drop for Ssh {
    fn drop(&mut self) {
        let mut close = self.command();
        close.args(["-O", "exit"]);
        let _ = Ssh::wait(close, None, Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Whether the device's SSH server sends its greeting over the cable.
fn ssh_answers(udid: &str) -> bool {
    let Ok(mut stream) = usbmux::connect(Path::new(usbmux::SOCKET), udid, SSH_PORT) else { return false };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut greeting = [0u8; 4];
    stream.read_exact(&mut greeting).is_ok() && &greeting == b"SSH-"
}

/// Asks `probe` every `step` until it says yes or `limit` has passed (the
/// last ask comes at or after the limit).
fn wait_until(limit: Duration, step: Duration, mut probe: impl FnMut() -> bool) -> bool {
    let since = Instant::now();
    loop {
        if probe() {
            return true;
        }
        if since.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(step.min(limit.saturating_sub(since.elapsed())));
    }
}

/// Whether ssh's complaint is the server turning the sign-in down.
pub fn refused(stderr: &str) -> bool {
    stderr.contains("Permission denied") || stderr.contains("Too many authentication failures")
}

/// What the launch script's output says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    Started,
    /// kloader ended before its wakes were set; `killed`: iOS killed it
    /// (a fresh boot kills newly copied ad-hoc binaries for a while).
    Exited { killed: bool, log: String },
    /// The connection went while it started: kloader took iOS down.
    Gone,
}

pub fn launch_result(code: Option<i32>, stdout: &str) -> Launch {
    if stdout.contains(STARTED) {
        return Launch::Started;
    }
    let log = stdout.lines().filter(|l| !l.starts_with(EXITED)).collect::<Vec<_>>().join("\n").trim().to_owned();
    let status = stdout.lines().find_map(|l| l.strip_prefix(EXITED)).map(str::trim);
    match (code, status) {
        // SIGKILL (Killed: 9): 128 + 9.
        (_, Some("137")) => Launch::Exited { killed: true, log },
        (Some(255) | None, None) => Launch::Gone,
        _ => Launch::Exited { killed: false, log },
    }
}

/// Takes the device running iOS with this UDID into kDFU: copies kloader
/// and `board`'s patched iBSS, and starts kloader. `password`: the one the
/// user typed now; else the one given before, after the keys.
/// Where the resize helper lives on the device.
const RESIZE_REMOTE: &str = "/private/var/root/resize-hfs-n42";
/// The Data filesystem size the N42 install windows were laid out for.
const N42_DATA_SIZE: &str = "3GiB";

/// A field of the helper's JSON line, as text.
fn json_field(text: &str, key: &str) -> Option<String> {
    let at = text.find(&format!("\"{key}\":"))? + key.len() + 3;
    let rest = &text[at..];
    let rest = rest.trim_start();
    if let Some(quoted) = rest.strip_prefix('"') {
        quoted.split('"').next().map(str::to_owned)
    } else {
        rest.split(|c: char| c == ',' || c == '}').next().map(|v| v.trim().to_owned())
    }
}

/// On an iPhone 5: makes room for the install before iOS is left. iOS's
/// Data filesystem goes down to 3 GiB through iOS itself (the helper's
/// `shrink`, `HFSIOC_RESIZE_VOLUME`); the install system then releases the
/// LwVM tail as iOS would. A table that is shrunk or released already is
/// left as it is. Never retried: on anything but `verified` the install
/// stops with the helper's journal.
fn make_room(ssh: &Ssh, say: &dyn Fn(&str)) -> Result<()> {
    let Some(helper) = RESIZE.lock().expect("resize helper").clone() else {
        return Ok(());
    };
    let data = std::fs::read(&helper).map_err(|e| fail(format!("the resize helper {}: {e}", helper.display())))?;
    say("Checking iOS's storage");
    let mut tries = 0;
    let plan = loop {
        tries += 1;
        ssh.must(&format!("cat > {RESIZE_REMOTE} && chmod 755 {RESIZE_REMOTE}"), "Copying the resize helper", Some(&data))?;
        let ran = ssh.sh(&format!("{RESIZE_REMOTE} plan --data-size {N42_DATA_SIZE}"), None, Duration::from_secs(120))?;
        match ran.code {
            Some(0) => break ran.stdout,
            // A fresh boot kills a newly copied binary for a while (Killed: 9).
            Some(137) if tries < 5 => std::thread::sleep(Duration::from_secs(15)),
            _ => return Err(fail(format!("the resize helper's plan failed: {}", ran.stderr.trim()))),
        }
    };
    let state = json_field(&plan, "state").unwrap_or_default();
    orchard_cache::note!("{} resize: plan state {state}", crate::install::stamp());
    match state.as_str() {
        "released" => {
            say("iOS's storage is released already");
            return Ok(());
        }
        "shrunk" => {
            // Linux can't read Data (iOS encrypts it): iOS checks the shrink
            // again, and only then may the install release Data's tail.
            let id = json_field(&plan, "shrinkPlanID").filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| fail("the resize helper gave no shrink plan for the shrunk Data"))?;
            let verified = ssh.sh(&format!("{RESIZE_REMOTE} verify-shrink --data-size {N42_DATA_SIZE} {id}"), None, Duration::from_secs(120))?;
            if json_field(&verified.stdout, "matches").as_deref() != Some("true") {
                return Err(fail(format!("iOS's shrunk Data does not check out: {}", verified.stdout.trim())));
            }
            confirmed(ssh)?;
            say("iOS's Data is 3 GiB already (iOS checked it)");
            return Ok(());
        }
        "original" => {}
        other => return Err(fail(format!("iOS's storage is in a state the installer does not change ({other}): {}", plan.trim()))),
    }
    if !*SHRINK_ALLOWED.lock().expect("shrink allowed") {
        return Err(fail("iOS's Data takes the whole flash; run the install again with --split to shrink it to 3 GiB first"));
    }
    let id = json_field(&plan, "shrinkPlanID").filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| fail("the resize helper gave no shrink plan"))?;
    say("Shrinking iOS's Data to 3 GiB (iOS does it)");
    let ran = ssh.sh(&format!("{RESIZE_REMOTE} shrink --data-size {N42_DATA_SIZE} {id}"), None, Duration::from_secs(3600))?;
    orchard_cache::note!("{} resize: shrink {}", crate::install::stamp(), ran.stdout.trim().replace('\n', " | "));
    if json_field(&ran.stdout, "state").as_deref() != Some("verified") {
        let status = ssh.sh(&format!("{RESIZE_REMOTE} status"), None, Duration::from_secs(60)).map(|r| r.stdout).unwrap_or_default();
        return Err(fail(format!("iOS's Data shrink did not finish as verified; nothing more is done. Its journal: {}", status.trim())));
    }
    let verified = ssh.sh(&format!("{RESIZE_REMOTE} verify-shrink --data-size {N42_DATA_SIZE} {id}; sync; sync"), None, Duration::from_secs(120))?;
    if json_field(&verified.stdout, "matches").as_deref() != Some("true") {
        return Err(fail(format!("the shrunk Data filesystem does not check out: {}", verified.stdout.trim())));
    }
    confirmed(ssh)?;
    say("iOS's Data is 3 GiB");
    Ok(())
}

/// Notes the partition table whose Data iOS has just checked: only that one
/// may the install cut to 3 GiB.
fn confirmed(ssh: &Ssh) -> Result<()> {
    let read = ssh.bytes(&format!("{RESIZE_REMOTE} headers"), Duration::from_secs(120))?;
    let (Some(table), Some(copy)) = (read.get(..4096), read.get(4096..8192)) else {
        return Err(fail("the partition table could not be read"));
    };
    orchard_formats::lwvm::parse(table, copy, None).map_err(|e| fail(format!("the partition table: {e}")))?;
    orchard_formats::lwvm::allow_n42_release(Some(table));
    Ok(())
}

pub fn enter(executor: &Executor, udid: &str, board: &str, ecid: &str, after: After, password: Option<String>, say: &dyn Fn(&str)) -> Outcome {
    match run(executor, udid, board, ecid, after, password, say) {
        Ok(outcome) => outcome,
        Err(e) => Outcome::Failed(e.to_string()),
    }
}

fn run(executor: &Executor, udid: &str, board: &str, ecid: &str, after: After, password: Option<String>, say: &dyn Fn(&str)) -> Result<Outcome> {
    // What iOS confirmed before was for that try.
    orchard_formats::lwvm::allow_n42_release(None);
    say("Preparing the patched iBSS");
    let ibss = ibss(executor, board, after)?;
    // The m1n1 that follows kDFU, while the phone is still in iOS: without
    // one that starts on the board (and, for a launch, starts the installed
    // system) the phone would only wait in kDFU or m1n1.
    if let After::M1n1(purpose) = after {
        say("Choosing m1n1");
        crate::ibss::arm_m1n1_ready(executor, board, Some(ecid), purpose)?;
        if let Some(from) = crate::ibss::chosen_m1n1() {
            say(&format!("m1n1: {from}"));
        }
    }
    let kloader = kloader()?;

    say("Connecting to iOS over the cable");
    if !ssh_answers(udid) {
        // A phone that just came up in iOS is on USB before sshd runs:
        // wait for it a while before saying it isn't there.
        say(SSH_WAITING);
        orchard_cache::note!("{} kloader: no SSH greeting yet; waiting up to {} s", crate::install::stamp(), SSH_WAIT.as_secs());
        if !wait_until(SSH_WAIT, Duration::from_secs(2), || ssh_answers(udid)) {
            return Ok(Outcome::Failed(format!(
                "no SSH server answered on the device's port 22 within {} s: install OpenSSH from Cydia and unlock the device",
                SSH_WAIT.as_secs()
            )));
        }
        say("iOS's SSH server answers");
    }
    if let Some(typed) = &password {
        set_password(Some(typed.clone()));
    }
    let cache = executor.cache().to_owned();
    // Keys first, unless a password was typed just now.
    let ssh = match password.is_none().then(|| Ssh::open(&cache, udid, None)).transpose()? {
        Some(Ok(ssh)) => ssh,
        _ => {
            // The password given or typed; else iOS's default, alpine, which
            // a jailbreak keeps until the person changes it. Only when that is
            // turned down is the person asked.
            let given = PASSWORD.lock().expect("kloader password").clone();
            let default = given.is_none();
            let known = given.unwrap_or_else(|| DEFAULT_PASSWORD.to_owned());
            match Ssh::open(&cache, udid, Some(&known))? {
                Ok(ssh) => ssh,
                Err(why) if refused(&why) && default => {
                    orchard_cache::note!("{} kloader: iOS turned down its default root password", crate::install::stamp());
                    return Ok(Outcome::NeedsPassword);
                }
                Err(why) if refused(&why) => {
                    set_password(None);
                    return Ok(Outcome::Refused("iOS didn't take the root password".into()));
                }
                Err(why) => return Ok(Outcome::Failed(format!("signing in over SSH: {why}"))),
            }
        }
    };

    if let Err(e) = make_room(&ssh, say) {
        return Ok(Outcome::Failed(e.to_string()));
    }

    // A fresh boot kills a newly copied binary for a while (Killed: 9):
    // copied anew and started again, for about a minute.
    let mut tries = 0;
    loop {
        tries += 1;
        say("Copying kloader and the patched iBSS");
        ssh.must(&format!("rm -rf {REMOTE_DIR} && mkdir -p {REMOTE_DIR} && chmod 700 {REMOTE_DIR}"), "Preparing the folder", None)?;
        ssh.must(&format!("cat > {REMOTE_DIR}/kloader && chmod 755 {REMOTE_DIR}/kloader"), "Copying kloader", Some(&kloader))?;
        ssh.must(&format!("cat > {REMOTE_DIR}/ibss.bin && chmod 644 {REMOTE_DIR}/ibss.bin"), "Copying the iBSS", Some(&ibss))?;
        say("Starting kloader");
        let ran = ssh.sh(&launch_script(REMOTE_DIR, WAKES), None, Duration::from_secs(60))?;
        orchard_cache::note!("{} kloader: {}", crate::install::stamp(), ran.stdout.trim().replace('\n', " | "));
        match launch_result(ran.code, &ran.stdout) {
            Launch::Started | Launch::Gone => {
                say("kloader runs: the device leaves iOS for kDFU");
                return Ok(Outcome::Launched);
            }
            Launch::Exited { killed: true, .. } if tries < 5 => std::thread::sleep(Duration::from_secs(15)),
            Launch::Exited { log, .. } => {
                let last = log.lines().last().unwrap_or("no output").to_owned();
                return Ok(Outcome::Failed(format!("kloader stopped before the device left iOS: {last}")));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ssh_server_is_waited_for_a_bounded_time() {
        // sshd starts a while after iOS shows up on USB: the third ask answers.
        let mut asked = 0;
        assert!(wait_until(Duration::from_secs(5), Duration::from_millis(1), || {
            asked += 1;
            asked == 3
        }));
        assert_eq!(asked, 3);
        // Never answering: given up once the limit has passed, not before.
        let since = Instant::now();
        let mut asked = 0;
        assert!(!wait_until(Duration::from_millis(50), Duration::from_millis(5), || {
            asked += 1;
            false
        }));
        assert!(since.elapsed() >= Duration::from_millis(50));
        assert!(asked > 1);
        assert!(SSH_WAIT >= Duration::from_secs(60) && SSH_WAIT <= Duration::from_secs(120));
    }

    #[test]
    fn the_helpers_json_fields_are_read() {
        let plan = r#"{"schemaVersion":1,"state":"original","shrinkPlanID":"93f7cc","releaseSafe":true}"#;
        assert_eq!(json_field(plan, "state").as_deref(), Some("original"));
        assert_eq!(json_field(plan, "shrinkPlanID").as_deref(), Some("93f7cc"));
        assert_eq!(json_field(plan, "releaseSafe").as_deref(), Some("true"));
        assert_eq!(json_field(plan, "missing"), None);
    }

    #[test]
    fn ssh_turns_on_the_old_algorithms_and_goes_through_usbmux() {
        let exe = Path::new("/Applications/Orchard Installer.app/Contents/MacOS/orchard");
        let keys = vec![PathBuf::from("/c/private/ssh/id_ed25519")];
        let args = ssh_args(exe, "0123456789abcdef0123456789abcdef01234567", Path::new("/tmp/k/ssh.sock"), &keys, false);
        assert_eq!(args[1], "-oProxyCommand='/Applications/Orchard Installer.app/Contents/MacOS/orchard' usbmux-proxy 22 0123456789abcdef0123456789abcdef01234567");
        for want in ["-oHostKeyAlgorithms=+ssh-rsa", "-oPubkeyAcceptedAlgorithms=+ssh-rsa", "-oBatchMode=yes", "-oPreferredAuthentications=publickey", "-oControlPath=/tmp/k/ssh.sock"] {
            assert!(args.iter().any(|a| a == want), "{want} in {args:?}");
        }
        assert!(args.windows(2).any(|w| w == ["-i", "/c/private/ssh/id_ed25519"]));
        assert_eq!(args.last().map(String::as_str), Some("root@iphone"));
        // With a password: no keys, no batch mode (askpass answers).
        let args = ssh_args(exe, "u", Path::new("/tmp/k/s"), &keys, true);
        assert!(args.iter().any(|a| a == "-oPubkeyAuthentication=no"));
        assert!(!args.iter().any(|a| a == "-oBatchMode=yes" || a == "-i"));
    }

    #[test]
    fn a_quote_in_the_programs_path_stays_one_word() {
        let args = ssh_args(Path::new("/x/it's/orchard"), "u", Path::new("/s"), &[], false);
        assert!(args[1].starts_with("-oProxyCommand='/x/it'\\''s/orchard' usbmux-proxy 22 u"), "{}", args[1]);
    }

    #[test]
    fn the_launch_runs_kloader_detached_with_the_wakes_first() {
        let script = launch_script(REMOTE_DIR, WAKES);
        assert!(script.contains("(trap '' HUP; exec ./kloader -w 12,20,30,45,60,90,150,240,420 ./ibss.bin) > kloader.log 2>&1 < /dev/null &"), "{script}");
        assert!(script.starts_with("cd /tmp/orchard-kdfu || exit 4\n"));
        assert!(script.contains("*'RTC wakes scheduled'*"), "waits for the patch's own line");
        assert!(!script.contains("grep"), "only sh builtins and coreutils");
        assert!(!script.contains("nohup"), "EverPwnage's iOS 8 has no nohup");
    }

    #[test]
    fn the_launch_result_is_read_from_its_output() {
        assert_eq!(launch_result(Some(0), "ORCHARD-KLOADER-STARTED\n"), Launch::Started);
        assert_eq!(launch_result(Some(5), "ORCHARD-KLOADER-EXITED 137\n"), Launch::Exited { killed: true, log: String::new() });
        assert_eq!(
            launch_result(Some(5), "ORCHARD-KLOADER-EXITED 3\norchard: RTC wake +12s failed: 0xe00002c1\n"),
            Launch::Exited { killed: false, log: "orchard: RTC wake +12s failed: 0xe00002c1".into() }
        );
        assert_eq!(launch_result(Some(255), ""), Launch::Gone, "kloader took iOS and the connection down");
        assert_eq!(launch_result(None, ""), Launch::Gone);
        assert!(matches!(launch_result(Some(6), "ORCHARD-KLOADER-EXITED slow\n"), Launch::Exited { killed: false, .. }));
    }

    #[test]
    fn executables_and_images_are_told_apart() {
        let mut thin = vec![0xce, 0xfa, 0xed, 0xfe, 12, 0, 0, 0, 9, 0, 0, 0];
        assert!(is_armv7_macho(&thin));
        thin[4] = 7; // x86
        assert!(!is_armv7_macho(&thin));
        let mut fat = vec![0xca, 0xfe, 0xba, 0xbe, 0, 0, 0, 2];
        fat.extend([0, 0, 0, 7].iter().chain([0; 16].iter()));
        fat.extend([0, 0, 0, 12].iter().chain([0; 16].iter()));
        assert!(is_armv7_macho(&fat));
        assert!(!is_armv7_macho(b"\x7fELF"));
        let mut ibss = vec![0u8; 0x2000];
        ibss[..4].copy_from_slice(&[0x0e, 0x00, 0x00, 0xea]);
        assert!(is_raw_arm_image(&ibss));
        assert!(!is_raw_arm_image(b"3gmI"), "an IMG3 is not what kloader takes");
    }

    #[test]
    fn kloader_is_a_file_or_the_folder_it_was_built_into() {
        let dir = std::env::temp_dir().join(format!("orchard-kloader-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(binary_at(&dir), None, "an empty folder");
        std::fs::write(dir.join("kloader"), b"x").unwrap();
        assert_eq!(binary_at(&dir), Some(dir.join("kloader")));
        assert_eq!(binary_at(&dir.join("kloader")), Some(dir.join("kloader")));
        assert_eq!(binary_at(&dir.join("missing")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_turned_down_sign_in_asks_for_the_password_again() {
        assert!(refused("root@iphone: Permission denied (publickey,password,keyboard-interactive)."));
        assert!(!refused("kex_exchange_identification: Connection closed by remote host"));
    }

    #[test]
    fn the_built_kloader_matches_the_built_ibss_contract() {
        use sha2::{Digest, Sha256};

        // The patch's success line is what the launch waits for.
        let patch = include_str!("../../../ios-kloader/orchard-wake.patch");
        assert!(patch.contains("orchard: RTC wakes scheduled"));
        assert!(patch.contains("if (argc == 4 && !strcmp(argv[1], \"-w\"))"));
        assert!(is_armv7_macho(EMBEDDED));
        assert_eq!(EMBEDDED.len(), 53_312);
        let actual: String = Sha256::digest(EMBEDDED).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(actual, EMBEDDED_SHA256);
    }
}
