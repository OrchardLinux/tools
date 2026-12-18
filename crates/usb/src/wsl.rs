//! WSL: Windows hands it a USB device only through usbipd-win, and only a
//! device that is shared and attached. A device changes its USB identity at
//! every step of a flow (iOS, recovery, DFU, Pongo, m1n1, Orchard's
//! systems), and each identity is a new device to Windows. So on WSL, the
//! first time a command looks for a device ([`crate::list`]), orchard:
//!
//! - allows every identity of the flows that isn't yet, with one Windows
//!   administrator prompt: `usbipd policy add --effect Allow --operation
//!   AutoBind --hardware-id VID:PID` (usbipd-win 4.2 or newer). A policy,
//!   not `bind`: `bind --hardware-id` only finds a device that is plugged in
//!   right now, and a policy covers the identities still to come;
//! - keeps `usbipd attach --wsl --auto-attach --busid BUSID` running for
//!   every port such a device is on. That loop attaches whatever enumerates
//!   on the port, so it follows the device through its modes. It needs no
//!   administrator, and outlives the command: one per port for the whole
//!   WSL session, however many commands run (a pid file per port);
//! - says once what to type in PowerShell when it can't do this itself
//!   (interop off, the prompt refused), and once when a device has waited
//!   a minute on Windows without reaching WSL.
//!
//! Everything else, and every other system, is untouched.
//!
//! usbipd-win's command line as of 5.3.0 (Usbipd/Program.cs,
//! Usbipd/CommandHandlersCli.cs): `bind`, `policy add` need administrator;
//! `attach --wsl` doesn't; `attach --hardware-id` too only finds a
//! connected device, so the loop is started by bus id.
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const APPLE: u16 = 0x05ac;
const M1N1: (u16, u16) = (0x1209, 0x316d);

/// Every USB identity a device takes on in Orchard's flows, as `VID:PID`:
/// iOS and iPadOS (the whole range [`crate::classify`] knows), recovery,
/// DFU, Pongo, m1n1's proxy, and Orchard's systems: recovery, RAM,
/// installed and install, and 05ac:1014, which installed systems present
/// now. The stock Linux gadget ids are left out: other hardware uses them.
pub fn identities() -> Vec<String> {
    let mut apple: Vec<u16> = vec![0x1227, 0x1281];
    apple.extend(0x1290..=0x12af);
    apple.extend([0x4141, 0x4142, 0x4144, 0x4145, 0x4146, 0x1014]);
    let mut ids: Vec<String> = apple.into_iter().map(|p| hardware_id(APPLE, p)).collect();
    ids.push(hardware_id(M1N1.0, M1N1.1));
    ids
}

fn hardware_id(vendor: u16, product: u16) -> String {
    format!("{vendor:04x}:{product:04x}")
}

// The texts people see, each one sentence.
pub const ASKING: &str = "Windows asks once for permission to let WSL use the device over USB.";
pub const FALLBACK: &str = "To let WSL see the device, run these in PowerShell as administrator (BUSID is the device's row in usbipd list):";
pub const NOT_INSTALLED: &str = "WSL needs usbipd-win to see the device; install it with: orchard setup usbipd";
pub const STALLED: &str = "The device has a new USB identity that WSL doesn't see yet; run orchard setup usbipd in another terminal.";

/// What Windows is asked, as an interface so that tests stand in for it.
pub(crate) trait Windows {
    /// Runs usbipd with `args`; its output when it succeeded.
    fn usbipd(&mut self, args: &[&str]) -> Option<String>;
    /// Runs a PowerShell script as administrator; whether it ran and
    /// succeeded (false: the prompt was refused, or the script failed).
    fn elevate(&mut self, script: &str) -> bool;
    /// Starts the attach loop for a port, detached; its pid.
    fn attach(&mut self, busid: &str) -> Option<u32>;
    /// Whether the attach loop with this pid still runs.
    fn running(&self, pid: u32) -> bool;
    /// The WSL distribution to attach to, when known.
    fn distribution(&self) -> Option<String>;
}

/// A device row of `usbipd list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub busid: String,
    pub hardware_id: String,
    pub attached: bool,
}

/// The connected devices of `usbipd list` ("Connected:" section: BUSID,
/// VID:PID, description, state).
pub(crate) fn rows(list: &str) -> Vec<Row> {
    let mut found = Vec::new();
    let mut connected = false;
    for line in list.lines() {
        if line.starts_with("Connected:") {
            connected = true;
            continue;
        }
        if !connected || line.starts_with("BUSID") {
            continue;
        }
        if line.trim().is_empty() {
            break;
        }
        let mut words = line.split_whitespace();
        let (Some(busid), Some(hardware_id)) = (words.next(), words.next()) else { continue };
        // A row on an incompatible hub has no bus id.
        if busid.contains(':') || !hardware_id.contains(':') {
            continue;
        }
        found.push(Row { busid: busid.to_owned(), hardware_id: hardware_id.to_ascii_lowercase(), attached: line.trim_end().ends_with("Attached") });
    }
    found
}

/// The hardware ids `usbipd policy list` allows to be auto-bound.
pub(crate) fn allowed(policies: &str) -> Vec<String> {
    policies
        .lines()
        .filter(|l| {
            let words: Vec<&str> = l.split_whitespace().collect();
            words.iter().any(|w| w.eq_ignore_ascii_case("allow")) && words.iter().any(|w| w.eq_ignore_ascii_case("autobind"))
        })
        .filter_map(|l| l.split_whitespace().last().filter(|w| w.len() == 9 && w.as_bytes()[4] == b':').map(str::to_ascii_lowercase))
        .collect()
}

/// The PowerShell that allows these identities; `usbipd` is how the
/// program is called.
pub(crate) fn policy_script(usbipd: &str, ids: &[String]) -> String {
    let list: Vec<String> = ids.iter().map(|id| format!("'{id}'")).collect();
    format!("foreach ($id in {}) {{ {usbipd} policy add --effect Allow --operation AutoBind --hardware-id $id }}", list.join(","))
}

/// The commands to copy when orchard can't share the device itself.
pub(crate) fn fallback(distribution: Option<&str>) -> String {
    let wsl = distribution.map_or_else(|| "--wsl".to_owned(), |d| format!("--wsl {d}"));
    format!("{FALLBACK}\n  {}\n  usbipd attach {wsl} --auto-attach --busid BUSID", policy_script("usbipd", &identities()))
}

/// Where this WSL session's state lives: gone when WSL restarts.
fn session_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_dir());
    #[cfg(unix)]
    let uid = unsafe { libc::getuid() };
    #[cfg(not(unix))]
    let uid = 0;
    base.unwrap_or_else(std::env::temp_dir).join(format!("orchard-wsl-{uid}"))
}

/// True the first time `name` is asked for in this session.
fn first(dir: &Path, name: &str) -> bool {
    let _ = std::fs::create_dir_all(dir);
    std::fs::OpenOptions::new().write(true).create_new(true).open(dir.join(name)).is_ok()
}

/// How far sharing got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shared {
    /// Every identity is allowed.
    All,
    /// Some aren't, and the person was told what to run.
    Told,
    /// usbipd didn't answer.
    Unknown,
}

/// Allows the identities that aren't yet, with one prompt. Once refused in
/// a session, only `force` (orchard setup usbipd) asks again.
pub(crate) fn share(win: &mut impl Windows, usbipd: &str, dir: &Path, force: bool, say: &mut dyn FnMut(&str)) -> Shared {
    let Some(policies) = win.usbipd(&["policy", "list"]) else { return Shared::Unknown };
    let have = allowed(&policies);
    let missing: Vec<String> = identities().into_iter().filter(|id| !have.contains(id)).collect();
    if missing.is_empty() {
        return Shared::All;
    }
    let refused = dir.join("refused");
    if !force && refused.exists() {
        return Shared::Told;
    }
    say(ASKING);
    let list: Vec<String> = missing.iter().map(|id| format!("'{id}'")).collect();
    let script = format!(
        "$ok = $true; foreach ($id in {}) {{ {usbipd} policy add --effect Allow --operation AutoBind --hardware-id $id; \
         if ($LASTEXITCODE -ne 0) {{ $ok = $false }} }}; if (-not $ok) {{ exit 1 }}",
        list.join(",")
    );
    if win.elevate(&script) {
        let _ = std::fs::remove_file(&refused);
        return Shared::All;
    }
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(&refused, "");
    if force || first(dir, "told") {
        say(&fallback(win.distribution().as_deref()));
    }
    Shared::Told
}

/// Starts the attach loop for every port with one of the identities that
/// has none yet; how many it started.
pub(crate) fn attach_all(win: &mut impl Windows, dir: &Path, rows: &[Row]) -> usize {
    let ids = identities();
    let _ = std::fs::create_dir_all(dir);
    let mut started = 0;
    for row in rows.iter().filter(|r| ids.contains(&r.hardware_id)) {
        let pidfile = dir.join(format!("attach-{}.pid", row.busid));
        let ours = std::fs::read_to_string(&pidfile).ok().and_then(|p| p.trim().parse::<u32>().ok());
        if ours.is_some_and(|pid| win.running(pid)) {
            continue;
        }
        // Attached by someone else's loop: leave it to theirs.
        if ours.is_none() && row.attached {
            continue;
        }
        let _ = std::fs::remove_file(&pidfile);
        // Another command may be starting this port's loop right now.
        let Ok(mut claim) = std::fs::OpenOptions::new().write(true).create_new(true).open(&pidfile) else { continue };
        match win.attach(&row.busid) {
            Some(pid) => {
                use std::io::Write;
                let _ = write!(claim, "{pid}");
                started += 1;
            }
            None => {
                let _ = std::fs::remove_file(&pidfile);
            }
        }
    }
    started
}

/// Since when each identity has been on Windows without reaching WSL.
#[derive(Default)]
pub(crate) struct Stalls(BTreeMap<(String, String), Instant>);

impl Stalls {
    /// Whether, at `now`, a device has waited `limit` on Windows.
    pub(crate) fn update(&mut self, rows: &[Row], now: Instant, limit: Duration) -> bool {
        let ids = identities();
        let waiting: Vec<(String, String)> =
            rows.iter().filter(|r| !r.attached && ids.contains(&r.hardware_id)).map(|r| (r.busid.clone(), r.hardware_id.clone())).collect();
        self.0.retain(|k, _| waiting.contains(k));
        for key in waiting {
            self.0.entry(key).or_insert(now);
        }
        self.0.values().any(|since| now.duration_since(*since) >= limit)
    }
}

/// The first look: share, then attach what is there now. Nothing happens
/// off WSL. Whether loops were started (the device appears in a moment).
pub(crate) fn first_look(wsl: bool, win: &mut impl Windows, usbipd: &str, dir: &Path, say: &mut dyn FnMut(&str)) -> bool {
    if !wsl {
        return false;
    }
    share(win, usbipd, dir, false, say);
    let rows = win.usbipd(&["list"]).map(|l| rows(&l)).unwrap_or_default();
    attach_all(win, dir, &rows) > 0
}

/// Whether this is WSL.
pub fn is_wsl() -> bool {
    static WSL: OnceLock<bool> = OnceLock::new();
    *WSL.get_or_init(|| {
        cfg!(target_os = "linux")
            && std::fs::read_to_string("/proc/version").is_ok_and(|v| {
                let v = v.to_ascii_lowercase();
                v.contains("microsoft") || v.contains("wsl")
            })
    })
}

/// Whether WSL may start Windows programs.
fn interop() -> bool {
    ["/proc/sys/fs/binfmt_misc/WSLInterop", "/proc/sys/fs/binfmt_misc/WSLInterop-late"].iter().any(|p| Path::new(p).exists())
}

/// usbipd.exe: on PATH (WSL appends Windows' PATH), else where its
/// installer puts it.
fn usbipd_exe() -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|d| d.join("usbipd.exe")).find(|p| p.is_file()));
    on_path.or_else(|| Some(PathBuf::from("/mnt/c/Program Files/usbipd-win/usbipd.exe")).filter(|p| p.is_file()))
}

/// Runs `command`, killed after `most`; its output.
fn bounded(command: &mut Command, most: Duration) -> Option<Output> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().ok()?;
    let end = Instant::now() + most;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = Vec::new();
                let mut stderr = Vec::new();
                child.stdout.take().map(|mut s| s.read_to_end(&mut stdout));
                child.stderr.take().map(|mut s| s.read_to_end(&mut stderr));
                return Some(Output { status, stdout, stderr });
            }
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Base64 of a script as UTF-16LE: PowerShell's -EncodedCommand, which
/// needs no quoting.
fn encoded(script: &str) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { ABC[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

/// The real Windows, through WSL's interop.
struct Real {
    exe: PathBuf,
}

impl Windows for Real {
    fn usbipd(&mut self, args: &[&str]) -> Option<String> {
        // A failure into the run log (stderr), with what usbipd said.
        let Some(out) = bounded(Command::new(&self.exe).args(args), Duration::from_secs(20)) else {
            eprintln!("wsl: usbipd {} did not answer within 20 s", args.join(" "));
            return None;
        };
        if !out.status.success() {
            let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            eprintln!("wsl: usbipd {} failed ({}): {}", args.join(" "), out.status, said.trim());
        }
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn elevate(&mut self, script: &str) -> bool {
        let outer = format!(
            "$p = Start-Process -FilePath powershell.exe -Verb RunAs -Wait -PassThru -WindowStyle Hidden \
             -ArgumentList '-NoProfile','-NonInteractive','-EncodedCommand','{}'; exit $p.ExitCode",
            encoded(script)
        );
        let mut command = Command::new("powershell.exe");
        command.args(["-NoProfile", "-NonInteractive", "-Command", &outer]);
        // The person answers Windows' prompt meanwhile.
        match bounded(&mut command, Duration::from_secs(300)) {
            Some(out) if out.status.success() => true,
            Some(out) => {
                let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
                eprintln!("wsl: the administrator step failed or was declined ({}): {}", out.status, said.trim());
                false
            }
            None => {
                eprintln!("wsl: the administrator step was not answered within 5 minutes");
                false
            }
        }
    }

    fn attach(&mut self, busid: &str) -> Option<u32> {
        let mut command = Command::new(&self.exe);
        command.args(["attach", "--wsl"]);
        if let Some(d) = self.distribution() {
            command.arg(d);
        }
        // What it says goes to a file of the session, read when a device
        // stays on Windows (watch): the reason an attach fails.
        let log = session_dir().join(format!("attach-{busid}.log"));
        let out = std::fs::File::create(&log).ok();
        let err = out.as_ref().and_then(|f| f.try_clone().ok());
        command
            .args(["--auto-attach", "--busid", busid])
            .stdin(Stdio::null())
            .stdout(out.map_or_else(Stdio::null, Stdio::from))
            .stderr(err.map_or_else(Stdio::null, Stdio::from));
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: setsid is async-signal-safe. Its own session, so it
            // outlives this command and the terminal's hangup.
            unsafe {
                command.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
        }
        match command.spawn() {
            Ok(child) => Some(child.id()),
            Err(e) => {
                eprintln!("wsl: usbipd attach for {busid} could not start: {e}");
                None
            }
        }
    }

    fn running(&self, pid: u32) -> bool {
        std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| String::from_utf8_lossy(&c).to_ascii_lowercase().contains("usbipd"))
    }

    fn distribution(&self) -> Option<String> {
        std::env::var("WSL_DISTRO_NAME").ok().filter(|d| !d.is_empty())
    }
}

/// What `orchard doctor` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Not WSL: nothing to do.
    NotWsl,
    /// WSL may not start Windows programs.
    NoInterop,
    /// usbipd-win is not installed.
    NotInstalled,
    /// These many identities aren't allowed yet.
    NotShared(usize),
    /// Every identity is allowed; the ports with a running attach loop.
    Ready(Vec<String>),
}

fn real() -> Result<(Real, String), Status> {
    if !is_wsl() {
        return Err(Status::NotWsl);
    }
    if !interop() {
        return Err(Status::NoInterop);
    }
    let exe = usbipd_exe().ok_or(Status::NotInstalled)?;
    // The elevated PowerShell runs it by its Windows path.
    let windows = Command::new("wslpath").arg("-w").arg(&exe).output().ok().filter(|o| o.status.success());
    let path = windows.map_or_else(|| "usbipd".to_owned(), |o| format!("& '{}'", String::from_utf8_lossy(&o.stdout).trim()));
    Ok((Real { exe }, path))
}

pub fn status() -> Status {
    let (mut win, _) = match real() {
        Ok(found) => found,
        Err(status) => return status,
    };
    let have = win.usbipd(&["policy", "list"]).map(|p| allowed(&p)).unwrap_or_default();
    let missing = identities().into_iter().filter(|id| !have.contains(id)).count();
    if missing > 0 {
        return Status::NotShared(missing);
    }
    let dir = session_dir();
    let mut ports: Vec<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let busid = name.strip_prefix("attach-")?.strip_suffix(".pid")?.to_owned();
            let pid = std::fs::read_to_string(e.path()).ok()?.trim().parse().ok()?;
            win.running(pid).then_some(busid)
        })
        .collect();
    ports.sort();
    Status::Ready(ports)
}

/// `orchard setup usbipd`: shares every identity now, asking even when the
/// prompt was refused before, and attaches what is connected.
pub fn share_now() -> Result<String, String> {
    let (mut win, usbipd) = real().map_err(|s| match s {
        Status::NotWsl => "this is not WSL".to_owned(),
        Status::NoInterop => format!("WSL can't start Windows programs (interop is off). {}", fallback(None)),
        _ => NOT_INSTALLED.to_owned(),
    })?;
    let dir = session_dir();
    let mut say = |text: &str| eprintln!("{text}");
    match share(&mut win, &usbipd, &dir, true, &mut say) {
        Shared::All => {}
        Shared::Told => return Err("the device's USB identities are not shared with WSL".into()),
        Shared::Unknown => return Err("usbipd did not answer".into()),
    }
    let rows = win.usbipd(&["list"]).map(|l| rows(&l)).unwrap_or_default();
    let started = attach_all(&mut win, &dir, &rows);
    Ok(format!("shared every USB identity of the device with WSL; started {started} attach loop(s)"))
}

/// Called before every look for devices: on WSL, the first time in this
/// process, shares and attaches (and waits a moment for what was attached
/// to show up), then keeps watching from a thread. Off WSL, nothing.
pub fn prepare() {
    static ONCE: OnceLock<()> = OnceLock::new();
    if !is_wsl() {
        return;
    }
    ONCE.get_or_init(|| {
        let dir = session_dir();
        let mut say = |text: &str| eprintln!("{text}");
        let (mut win, usbipd) = match real() {
            Ok(found) => found,
            Err(Status::NotInstalled) => {
                if first(&dir, "told-install") {
                    say(NOT_INSTALLED);
                }
                return;
            }
            Err(_) => {
                if first(&dir, "told") {
                    say(&fallback(std::env::var("WSL_DISTRO_NAME").ok().as_deref()));
                }
                return;
            }
        };
        if first_look(true, &mut win, &usbipd, &dir, &mut say) {
            let before = Instant::now();
            while before.elapsed() < Duration::from_secs(5) && crate::discovery::count() == 0 {
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        std::thread::spawn(move || watch(win, dir));
    });
}

/// Keeps attaching ports a device turns up on, and says once when one has
/// waited a minute on Windows without reaching WSL.
/// The last lines each attach loop in `dir` wrote, named by its port.
fn attach_logs(dir: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return lines };
    let mut logs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "log")).collect();
    logs.sort();
    for log in logs {
        let name = log.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        let all: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        for line in &all[all.len().saturating_sub(10)..] {
            lines.push(format!("usbipd {name}: {line}"));
        }
    }
    lines
}

fn watch(mut win: Real, dir: PathBuf) {
    let mut stalls = Stalls::default();
    let mut told = false;
    loop {
        std::thread::sleep(Duration::from_secs(3));
        let Some(list) = win.usbipd(&["list"]) else { continue };
        let rows = rows(&list);
        attach_all(&mut win, &dir, &rows);
        if stalls.update(&rows, Instant::now(), Duration::from_secs(60)) && !told {
            told = true;
            eprintln!("{STALLED}");
            // What the attach loops said: why the device stays on Windows.
            for line in attach_logs(&dir) {
                eprintln!("wsl: {line}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows as the tests want it: what usbipd answers, whether the
    /// prompt is accepted, and a record of every call.
    #[derive(Default)]
    struct Fake {
        policies: String,
        list: String,
        accept: bool,
        alive: Vec<u32>,
        calls: Vec<String>,
        next_pid: u32,
    }

    impl Windows for Fake {
        fn usbipd(&mut self, args: &[&str]) -> Option<String> {
            self.calls.push(format!("usbipd {}", args.join(" ")));
            Some(if args[0] == "policy" { self.policies.clone() } else { self.list.clone() })
        }
        fn elevate(&mut self, script: &str) -> bool {
            self.calls.push(format!("elevate {script}"));
            if self.accept {
                let ids: Vec<String> = identities();
                self.policies = ids.iter().map(|id| format!("x  Allow   AutoBind          {id}\n")).collect();
            }
            self.accept
        }
        fn attach(&mut self, busid: &str) -> Option<u32> {
            self.calls.push(format!("attach {busid}"));
            self.next_pid += 1;
            self.alive.push(self.next_pid);
            Some(self.next_pid)
        }
        fn running(&self, pid: u32) -> bool {
            self.alive.contains(&pid)
        }
        fn distribution(&self) -> Option<String> {
            Some("Ubuntu".into())
        }
    }

    const LIST: &str = "Connected:\nBUSID  VID:PID    DEVICE                                                        STATE\n\
        1-4    05ac:1281  Apple Mobile Device (Recovery Mode)                           Not shared\n\
        2-1    046d:c52b  Logitech USB Input Device                                     Not shared\n\
        3-2    05ac:12a8  Apple Mobile Device USB Composite Device                      Attached\n\
        \nPersisted:\nGUID                                  DEVICE\n";

    #[test]
    fn the_identities_cover_every_stage_of_the_flows() {
        let ids = identities();
        for id in ["05ac:1227", "05ac:1281", "05ac:4141", "05ac:4142", "05ac:4144", "05ac:4145", "05ac:4146", "05ac:1014", "1209:316d", "05ac:12a8", "05ac:12ab"] {
            assert!(ids.contains(&id.to_owned()), "{id}");
        }
        // Exactly what the USB layer recognises as an Apple stage or m1n1.
        for product in 0..=u16::MAX {
            let known = crate::classify(APPLE, product).is_some() || product == 0x1014;
            assert_eq!(known, ids.contains(&hardware_id(APPLE, product)), "{product:04x}");
        }
        assert!(!ids.iter().any(|id| id.starts_with("1d6b:") || id.starts_with("0525:")));
        assert_eq!(ids.len(), 41);
    }

    #[test]
    fn what_the_attach_loops_said_is_read_back() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("attach-1-4.log"), "usbipd: info: Using WSL distribution 'Ubuntu'\nusbipd: error: Device is not shared\n").unwrap();
        std::fs::write(dir.path().join("attach-1-4.pid"), "77").unwrap();
        assert_eq!(attach_logs(dir.path()), vec!["usbipd attach-1-4: usbipd: info: Using WSL distribution 'Ubuntu'", "usbipd attach-1-4: usbipd: error: Device is not shared"]);
    }

    #[test]
    fn usbipd_output_is_read() {
        let rows = rows(LIST);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], Row { busid: "1-4".into(), hardware_id: "05ac:1281".into(), attached: false });
        assert!(rows[2].attached);
        let policies = "Policy rules:\nGUID                                  EFFECT  OPERATION  BUSID  VID:PID\n\
            0f0e-...                              Allow   AutoBind          05AC:1227\n\
            0f0f-...                              Allow   AutoBind   1-4         \n\
            0f10-...                              Deny    AutoBind          05ac:1281\n";
        assert_eq!(allowed(policies), vec!["05ac:1227"]);
    }

    #[test]
    fn sharing_asks_once_per_session_and_attaches_each_port_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut win = Fake { list: LIST.into(), accept: true, ..Fake::default() };
        let mut said = Vec::new();
        assert!(first_look(true, &mut win, "usbipd", dir.path(), &mut |t: &str| said.push(t.to_owned())));
        assert_eq!(said, vec![ASKING]);
        let elevated: Vec<&String> = win.calls.iter().filter(|c| c.starts_with("elevate")).collect();
        assert_eq!(elevated.len(), 1);
        assert!(elevated[0].contains("policy add --effect Allow --operation AutoBind --hardware-id $id"));
        assert!(elevated[0].contains("'05ac:1227'") && elevated[0].contains("'1209:316d'"));
        // The recovery-mode port only: not the mouse, not a port someone else attached.
        assert_eq!(win.calls.iter().filter(|c| c.starts_with("attach")).collect::<Vec<_>>(), vec!["attach 1-4"]);

        // A second command in the same session: no prompt, no second loop.
        win.calls.clear();
        said.clear();
        assert!(!first_look(true, &mut win, "usbipd", dir.path(), &mut |t: &str| said.push(t.to_owned())));
        assert!(said.is_empty());
        assert!(!win.calls.iter().any(|c| c.starts_with("elevate") || c.starts_with("attach")), "{:?}", win.calls);

        // The loop died (WSL restarted it, someone killed it): started again.
        win.alive.clear();
        assert_eq!(attach_all(&mut win, dir.path(), &rows(LIST)), 1);
    }

    #[test]
    fn a_refused_prompt_says_the_commands_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut win = Fake { list: LIST.into(), accept: false, ..Fake::default() };
        let mut said = Vec::new();
        first_look(true, &mut win, "usbipd", dir.path(), &mut |t: &str| said.push(t.to_owned()));
        assert_eq!(said.len(), 2);
        assert_eq!(said[0], ASKING);
        assert_eq!(
            said[1],
            format!(
                "{FALLBACK}\n  foreach ($id in {}) {{ usbipd policy add --effect Allow --operation AutoBind --hardware-id $id }}\n  \
                 usbipd attach --wsl Ubuntu --auto-attach --busid BUSID",
                identities().iter().map(|id| format!("'{id}'")).collect::<Vec<_>>().join(",")
            )
        );
        // The next command neither asks again nor repeats the commands.
        said.clear();
        first_look(true, &mut win, "usbipd", dir.path(), &mut |t: &str| said.push(t.to_owned()));
        assert!(said.is_empty(), "{said:?}");
        assert_eq!(win.calls.iter().filter(|c| c.starts_with("elevate")).count(), 1);
        assert!(fallback(None).ends_with("usbipd attach --wsl --auto-attach --busid BUSID"));
    }

    #[test]
    fn off_wsl_windows_is_never_asked() {
        let dir = tempfile::tempdir().unwrap();
        let mut win = Fake { list: LIST.into(), ..Fake::default() };
        let mut said = Vec::new();
        assert!(!first_look(false, &mut win, "usbipd", dir.path(), &mut |t: &str| said.push(t.to_owned())));
        assert!(win.calls.is_empty() && said.is_empty());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        if !cfg!(target_os = "linux") {
            assert!(!is_wsl());
            assert_eq!(status(), Status::NotWsl);
        }
    }

    #[test]
    fn a_device_waiting_a_minute_on_windows_is_reported() {
        let mut stalls = Stalls::default();
        let start = Instant::now();
        let minute = Duration::from_secs(60);
        let waiting = rows(LIST);
        assert!(!stalls.update(&waiting, start, minute));
        assert!(!stalls.update(&waiting, start + Duration::from_secs(59), minute));
        assert!(stalls.update(&waiting, start + Duration::from_secs(61), minute));
        // Attached in the meantime: nothing to say, and the clock starts over.
        let attached: Vec<Row> = waiting.iter().map(|r| Row { attached: true, ..r.clone() }).collect();
        assert!(!stalls.update(&attached, start + Duration::from_secs(62), minute));
        assert!(!stalls.update(&waiting, start + Duration::from_secs(63), minute));
    }

    #[test]
    fn scripts_go_to_powershell_encoded() {
        // "ab" as UTF-16LE is 61 00 62 00.
        assert_eq!(encoded("ab"), "YQBiAA==");
        assert_eq!(encoded("a"), "YQA=");
    }
}
