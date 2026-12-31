//! The checkra1n access route, for iOS 12 to 14: checkra1n starts iOS from
//! DFU mode, and every checkra1n start runs an SSH server inside iOS
//! (dropbear, port 44, root). Over the cable one SSH connection then
//!
//!   1. removes what an interrupted earlier session left behind,
//!   2. copies the app and its helper to `/private/var/ResizeAPFS`,
//!   3. has the helper put the app on the Home Screen,
//!   4. runs the helper as root while the person resizes in the app,
//!   5. afterwards stops the helper and takes the app off again, once the
//!      helper says no resize runs.
//!
//! The app may restart the device (after renaming iOS's update snapshot to
//! orig-fs, as checkra1n's Install Cydia does); the session then starts over
//! with checkra1n.
//!
//! Everything goes to the data partition, never the system partition, and
//! only `sh`, `mkdir`, `cat`, `chmod`, `rm` and `kill` are used on the
//! device. The sequence and the device-side commands are resize-apfs's
//! `scripts/checkra1n_route.py`.
use crate::exec::Executor;
use crate::resize_app::Older;
use crate::usbmux;
use orchard_cache::{Code, Error, Result};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Root-owned and readable by everyone (the app runs as mobile), on the
/// data partition. The helper accepts only an app directly in this folder.
const SESSION: &str = "/private/var/ResizeAPFS";
const APP: &str = "/private/var/ResizeAPFS/ResizeAPFS.app";
const HELPER: &str = "/private/var/ResizeAPFS/resize-helper";
const PIDFILE: &str = "/private/var/ResizeAPFS/helper.pid";
const HELPER_LOG: &str = "/private/var/ResizeAPFS/helper.log";
/// Where earlier releases put them.
const OLD_APP: &str = "/Applications/ResizeAPFS.app";
const OLD_SESSION: &str = "/var/root/ResizeAPFS/session";
/// Temporary probe file on the data partition: before the first unlock after
/// a checkra1n start, iOS keeps `/private/var` locked and refuses writes with
/// `Operation not permitted` even though checkra1n's SSH server already answers.
const UNLOCK_PROBE: &str = "/private/var/.orchard-unlock-check";
const SSH_PORT: u16 = 44;
/// checkra1n's SSH server takes root with iOS's default password.
const PASSWORD: &str = "alpine";
/// checkra1n's own run, then iOS's start until its SSH server answers.
const BOOT: Duration = Duration::from_secs(120 + 300);
/// How long to wait for the first unlock once checkra1n's SSH server answers.
const UNLOCK_WAIT: Duration = Duration::from_secs(300);
const UNLOCK_POLL: Duration = Duration::from_secs(2);
/// How long checkra1n may say nothing more after an error before the start
/// counts as failed: after "Timed out in state 1" it waits on with the
/// device in DFU mode and never tries again (orchard#416).
const SILENT_AFTER_ERROR: Duration = Duration::from_secs(60);

fn fail(message: impl Into<String>) -> Error {
    Error::new(Code::Refused, message.into())
}

/// The A7's chip file (`soc`): checkra1n's Linux build doesn't support it
/// officially, though it often works, so the route keeps trying there.
const A7: &str = "s5l8960x";
const LINUX_A7: &str = "checkra1n's Linux build doesn't support A7 devices officially. If it keeps failing, run this step from a Mac; the rest of the install works from Linux.";

/// A failed start on a chip with `soc`, with one more line under it on a
/// Linux host for an A7 device; any other failure stays as it is.
fn on_host(mut error: Error, soc: &str, linux: bool) -> Error {
    if linux && soc == A7 {
        error.hint = Some(match error.hint.take() {
            Some(hint) => format!("{hint}\n{LINUX_A7}"),
            None => LINUX_A7.to_owned(),
        });
    }
    error
}

/// checkra1n's start on the device, and the SSH connection it brings; a
/// failure of either says what helps on this host.
fn start(executor: &Executor, soc: &str, ecid: Option<&str>) -> Result<(String, Ssh)> {
    let started = start_ios(executor, ecid).and_then(|udid| Ssh::open(&udid).map(|ssh| (udid, ssh)));
    started.map_err(|e| on_host(e, soc, cfg!(target_os = "linux")))
}

/// The devices running iOS on USB, by their UDIDs.
fn udids() -> Result<Vec<String>> {
    Ok(usbmux::devices(Path::new(usbmux::SOCKET))?.into_iter().filter(|d| d.usb).map(|d| d.udid).collect())
}

/// Whether checkra1n's SSH server greets on this device.
fn greets(udid: &str) -> bool {
    let Ok(mut stream) = usbmux::connect(Path::new(usbmux::SOCKET), udid, SSH_PORT) else { return false };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut greeting = [0u8; 4];
    stream.read_exact(&mut greeting).is_ok() && &greeting == b"SSH-"
}

/// The device whose SSH server sends its greeting over the cable: that, not
/// checkra1n's exit, is the start having worked (its command line goes on
/// waiting for the next DFU device).
///
/// With the target's ECID (`ecid`), other devices running iOS may stay
/// connected: only the device that tells this ECID over lockdown is asked
/// for the greeting, and nothing is sent to port 44 of any other. Without
/// an ECID there must be one device running iOS, as before.
fn ssh_answers(ecid: Option<&str>) -> Result<Option<String>> {
    let mut usb = udids()?;
    let udid = match ecid {
        Some(wanted) => {
            let is = |udid: &String| {
                crate::lockdown::ask(Path::new(usbmux::SOCKET), udid).ok().and_then(|a| a.ecid).is_some_and(|e| crate::ecid_key(&e) == crate::ecid_key(wanted))
            };
            usb.into_iter().find(is)
        }
        None => match usb.len() {
            0 => None,
            1 => Some(usb.remove(0)),
            _ => return Err(fail("more than one device running iOS is connected; connect only the one to resize, or name it with --ecid")),
        },
    };
    Ok(udid.filter(|u| greets(u)))
}

/// The modes checkra1n takes a device in, or starts it from.
fn checkra1n_takes(mode: orchard_usb::Mode) -> bool {
    matches!(mode, orchard_usb::Mode::Dfu | orchard_usb::Mode::Recovery | orchard_usb::Mode::Pongo)
}

/// The target's port in `listing`, what it is known by in the modes that
/// don't tell an ECID: the device in DFU mode with `ecid`, or, without an
/// ECID, the one device checkra1n could take (the target, as the route
/// has always required one there).
fn target_port(listing: &[orchard_usb::Device], ecid: Option<&str>) -> Option<String> {
    match ecid {
        Some(e) => listing
            .iter()
            .find(|d| d.mode == orchard_usb::Mode::Dfu && d.identity.ecid.as_deref().is_some_and(|k| crate::ecid_key(k) == crate::ecid_key(e)))
            .map(|d| d.location.clone()),
        None => {
            let mut takeable = listing.iter().filter(|d| checkra1n_takes(d.mode));
            match (takeable.next(), takeable.next()) {
                (Some(d), None) => Some(d.location.clone()),
                _ => None,
            }
        }
    }
}

/// Other devices in `listing` checkra1n would take or disturb: it has no
/// way to be told which device it is for, and goes for any in DFU mode.
/// Recovery mode and Pongo count too (it starts devices from there). `ecid`
/// and `at` (the target's port) say which one is ours; the target itself is
/// never counted.
fn in_the_way(listing: &[orchard_usb::Device], ecid: Option<&str>, at: Option<&str>) -> Vec<String> {
    let ours = |d: &orchard_usb::Device| match (d.identity.ecid.as_deref(), ecid) {
        (Some(a), Some(b)) => crate::ecid_key(a) == crate::ecid_key(b),
        _ => at.is_some_and(|at| d.location == at),
    };
    listing
        .iter()
        .filter(|d| checkra1n_takes(d.mode) && !ours(d))
        .map(|d| format!("{} in {} mode at {}", d.product.clone().unwrap_or_else(|| "a device".into()), d.mode.as_str(), d.location))
        .collect()
}

/// [`in_the_way`], on the devices on USB now.
fn in_checkra1ns_way(ecid: Option<&str>, at: Option<&str>) -> Vec<String> {
    in_the_way(&orchard_usb::list().unwrap_or_default(), ecid, at)
}

/// usbmuxd is not running: on Linux it may start only once iOS is on USB.
fn not_running(error: &Error) -> bool {
    error.code == Code::NotFound
}

/// checkra1n 0.12.4 for macOS is an Intel program: on Apple silicon it
/// needs Rosetta, and without it macOS refuses to start it ("Bad CPU type").
fn spawn_error(error: std::io::Error) -> Error {
    if cfg!(target_os = "macos") && error.raw_os_error() == Some(86) {
        return fail("checkra1n needs Rosetta on this Mac. Install it with: softwareupdate --install-rosetta --agree-to-license");
    }
    error.into()
}

/// checkra1n's last error, when it is its last word: "checkra1n: Timed out
/// in state 1, …", or a USB permission timeout when it was refused the
/// device (usb_node.rs). None while it carries on after its errors.
fn last_word(log: &str) -> Option<Error> {
    let line = crate::chain::strip_ansi(log.lines().rev().find(|l| !l.trim().is_empty())?);
    let message = line.split("<Error>").nth(1)?.trim_start_matches(':').trim();
    let failed = fail(format!("checkra1n: {message}"));
    Some(if cfg!(target_os = "linux") && crate::usb_node::refused_in(log) { crate::usb_node::refused("checkra1n", &failed) } else { failed })
}

/// Why a start that ran out of time failed: checkra1n's own last error over
/// usbmuxd's absence (iOS never started, so nothing started usbmuxd), else
/// that, else that the SSH server did not come up.
fn timed_out(log: &str, usbmuxd_down: Option<Error>) -> Error {
    last_word(log).or(usbmuxd_down).unwrap_or_else(|| fail("checkra1n's SSH server did not come up. Unlock the device; if it stays in iOS without the checkra1n app, start again"))
}

/// Runs checkra1n until the device's SSH server answers, and returns the
/// device's UDID.
fn start_ios(executor: &Executor, ecid: Option<&str>) -> Result<String> {
    // The target's port: what it is known by in the modes that don't tell
    // an ECID. Without it, the target would count as a device in the way.
    let at = target_port(&orchard_usb::list().unwrap_or_default(), ecid);
    // checkra1n takes any device in DFU mode: it only starts once ours is
    // the only one it could take. Others are waited for, a minute at most.
    let clear = Instant::now() + Duration::from_secs(60);
    loop {
        let others = in_checkra1ns_way(ecid, at.as_deref());
        if others.is_empty() {
            break;
        }
        if Instant::now() > clear {
            return Err(fail(format!("checkra1n would also take another device ({}); it can't be told which one to start. Start again once that device has left DFU and recovery mode", others.join(", "))));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    // 0.12.4: the build whose start brings its loader and SSH server.
    // checkra1n is run from here, not through the host's tools: none in a demo.
    orchard_device::host::refused_in_demo("checkra1n")?;
    let (pin, release) = crate::flags::checkra1n_jailbreak_pin().ok_or_else(|| Error::new(Code::NotFound, "checkra1n publishes no build for this computer"))?;
    let checkra1n = executor.palera1n(pin, release)?;
    let (log, log_path) = executor.log_file("checkra1n")?;
    let mut command = Command::new(&checkra1n);
    // Verbose: it says when the device drops off after the exploit, which
    // the USB port reset goes by.
    command.args(["--cli", "--verbose-logging"]).stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    // Resolved while the device is in DFU mode: its node goes away after.
    let reset_off = crate::flags::port_reset().is_some_and(|w| w.is_zero());
    let in_dfu: Vec<_> = orchard_usb::list().map(|all| all.into_iter().filter(|d| d.mode == orchard_usb::Mode::Dfu).collect()).unwrap_or_default();
    // Linux: a device that has just entered DFU mode may not be open to this
    // account yet; checkra1n 0.12.4 doesn't try again when refused.
    if let [device] = in_dfu.as_slice() {
        crate::usb_node::wait_accessible(&device.location)?;
        crate::usb_node::old_scheme(&device.location);
    }
    let replug = match in_dfu.as_slice() {
        [device] if !reset_off => crate::replug::port_control(&device.location, Path::new("/sys/bus/usb/devices")).map(|c| crate::replug::Watcher::start(log_path.clone(), c)),
        _ => None,
    };
    // "Keep CPU cores busy": checkra1n on a core of its own, the others
    // busy, as for every tool that enters through DFU mode.
    let busy = crate::busy::plan().map(|(core, others)| {
        crate::busy::pin(&mut command, core);
        crate::busy::Busy::start(&others)
    });
    // Its lines into the run log while it runs, as palera1n's.
    let follow = crate::chain::Follow::start(log_path.clone(), "checkra1n".to_owned());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            follow.finish();
            return Err(spawn_error(e));
        }
    };
    let until = Instant::now() + BOOT;
    let read_log = || std::fs::read(&log_path).map(|t| String::from_utf8_lossy(&t).into_owned()).unwrap_or_default();
    let (mut seen, mut changed) = (0usize, Instant::now());
    // Once checkra1n says it is done with our device it is stopped: left
    // running, it waits for the next device in DFU mode and takes it.
    let mut done = false;
    let mut ticks = 0u32;
    let outcome = loop {
        std::thread::sleep(Duration::from_secs(1));
        ticks += 1;
        if !done {
            // Another device came into its reach while it runs: stop it at once.
            let others = in_checkra1ns_way(ecid, at.as_deref());
            if !others.is_empty() {
                break Err(fail(format!("another device came into DFU or recovery mode while checkra1n ran ({}); checkra1n was stopped so that it does not start that one", others.join(", "))));
            }
            if std::fs::read_to_string(&log_path).is_ok_and(|l| l.contains("All Done")) {
                done = true;
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        if ticks % 3 != 0 {
            continue;
        }
        let usbmuxd_down = match ssh_answers(ecid) {
            Ok(Some(udid)) => break Ok(udid),
            Err(e) if !not_running(&e) => break Err(e),
            waiting => waiting.err(),
        };
        if !done {
            if let Ok(Some(status)) = child.try_wait() {
                if !status.success() {
                    // Its own last error (and who took the device, if that was it).
                    let text = read_log();
                    let failed = last_word(&text).unwrap_or_else(|| fail(format!("checkra1n failed ({status}); its log: {}", log_path.display())));
                    break Err(crate::usb_node::taken("checkra1n", at.as_deref(), &text, failed));
                }
            }
        }
        let text = read_log();
        if text.len() != seen {
            (seen, changed) = (text.len(), Instant::now());
        }
        if changed.elapsed() >= SILENT_AFTER_ERROR {
            if let Some(failed) = last_word(&text) {
                break Err(crate::usb_node::taken("checkra1n", at.as_deref(), &text, failed));
            }
        }
        if Instant::now() > until {
            break Err(crate::usb_node::taken("checkra1n", at.as_deref(), &text, timed_out(&text, usbmuxd_down)));
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    follow.finish();
    if let Some(busy) = busy {
        busy.finish();
    }
    if let Some(replug) = replug {
        replug.finish();
    }
    outcome
}

/// What one command on the device gave.
struct Ran {
    /// The exit status; None when the command did not end in time.
    code: Option<i32>,
    stderr: String,
}

/// One SSH connection to the device's server, used for every command
/// (ControlMaster).
struct Ssh {
    dir: PathBuf,
    base: Vec<String>,
}

impl Ssh {
    fn open(udid: &str) -> Result<Ssh> {
        // A short folder: the control socket's path must stay under 104 bytes.
        let dir = PathBuf::from(format!("/tmp/orchard-resize-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let askpass = dir.join("askpass");
        std::fs::write(&askpass, format!("#!/bin/sh\necho {PASSWORD}\n"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
            std::fs::set_permissions(&askpass, std::fs::Permissions::from_mode(0o700))?;
        }
        let me = std::env::current_exe()?;
        let proxy = format!("'{}' usbmux-proxy {SSH_PORT} {udid}", me.display().to_string().replace('\'', "'\\''"));
        let base: Vec<String> = [
            "-T",
            &format!("-oProxyCommand={proxy}"),
            &format!("-oControlPath={}", dir.join("ssh.sock").display()),
            "-oPreferredAuthentications=password,keyboard-interactive",
            "-oPubkeyAuthentication=no",
            // Each checkra1n start may present a new host key; nothing is saved.
            "-oStrictHostKeyChecking=no",
            "-oUserKnownHostsFile=/dev/null",
            "-oLogLevel=ERROR",
            "-oServerAliveInterval=15",
            "-oConnectTimeout=20",
            "root@iphone",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let ssh = Ssh { dir, base };
        let mut master = ssh.command();
        master.args(["-oControlMaster=yes", "-oControlPersist=yes", "-N", "-f"]);
        let opened = Ssh::wait(master, None, Duration::from_secs(60))?;
        match opened.code {
            Some(0) => Ok(ssh),
            _ => Err(fail(format!("checkra1n's SSH server did not accept the connection: {}", opened.stderr.trim()))),
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new("ssh");
        command
            .args(&self.base)
            .env("SSH_ASKPASS", self.dir.join("askpass"))
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env("DISPLAY", std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into()));
        command
    }

    fn wait(mut command: Command, stdin: Option<&[u8]>, most: Duration) -> Result<Ran> {
        let mut child = command.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
        // Read on the side: a ProxyCommand that outlives a stopped ssh keeps
        // the pipe open, and what was said must not wait for it.
        let (said_tx, said_rx) = std::sync::mpsc::channel();
        if let Some(mut pipe) = child.stderr.take() {
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = pipe.read_to_string(&mut text);
                let _ = said_tx.send(text);
            });
        }
        let said = |wait: Duration| said_rx.recv_timeout(wait).unwrap_or_default();
        if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
            // The device reads as it writes: a write error is the command's to report.
            let _ = pipe.write_all(data);
        }
        let until = Instant::now() + most;
        let code = loop {
            match child.try_wait()? {
                Some(status) => break status.code(),
                None if Instant::now() > until => {
                    let _ = child.kill();
                    let _ = child.wait();
                    // That it was stopped, and what ssh said until then.
                    let text = said(Duration::from_secs(2));
                    let text = text.trim();
                    let stderr = format!("no answer within {} s{}", most.as_secs(), if text.is_empty() { String::new() } else { format!(" ({text})") });
                    return Ok(Ran { code: None, stderr });
                }
                None => std::thread::sleep(Duration::from_millis(100)),
            }
        };
        Ok(Ran { code, stderr: said(Duration::from_secs(5)) })
    }

    /// Runs `script` on the device.
    fn sh(&self, script: &str, stdin: Option<&[u8]>, most: Duration) -> Result<Ran> {
        let mut command = self.command();
        command.arg(script);
        Ssh::wait(command, stdin, most)
    }

    /// The same, and a failure is an error naming `what`.
    fn must(&self, script: &str, what: &str, stdin: Option<&[u8]>) -> Result<()> {
        let ran = self.sh(script, stdin, Duration::from_secs(300))?;
        match ran.code {
            Some(0) => Ok(()),
            _ => Err(fail(format!("{what} failed on the device{}", if ran.stderr.trim().is_empty() { ".".into() } else { format!(": {}", ran.stderr.trim()) }))),
        }
    }

    fn put(&self, data: &[u8], remote: &str, mode: u32) -> Result<()> {
        let name = remote.rsplit('/').next().unwrap_or(remote);
        self.must(&format!("cat > {} && chmod {mode:o} {}", quote(remote), quote(remote)), &format!("Copying {name}"), Some(data))
    }
}

impl Drop for Ssh {
    fn drop(&mut self) {
        let mut close = self.command();
        close.args(["-O", "exit"]);
        let _ = Ssh::wait(close, None, Duration::from_secs(30));
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Executables and libraries: a release ZIP carries no execute bits.
fn is_macho(data: &[u8]) -> bool {
    matches!(data.get(..4), Some([0xcf, 0xfa, 0xed, 0xfe] | [0xce, 0xfa, 0xed, 0xfe] | [0xca, 0xfe, 0xba, 0xbe] | [0xca, 0xfe, 0xba, 0xbf]))
}

/// Undoes a session that ended before its cleanup, in `folder` with its app
/// at `app`. Safe when there is none.
fn leftover(folder: &str, app: &str) -> String {
    let (pidfile, helper) = (format!("{folder}/helper.pid"), format!("{folder}/resize-helper"));
    format!(
        "if [ -f {pidfile} ]; then kill \"$(cat {pidfile})\" 2>/dev/null; rm -f {pidfile}; fi; \
         if [ -x {helper} ] && [ -d {app} ]; then {helper} --unregister-app {app}; fi; rm -rf {app} {folder}"
    )
}

/// Whether a resize the helper started still runs: false only when the
/// helper clearly says none does; None when the device could not be asked.
/// The helper outlives a dropped connection, so silence is not "done".
fn busy(ssh: &Ssh) -> Result<Option<bool>> {
    Ok(match ssh.sh(&format!("{HELPER} --operation-active"), None, Duration::from_secs(45))?.code {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    })
}

/// The last lines of a helper's own log on the device, into the run log,
/// before its folder goes: what it said before it stopped or died is the
/// cause a lost helper leaves nowhere else.
fn keep_log(ssh: &Ssh, path: &str, who: &str) {
    match ssh.sh(&format!("[ -f {path} ] && tail -n 40 {path} 1>&2"), None, Duration::from_secs(20)) {
        Ok(ran) if ran.code == Some(0) => {
            for line in ran.stderr.lines().filter(|l| !l.trim().is_empty()) {
                orchard_cache::note!("{} {who}: {line}", crate::install::stamp());
            }
        }
        Ok(ran) => orchard_cache::note!("{} {who}: its log could not be read ({})", crate::install::stamp(), if ran.stderr.trim().is_empty() { "none on the device".to_owned() } else { ran.stderr.trim().to_owned() }),
        Err(e) => orchard_cache::note!("{} {who}: its log could not be read ({e})", crate::install::stamp()),
    }
}

/// How taking the app off went.
enum Left {
    Removed,
    /// A resize is running: nothing was stopped.
    Busy,
    /// The device did not answer: nothing was stopped, or the next try
    /// finds the helper stopped and removes the app then.
    Unanswered,
}

/// Stops the helper and removes the app, unless a resize runs by then: the
/// device asks the helper again first, so nothing is stopped mid-resize.
fn finish(ssh: &Ssh) -> Result<Left> {
    let stop = format!(
        "if {HELPER} --operation-active; then exit 3; fi; \
         if [ -f {PIDFILE} ]; then pid=\"$(cat {PIDFILE})\"; kill \"$pid\" 2>/dev/null; i=0; \
         while kill -0 \"$pid\" 2>/dev/null && [ $i -lt 20 ]; do sleep 1; i=$((i+1)); done; \
         kill -9 \"$pid\" 2>/dev/null; rm -f {PIDFILE}; fi"
    );
    match ssh.sh(&stop, None, Duration::from_secs(90))?.code {
        Some(0) => {}
        Some(3) => return Ok(Left::Busy),
        _ => return Ok(Left::Unanswered),
    }
    keep_log(ssh, HELPER_LOG, "resize helper");
    let removed = ssh.sh(&format!("{HELPER} --unregister-app {APP}; rm -rf {SESSION}"), None, Duration::from_secs(90))?;
    match removed.code {
        Some(0) => Ok(Left::Removed),
        // SSH itself failed, or no answer in time.
        Some(255) | None => Ok(Left::Unanswered),
        Some(_) => Err(fail(format!("Removing the app failed on the device: {}", removed.stderr.trim()))),
    }
}

/// The installer's companion on a device checkra1n started, for the
/// window's split: its helper alone, in a folder of its own, taken off
/// again with [`Companion::remove`]. The window shows what the device would.
pub struct Companion {
    ssh: Ssh,
    pub udid: String,
    /// The token its helper takes.
    pub token: String,
}

const COMPANION: &str = "/private/var/OrchardCompanion";

/// Whether a device command failed because iOS still keeps the data partition
/// locked before the first unlock (`EPERM`).
fn write_locked(ran: &Ran) -> bool {
    ran.code != Some(0) && ran.stderr.to_ascii_lowercase().contains("operation not permitted")
}

/// Shell command that writes two bytes to `path` and removes it again:
/// creating an empty file can succeed while writing its data fails with
/// `Operation not permitted` before the first unlock. Removes any empty stub
/// left behind on failure.
fn unlock_probe_script(path: &str) -> String {
    let p = quote(path);
    format!("rm -f {p}; if (echo x > {p}); then rm -f {p}; else rc=$?; rm -f {p} 2>/dev/null; exit $rc; fi")
}

/// Waits until `probe` succeeds (the data partition accepts writes), calling
/// `on_locked` once the first time `probe` reports `Operation not permitted`.
/// Stops early if `restarted` becomes true, if `probe` fails for another
/// reason, or once `limit` has elapsed.
fn wait_for_unlock(
    mut probe: impl FnMut() -> Result<Ran>,
    mut restarted: impl FnMut() -> bool,
    mut on_locked: impl FnMut(),
    mut sleep: impl FnMut(Duration),
    limit: Duration,
    poll: Duration,
) -> Result<()> {
    let until = Instant::now() + limit;
    let mut told = false;
    loop {
        let ran = probe()?;
        if ran.code == Some(0) {
            return Ok(());
        }
        if !write_locked(&ran) {
            if restarted() {
                return Err(fail("the device restarted without checkra1n while waiting to unlock"));
            }
            return Err(fail(format!(
                "Checking whether the device is unlocked failed on the device{}",
                if ran.stderr.trim().is_empty() { ".".into() } else { format!(": {}", ran.stderr.trim()) }
            )));
        }
        if restarted() {
            return Err(fail("the device restarted without checkra1n while waiting to unlock"));
        }
        if !told {
            on_locked();
            told = true;
        }
        if Instant::now() >= until {
            return Err(
                fail("the device stayed locked and refused writes to its data partition")
                    .hint("Unlock the device when the Lock Screen appears, or turn off its passcode in Settings before installing."),
            );
        }
        sleep(poll);
    }
}

/// Waits until the device's data partition accepts writes after checkra1n
/// starts iOS. With a passcode set, checkra1n's SSH server answers before the
/// first unlock, while writes under `/private/var` still fail with
/// `Operation not permitted` (tools#277).
fn wait_unlocked(ssh: &Ssh, udid: &str, on_locked: impl FnMut()) -> Result<()> {
    let script = unlock_probe_script(UNLOCK_PROBE);
    wait_for_unlock(
        || ssh.sh(&script, None, Duration::from_secs(30)),
        || checkra1n_gone(udid),
        on_locked,
        std::thread::sleep,
        UNLOCK_WAIT,
        UNLOCK_POLL,
    )
}

/// Starts iOS on the device in DFU mode, on a chip with `soc`, with
/// checkra1n and the companion's `helper` there, taking `token` and saying
/// `system` for what is installed. With `ecid`, only that device is started.
pub fn companion(executor: &Executor, soc: &str, ecid: Option<&str>, helper: &[u8], token: &str, system: &str) -> Result<Companion> {
    let (udid, ssh) = start(executor, soc, ecid)?;
    wait_unlocked(&ssh, &udid, || {
        orchard_cache::note!("{} checkra1n: data partition is locked; waiting for the device to be unlocked", crate::install::stamp());
    })?;
    let (program, pidfile) = (format!("{COMPANION}/orchard-companion"), format!("{COMPANION}/helper.pid"));
    ssh.must(
        &format!("if [ -f {pidfile} ]; then kill \"$(cat {pidfile})\" 2>/dev/null; fi; rm -rf {COMPANION}; umask 077; mkdir -p {COMPANION}"),
        "Preparing the helper's folder",
        None,
    )?;
    ssh.put(helper, &program, 0o755)?;
    // Detached from the connection, as the resize helper is: a device that
    // sleeps must not take a running split with it.
    ssh.must(
        &format!(
            "cd /; trap '' HUP; {program} --state-dir {COMPANION} --token {token} --system {} </dev/null >{COMPANION}/helper.out 2>&1 & echo $! > {pidfile}",
            quote(&system.replace(' ', "%20"))
        ),
        "Starting the helper",
        None,
    )?;
    Ok(Companion { ssh, udid, token: token.to_owned() })
}

impl Companion {
    /// Stops the helper and removes its folder.
    pub fn remove(&self) -> Result<()> {
        keep_log(&self.ssh, &format!("{COMPANION}/helper.out"), "companion helper");
        let pidfile = format!("{COMPANION}/helper.pid");
        self.ssh.must(&format!("if [ -f {pidfile} ]; then kill \"$(cat {pidfile})\" 2>/dev/null; fi; rm -rf {COMPANION}"), "Removing the helper", None)
    }
}

/// What the person said, or that they need not say anything.
pub enum Asked {
    /// They have finished: the app comes off the device.
    Done,
    /// The device restarted without checkra1n while they were asked.
    Restarted,
}

/// What a device that restarted is told: the app restarts it after renaming
/// iOS's update snapshot to orig-fs, and only a new checkra1n start brings
/// the app back to remove it.
const RESTARTED: &str = "The device restarted, as the app said it would. Put it in DFU mode: checkra1n starts it again, and Resize APFS then offers to remove orig-fs.";

/// The device runs iOS but refuses checkra1n's SSH port: it restarted
/// without checkra1n. A device that is not listed (restarting, unplugged)
/// or does not answer (locked) is not that, or not yet.
fn checkra1n_gone(udid: &str) -> bool {
    let listed = usbmux::devices(Path::new(usbmux::SOCKET))
        .map(|devices| devices.iter().any(|d| d.usb && d.udid.replace('-', "") == udid.to_ascii_lowercase().replace('-', "")))
        .unwrap_or(false);
    listed && refused(&usbmux::connect(Path::new(usbmux::SOCKET), udid, SSH_PORT))
}

/// Whether a connection to a device listed a moment ago was refused: "not
/// found" is then the port, not the device. A locked device times out instead.
fn refused<T>(connected: &Result<T>) -> bool {
    matches!(connected, Err(e) if e.code == Code::NotFound)
}

/// Starts iOS on the device in DFU mode with checkra1n, puts the app there
/// for one session, and takes it off again once `done` returns `Done`:
/// `done` waits for the person to say they have finished, watching `gone`
/// meanwhile, and is asked again when a resize still runs. A device that
/// restarts without checkra1n (after the app renamed iOS's snapshot) starts
/// over with checkra1n. `soc` is the device's chip; `say` is told each step.
pub fn run(executor: &Executor, soc: &str, app: &Older, say: &dyn Fn(&str), done: &mut dyn FnMut(&dyn Fn() -> bool) -> Result<Asked>) -> Result<()> {
    if !app.app.iter().any(|(path, _)| path == "ResizeAPFS") {
        return Err(Error::new(Code::Format, "the release's app for iOS 12 to 14 has no executable"));
    }
    loop {
        match round(executor, soc, app, say, done)? {
            Asked::Done => return Ok(()),
            Asked::Restarted => say(RESTARTED),
        }
    }
}

/// One checkra1n start and one session.
fn round(executor: &Executor, soc: &str, app: &Older, say: &dyn Fn(&str), done: &mut dyn FnMut(&dyn Fn() -> bool) -> Result<Asked>) -> Result<Asked> {
    say("Starting iOS with checkra1n");
    let (udid, ssh) = start(executor, soc, None)?;
    wait_unlocked(&ssh, &udid, || say("The device is locked. Unlock it so Resize APFS can be copied."))?;
    say("iOS is up; copying Resize APFS");
    ssh.must(&format!("{}; {}", leftover(OLD_SESSION, OLD_APP), leftover(SESSION, APP)), "Removing an earlier session", None)?;
    // 755: the app runs as mobile and must read its bundle; the helper trusts
    // it only while nobody but root can change it.
    ssh.must(&format!("umask 022; mkdir -p {SESSION} && chmod 755 {SESSION}"), "Preparing the session folder", None)?;
    ssh.put(&app.helper, HELPER, 0o755)?;
    let mut folders: Vec<String> = vec![APP.to_owned()];
    for (path, _) in &app.app {
        let mut at = String::new();
        for part in path.split('/').collect::<Vec<_>>().split_last().map(|(_, parents)| parents).unwrap_or_default() {
            at = format!("{at}/{part}");
            let folder = format!("{APP}{at}");
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
    }
    ssh.must(&format!("umask 022; mkdir -p {}", folders.iter().map(|f| quote(f)).collect::<Vec<_>>().join(" ")), "Creating the app folder", None)?;
    for (path, data) in &app.app {
        ssh.put(data, &format!("{APP}/{path}"), if is_macho(data) { 0o755 } else { 0o644 })?;
    }
    ssh.must(&format!("{HELPER} --register-app {APP}"), "Adding the app to the Home Screen", None)?;
    // Detached from the connection: a locked device that sleeps stops
    // answering, and that must not take the helper, and a running resize,
    // with it.
    ssh.must(
        &format!("cd /; trap '' HUP; {HELPER} --session --allow-writes --ui-path {APP}/ResizeAPFS </dev/null >{HELPER_LOG} 2>&1 & echo $! > {PIDFILE}"),
        "Starting the helper",
        None,
    )?;
    say("Resize APFS is on the Home Screen. Unlock the device and resize in the app.");

    // Cleanup never follows silence: a device that does not answer is asked
    // again, without a time limit.
    let gone = || checkra1n_gone(&udid);
    if let Asked::Restarted = done(&gone)? {
        return Ok(Asked::Restarted);
    }
    let mut waiting = false;
    loop {
        let left = match busy(&ssh)? {
            None => Left::Unanswered,
            Some(true) => Left::Busy,
            Some(false) => finish(&ssh)?,
        };
        match left {
            Left::Removed => return Ok(Asked::Done),
            Left::Unanswered => {
                if gone() {
                    return Ok(Asked::Restarted);
                }
                if !waiting {
                    say("Waiting for the device to answer. Unlock it if it is locked.");
                    waiting = true;
                }
                std::thread::sleep(Duration::from_secs(3));
            }
            Left::Busy => {
                waiting = false;
                say("A resize is still running. Wait until the app shows it has finished.");
                if let Asked::Restarted = done(&gone)? {
                    return Ok(Asked::Restarted);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usb(mode: orchard_usb::Mode, location: &str, ecid: Option<&str>) -> orchard_usb::Device {
        orchard_usb::Device {
            mode,
            system: None,
            location: location.into(),
            address: 1,
            product: None,
            identity: orchard_usb::Identity { ecid: ecid.map(str::to_owned), ..Default::default() },
            approval_pending: false,
        }
    }

    #[test]
    fn without_an_ecid_the_lone_device_in_dfu_mode_is_the_target() {
        use orchard_usb::Mode;
        // orchard resize on iOS 12 to 14 names no device: the one in DFU
        // mode is the target, also once it is in Pongo or recovery mode.
        let listing = [usb(Mode::Dfu, "0x1100000", None), usb(Mode::Normal, "0x1200000", Some("0xAA"))];
        let at = target_port(&listing, None);
        assert_eq!(at.as_deref(), Some("0x1100000"));
        assert!(in_the_way(&listing, None, at.as_deref()).is_empty());
        assert!(in_the_way(&[usb(Mode::Pongo, "0x1100000", None)], None, at.as_deref()).is_empty());
        // A second device checkra1n could take still counts.
        let two = [usb(Mode::Dfu, "0x1100000", None), usb(Mode::Recovery, "0x1300000", None)];
        assert_eq!(target_port(&two, None), None);
        assert_eq!(in_the_way(&two, None, at.as_deref()).len(), 1);
    }

    #[test]
    fn with_an_ecid_only_other_devices_checkra1n_could_take_count() {
        use orchard_usb::Mode;
        let listing = [
            usb(Mode::Dfu, "0x1100000", Some("0x0011223344556677")),
            usb(Mode::Dfu, "0x1200000", Some("0x00AABBCCDDEEFF00")),
            usb(Mode::Normal, "0x1300000", Some("0x0099887766554433")),
            usb(Mode::M1n1, "0x1400000", None),
        ];
        let at = target_port(&listing, Some("11223344556677"));
        assert_eq!(at.as_deref(), Some("0x1100000"));
        let way = in_the_way(&listing, Some("11223344556677"), at.as_deref());
        assert_eq!(way, ["a device in dfu mode at 0x1200000"]);
        // The target in Pongo, which tells no ECID, is known by its port.
        assert!(in_the_way(&[usb(Mode::Pongo, "0x1100000", None)], Some("11223344556677"), at.as_deref()).is_empty());
    }

    #[test]
    fn device_paths_are_quoted_and_executables_told_apart() {
        assert_eq!(quote("/a b/it's"), "'/a b/it'\\''s'");
        assert!(is_macho(&[0xcf, 0xfa, 0xed, 0xfe, 0]));
        assert!(is_macho(&[0xca, 0xfe, 0xba, 0xbe]));
        assert!(!is_macho(b"<?xml"));
        assert!(!is_macho(&[0xcf]));
    }

    #[test]
    fn only_a_refused_port_means_the_device_restarted_without_checkra1n() {
        assert!(refused::<()>(&Err(Error::new(Code::NotFound, "nothing listens on port 44 on the device"))));
        // Locked or asleep: no answer is not a restart.
        assert!(!refused::<()>(&Err(Error::new(Code::Timeout, "the device does not answer over the cable"))));
        assert!(!refused(&Ok(())));
    }

    #[test]
    fn usbmuxd_that_does_not_run_yet_is_waited_for() {
        let nowhere = std::env::temp_dir().join("orchard-no-usbmuxd-here");
        assert!(not_running(&usbmux::devices(&nowhere).unwrap_err()));
        assert!(!not_running(&fail("more than one device running iOS is connected; connect only the one to resize")));
    }

    #[test]
    fn a_failed_start_on_linux_says_a7_is_not_officially_supported() {
        let failed = || fail("checkra1n failed (exit status: 1); its log: /tmp/checkra1n.log");
        let a7 = on_host(failed(), "s5l8960x", true);
        assert_eq!(a7.message, failed().message);
        assert_eq!(a7.hint.as_deref(), Some(LINUX_A7));
        assert!(a7.to_string().ends_with(&format!("\n{LINUX_A7}")));
        // Under a hint the error already has.
        let hinted = on_host(failed().hint("unlock the device"), "s5l8960x", true);
        assert_eq!(hinted.hint.as_deref(), Some(format!("unlock the device\n{LINUX_A7}").as_str()));
        // An A8 on Linux, and an A7 on a Mac: no line.
        assert_eq!(on_host(failed(), "t7000", true).hint, None);
        assert_eq!(on_host(failed(), "s5l8960x", false).hint, None);
    }

    #[test]
    fn a_failed_checkra1n_is_named_not_usbmuxd() {
        // orchard#416, run 7: refused after the trigger, then timed out.
        let refused = "14:24:05 <Info>: Right before trigger (this is the real bug setup)\n\
                       14:24:05 <Error>: Couldn't open USB interface due to EACCES. Run as root maybe? (error code: -75)\n\
                       14:24:30 <Error>: Timed out in state 1, assuming we are back to square one with this device. (error code: -31)\n";
        let usbmuxd = || Some(Error::new(Code::NotFound, "usbmuxd is not running (Connection refused (os error 111))"));
        let error = timed_out(refused, usbmuxd());
        if cfg!(target_os = "linux") {
            assert!(error.message.starts_with("USB permission: checkra1n was refused the device"), "{}", error.message);
            assert!(error.to_string().contains("orchard setup usb"));
        } else {
            assert!(error.message.starts_with("checkra1n: Timed out in state 1"));
        }
        assert!(!error.message.contains("usbmuxd"));
        // As root (no EACCES): checkra1n's own error.
        let root = "14:43:17 <Info>: Right before trigger (this is the real bug setup)\n\
                    14:43:42 <Error>: Timed out in state 1, assuming we are back to square one with this device. (error code: -31)\n";
        assert_eq!(
            timed_out(root, usbmuxd()).message,
            "checkra1n: Timed out in state 1, assuming we are back to square one with this device. (error code: -31)"
        );
        // checkra1n went on after an error: not its last word.
        assert!(last_word(&format!("{root}14:43:45 <Info>: Exploiting\n")).is_none());
        // Nothing from checkra1n: usbmuxd, then the SSH server.
        assert!(timed_out("14:43:01 <Info>: Booting...\n", usbmuxd()).message.starts_with("usbmuxd is not running"));
        assert!(timed_out("", None).message.starts_with("checkra1n's SSH server did not come up"));
    }

    #[test]
    fn a_leftover_session_is_undone_with_its_own_helper() {
        let script = leftover(SESSION, APP);
        assert!(script.contains("kill \"$(cat /private/var/ResizeAPFS/helper.pid)\""));
        assert!(script.contains("/private/var/ResizeAPFS/resize-helper --unregister-app /private/var/ResizeAPFS/ResizeAPFS.app"));
        assert!(script.ends_with("rm -rf /private/var/ResizeAPFS/ResizeAPFS.app /private/var/ResizeAPFS"));
    }

    #[test]
    fn only_operation_not_permitted_means_the_data_partition_is_locked() {
        assert!(write_locked(&Ran { code: Some(1), stderr: "sh: /private/var/.orchard-unlock-check: Operation not permitted\n".into() }));
        assert!(write_locked(&Ran { code: Some(1), stderr: "cat: stdout: Operation not permitted\n".into() }));
        assert!(!write_locked(&Ran { code: Some(0), stderr: "Operation not permitted".into() }));
        assert!(!write_locked(&Ran { code: Some(1), stderr: "No space left on device".into() }));
        assert!(!write_locked(&Ran { code: None, stderr: String::new() }));
    }

    #[test]
    fn unlocked_device_does_not_wait_before_copying() {
        let mut locked_notices = 0;
        let mut sleeps = 0;
        wait_for_unlock(
            || Ok(Ran { code: Some(0), stderr: String::new() }),
            || false,
            || locked_notices += 1,
            |_| sleeps += 1,
            Duration::from_secs(60),
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(locked_notices, 0);
        assert_eq!(sleeps, 0);
    }

    #[test]
    fn locked_device_waits_for_first_unlock_and_notifies_once() {
        let mut replies = [
            Ran { code: Some(1), stderr: "sh: Operation not permitted\n".into() },
            Ran { code: Some(1), stderr: "sh: Operation not permitted\n".into() },
            Ran { code: Some(0), stderr: String::new() },
        ]
        .into_iter();
        let mut locked_notices = 0;
        let mut sleeps = 0;
        wait_for_unlock(
            || Ok(replies.next().unwrap()),
            || false,
            || locked_notices += 1,
            |_| sleeps += 1,
            Duration::from_secs(60),
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(locked_notices, 1);
        assert_eq!(sleeps, 2);
    }

    #[test]
    fn unlock_wait_stops_on_restart_other_errors_or_timeout() {
        // Non-lock error fails right away without sleeping.
        let mut sleeps = 0;
        let err = wait_for_unlock(
            || Ok(Ran { code: Some(1), stderr: "No space left on device\n".into() }),
            || false,
            || panic!("non-lock failure must not say locked"),
            |_| sleeps += 1,
            Duration::from_secs(60),
            Duration::from_secs(2),
        )
        .unwrap_err();
        assert!(err.message.contains("No space left on device"), "{}", err.message);
        assert_eq!(sleeps, 0);

        // Device restarted without checkra1n stops waiting right away.
        let err = wait_for_unlock(
            || Ok(Ran { code: Some(255), stderr: "Connection closed".into() }),
            || true,
            || panic!("restart must not say locked"),
            |_| panic!("restart must not sleep"),
            Duration::from_secs(60),
            Duration::from_secs(2),
        )
        .unwrap_err();
        assert!(err.message.contains("restarted without checkra1n"), "{}", err.message);

        // Staying locked past the limit gives an actionable hint.
        let mut locked_notices = 0;
        let err = wait_for_unlock(
            || Ok(Ran { code: Some(1), stderr: "sh: Operation not permitted\n".into() }),
            || false,
            || locked_notices += 1,
            |_| panic!("zero limit must not sleep"),
            Duration::ZERO,
            Duration::from_secs(2),
        )
        .unwrap_err();
        assert_eq!(locked_notices, 1);
        assert!(err.message.contains("stayed locked"), "{}", err.message);
        assert!(err.hint.as_deref().is_some_and(|h| h.contains("passcode")), "{:?}", err.hint);
    }

    #[test]
    fn unlock_probe_writes_and_cleans_up_under_sh() {
        let dir = tempfile::tempdir().unwrap();
        let probe = dir.path().join(".orchard-unlock-check");
        let ok = Command::new("sh").args(["-c", &unlock_probe_script(&probe.to_string_lossy())]).output().unwrap();
        assert!(ok.status.success(), "stderr: {}", String::from_utf8_lossy(&ok.stderr));
        assert!(!probe.exists());

        let missing = dir.path().join("no-such-dir/.orchard-unlock-check");
        let fail = Command::new("sh").args(["-c", &unlock_probe_script(&missing.to_string_lossy())]).output().unwrap();
        assert!(!fail.status.success());
        assert!(!missing.exists());
    }
}
