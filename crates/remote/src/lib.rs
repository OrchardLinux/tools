//! A running system on the device: a shell on it, a command, a file to or
//! from it. A RAM payload (`orchard build` gives it its USB session) or an
//! installed system.
//!
//! An installed system is reached as its user with this computer's key,
//! which `orchard install --ssh` imported; root there is sudo, as on any
//! system. A RAM payload is reached as root with this computer's key for
//! payloads, which `orchard build` put into it. The payload makes a new
//! host key each time it starts; it is read over the USB serial console,
//! which is the cable and so trusted, and pinned for that start. An address
//! given by hand (`--host`) is trusted as `ssh` trusts a new one: on first
//! use. Without SSH, a file up to 16 MiB goes over the serial console.
//! Every file is checked by its SHA-256 after it is copied.
//!
//! Several devices can run at once, each worked on by its own session: the
//! device flags (`--ecid`, `--location`) or the surrounding `orchard
//! session` say which one is meant. Every system has the same address on
//! its USB network, so SSH goes out through that device's own network
//! interface ([`proxy`]).
pub mod access;
pub mod proxy;
pub mod recovery;
pub mod serial;
pub mod ssh;

use orchard_cache::{Code, Context, Error, Result};
use orchard_device::select::{Choice, Selector};
use orchard_usb::{Device, Mode, System};
use serial::{quote, Console, Tty};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// What a command finds its way with on the device, whatever the shell's own.
const PATH: &str = "export PATH=/bin:/sbin:/usr/bin:/usr/sbin; ";

/// How to reach the system.
#[derive(Debug, Clone, Default)]
pub struct Reach {
    /// An installed system's user; default: the one its install set up.
    pub user: Option<String>,
    /// An SSH address instead of the device on USB.
    pub host: Option<String>,
    /// With `host`: it is a RAM payload, reached as root.
    pub ram: bool,
    /// Which device on USB; empty: the surrounding session's, else the one
    /// running system.
    pub device: Selector,
}

/// The device a command works on.
pub struct Target {
    pub device: Device,
    /// Its serial console, where the computer found one.
    pub console: Option<PathBuf>,
    /// Its USB network interface on this computer, where it found one.
    pub interface: Option<String>,
}

impl Target {
    fn payload(&self) -> bool {
        self.device.system == Some(System::Ram)
    }

    /// The install system, while an install runs or waits: it lets nobody
    /// in over SSH, and its serial console is a root shell, as a payload's.
    fn installing(&self) -> bool {
        self.device.system == Some(System::Install)
    }

    /// Fails once the device is no longer there as it was found.
    fn check(&self) -> Result<()> {
        let listed = orchard_usb::list().map_err(|e| Error::new(Code::Usb, e.to_string()))?;
        let same = |d: &Device| d.location == self.device.location && d.mode == self.device.mode && d.system == self.device.system;
        match listed.iter().any(same) {
            true => Ok(()),
            false => Err(Error::new(Code::DeviceChanged, "the device disconnected or restarted")),
        }
    }
}

/// The running system the selector means: without device flags, the
/// surrounding session's device, else the one running system on USB.
pub fn target(device: &Selector) -> Result<Target> {
    let listed = orchard_usb::list().map_err(|e| Error::new(Code::Usb, e.to_string()))?;
    let found = choose(&listed, &orchard_device::session::in_session(device), None)?;
    Ok(found.found(&listed))
}

/// The index of the one running system in `listed` that `device` matches,
/// of the kind `system` when given.
fn choose(listed: &[Device], device: &Selector, system: Option<System>) -> Result<Chosen> {
    let named = device.named();
    let running: Vec<usize> = (0..listed.len())
        .filter(|&i| listed[i].mode == Mode::Linux && listed[i].system.is_some() && device.matches(&listed[i]))
        .collect();
    let which = match system {
        Some(System::Installed) => "running installed system",
        _ => "running RAM payload or installed system",
    };
    let fits: Vec<usize> = running.iter().copied().filter(|&i| system.is_none_or(|s| listed[i].system == Some(s))).collect();
    // The only one, or the one the person chooses (the one shared step).
    if let Choice::One(at) = device.choose(&fits.iter().map(|&i| &listed[i]).collect::<Vec<_>>())? {
        return Ok(Chosen(fits[at]));
    }
    match (fits.as_slice(), named) {
        ([], true) if !running.is_empty() => Err(Error::new(Code::NoDevice, format!("the device named is not a {which}"))),
        ([], true) => Err(Error::new(Code::NoDevice, format!("no {which} matches the device named"))
            .hint("orchard devices lists the devices with their locations")),
        ([], false) => Err(Error::new(Code::NoDevice, format!("no {which} is connected"))
            .hint("orchard devices lists what is there; a payload needs its USB session, a system its USB network")),
        (_, _) => Err(Error::new(Code::Ambiguous, format!("{} of them are connected: which one?", fits.len()))
            .hint(format!("{}, work inside orchard session, or reach one by its address with --host", orchard_device::select::NAME_ONE))),
    }
}

/// A device in a listing, chosen.
struct Chosen(usize);

impl Chosen {
    fn found(self, listed: &[Device]) -> Target {
        let Chosen(i) = self;
        Target {
            device: listed[i].clone(),
            console: orchard_usb::serial_ports(&listed[i..=i]).remove(0),
            interface: orchard_usb::network_interfaces(&listed[i..=i]).remove(0),
        }
    }
}

/// This computer's keys and what it remembers, in the cache.
struct Keys {
    /// `private/ram-ssh`: the key for RAM payloads and their pinned host keys.
    payloads: PathBuf,
    /// `private/ssh`: the key for installed systems, their host keys, the user.
    systems: PathBuf,
}

impl Keys {
    fn new(cache: &Path) -> Keys {
        Keys { payloads: cache.join("private/ram-ssh"), systems: cache.join("private/ssh") }
    }

    fn identity(directory: &Path, made_by: &str) -> Result<PathBuf> {
        let key = directory.join("id_ed25519");
        match key.is_file() {
            true => Ok(key),
            false => Err(Error::new(Code::NotFound, "this computer has no key for it yet").context(key.display()).hint(made_by)),
        }
    }

    fn payload_identity(&self) -> Result<PathBuf> {
        Keys::identity(&self.payloads, "orchard build makes the key and puts it into the payload")
    }

    fn system_identity(&self) -> Result<PathBuf> {
        Keys::identity(&self.systems, "orchard install --ssh makes the key and lets it sign in")
    }

    /// The user an install on this computer set up, or the one named: the
    /// one remembered for this unit (`user-UNIT`), else the last install's.
    fn user(&self, named: Option<&str>, unit: Option<&str>) -> Result<String> {
        let remembered = |file: String| std::fs::read_to_string(self.systems.join(file)).ok().map(|text| text.trim().to_owned()).filter(|u| !u.is_empty());
        let user = match named {
            Some(user) => user.to_owned(),
            None => unit.and_then(|unit| remembered(format!("user-{unit}"))).or_else(|| remembered("user".into())).unwrap_or_default(),
        };
        if user.is_empty() {
            return Err(Error::new(Code::InvalidInput, "which user? This computer installed no system that allows it to sign in")
                .hint("name one with --user"));
        }
        if !ssh::valid_user(&user) {
            return Err(Error::new(Code::InvalidInput, format!("{user:?} is not a user name")));
        }
        Ok(user)
    }
}

/// The name an installed system's host key is kept under: the unit's, as
/// `orchard install --ssh` forgets it by.
pub fn alias(unit: &str) -> String {
    format!("orchard-{unit}")
}

/// Writes a file only this user reads.
fn private(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let _ = std::fs::remove_file(path);
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).context(path.display())?;
    file.write_all(text.as_bytes()).context(path.display())
}

/// The start of a payload (its kernel's boot id) and its SSH host key, as
/// the payload prints them on its console.
fn boot_and_key(printed: &str) -> Result<(String, String)> {
    let first = printed.trim().lines().next().unwrap_or("").trim();
    let uuid = first.len() == 36
        && first.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        });
    if !uuid {
        return Err(Error::new(Code::Format, "the payload gave no boot id over USB serial"));
    }
    Ok((first.to_ascii_lowercase(), ssh::host_key(printed)?))
}

/// The `ssh` command line that reaches the system, signed in once already.
pub fn connect(cache: &Path, reach: &Reach) -> Result<Vec<OsString>> {
    let keys = Keys::new(cache);
    if reach.ram && (reach.host.is_none() || reach.user.is_some()) {
        return Err(Error::new(Code::InvalidInput, "--ram goes with --host, and signs in as root: no --user"));
    }
    if let Some(host) = &reach.host {
        if !ssh::valid_host(host) {
            return Err(Error::new(Code::InvalidInput, format!("{host:?} is not an SSH address")));
        }
        if reach.ram {
            let hosts = keys.payloads.join("network_known_hosts");
            return Ok(ssh::payload(&keys.payload_identity()?, &hosts, host, false));
        }
        let user = keys.user(reach.user.as_deref(), None)?;
        return Ok(ssh::system(&keys.system_identity()?, &keys.systems.join("known_hosts"), &user, host, None));
    }
    let target = target(&reach.device)?;
    let check = || target.check();
    // Not signed in to as the installed system it isn't: that one's host key
    // and user are kept under the same unit, and would be refused.
    if target.installing() {
        return Err(Error::new(Code::Unsupported, "the install system is running: it lets nobody in over SSH")
            .hint("orchard exec runs one command on it over the USB cable; push and pull take --serial"));
    }
    if !target.payload() {
        // The unit's own name on USB, where it gives one: its host key and
        // its user are kept under it.
        let unit = target.device.identity.unit.as_deref();
        let user = keys.user(reach.user.as_deref(), unit)?;
        let alias = unit.map(alias);
        let argv = ssh::system(&keys.system_identity()?, &keys.systems.join("known_hosts"), &user, ssh::HOST, alias.as_deref());
        let argv = through(argv, &target)?;
        ssh::wait(&argv, &check, Duration::from_secs(20))?;
        return Ok(argv);
    }
    let identity = keys.payload_identity()?;
    // Asked every time: the same device can have started anew, and the
    // console gives the start and its host key without any USB change.
    let (code, printed) = console(&target)?.run(
        "cat /proc/sys/kernel/random/boot_id && cat /run/orchard/ssh_host_ed25519_key.pub",
        Duration::from_secs(15),
    )?;
    if code != 0 {
        return Err(Error::new(Code::Unsupported, "this payload has no SSH")
            .hint("its init must run /usr/libexec/orchard/usb-session, which orchard build adds unless orchard.toml says transport = false; --serial copies files without it"));
    }
    let (boot, key) = boot_and_key(&printed)?;
    let pinned = format!("{} {key}\n", ssh::HOST);
    // Kept per device: another device's payload has a key of its own.
    let port = port_name(&target.device.location);
    let hosts = keys.payloads.join(format!("known_hosts-{port}-{boot}"));
    match std::fs::read_to_string(&hosts) {
        Ok(known) if known != pinned => {
            return Err(Error::new(Code::Refused, "the payload's SSH host key changed although it did not start anew"))
        }
        Ok(_) => {}
        Err(_) => {
            // An earlier start's key on this device is of no use any more.
            for old in std::fs::read_dir(&keys.payloads).into_iter().flatten().flatten() {
                if earlier_start(&old.file_name().to_string_lossy(), &port) {
                    let _ = std::fs::remove_file(old.path());
                }
            }
            private(&hosts, &pinned)?;
        }
    }
    let argv = through(ssh::payload(&identity, &hosts, ssh::HOST, true), &target)?;
    ssh::wait(&argv, &check, Duration::from_secs(20))?;
    Ok(argv)
}

/// A USB location as a word for a file name.
fn port_name(location: &str) -> String {
    location.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// Whether `name` is the pinned key file of an earlier start of the payload
/// on the device at `port`: `known_hosts-PORT-BOOTID`, or the older
/// `known_hosts-BOOTID` kept for whatever device was there.
fn earlier_start(name: &str, port: &str) -> bool {
    let Some(rest) = name.strip_prefix("known_hosts-") else {
        return false;
    };
    let boot_id = |s: &str| s.len() == 36 && s.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit());
    boot_id(rest) || rest.strip_prefix(port).and_then(|r| r.strip_prefix('-')).is_some_and(boot_id)
}

/// The `ssh` command line, made to go out through the device's own network
/// interface where this computer found it.
fn through(argv: Vec<OsString>, target: &Target) -> Result<Vec<OsString>> {
    let Some(interface) = &target.interface else {
        return Ok(argv);
    };
    let program = std::env::current_exe().context("this program's path")?;
    let program = program.to_str().ok_or_else(|| Error::new(Code::Unsupported, "this program's path is not UTF-8"))?;
    // Installed systems already have the unit-based ProxyCommand used by
    // their generated SSH configuration. On Linux use that same selector
    // for Orchard commands, so each proxy invocation resolves the current
    // interface instead of reusing a name captured before udev renamed it.
    #[cfg(target_os = "linux")]
    if target.device.system == Some(System::Installed) {
        if let Some(unit) = target.device.identity.unit.as_deref()
            .filter(|unit| unit.len() == 12 && unit.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Ok(ssh::through(argv, &proxy::unit_command(program, unit)));
        }
    }
    Ok(ssh::through(argv, &proxy::command(program, interface)))
}

/// The `ssh` command line `argv` (to [`ssh::HOST`]) going out through the
/// USB network interface of the one running Orchard system on `board`
/// (`BOARD:` in its USB serial), so it reaches that device and no other
/// Orchard device on the cable at the same time. Unchanged where this
/// computer shows no such interface; refused where several devices of that
/// board run.
pub fn through_board(argv: Vec<OsString>, board: &str) -> Result<Vec<OsString>> {
    let listed = orchard_usb::list().map_err(|e| Error::new(Code::Usb, e.to_string()))?;
    let running: Vec<usize> = (0..listed.len())
        .filter(|&i| listed[i].mode == Mode::Linux && listed[i].system.is_some() && listed[i].identity.board.as_deref() == Some(board))
        .collect();
    match running.as_slice() {
        [] => Ok(argv),
        [one] => through(argv, &Chosen(*one).found(&listed)),
        _ => Err(Error::new(Code::Refused, format!("{} devices of board {board} run Orchard on USB: unplug all but one", running.len()))),
    }
}

/// The running installed system the selector means, for [`grant`] (as
/// [`target`] chooses it), and the user an install here remembered for it,
/// if any.
pub fn installed(cache: &Path, device: &Selector) -> Result<(Target, Option<String>)> {
    let listed = orchard_usb::list().map_err(|e| Error::new(Code::Usb, e.to_string()))?;
    let chosen = choose(&listed, &orchard_device::session::in_session(device), Some(System::Installed))?;
    let target = chosen.found(&listed);
    let user = Keys::new(cache).user(None, target.device.identity.unit.as_deref()).ok();
    Ok((target, user))
}

/// Whether `user` can be a user name on the system.
pub fn valid_user(user: &str) -> bool {
    ssh::valid_user(user)
}

/// Signs in as `user` with `password` on the installed system's serial
/// console and adds `keys` to their `authorized_keys` ([`access`]).
pub fn grant(target: &Target, user: &str, password: &str, keys: &[String]) -> Result<()> {
    if !ssh::valid_user(user) {
        return Err(Error::new(Code::InvalidInput, format!("{user:?} is not a user name")));
    }
    let port = target.console.as_deref().ok_or_else(|| Error::new(Code::NotFound, "the installed system shows no USB serial console here"))?;
    target.check()?;
    access::Login::new(Tty::open(port)?).grant(user, password, keys)
}

/// Where `/proc/mtd` lists the partition named `adt`: its number and size.
/// m1n1 gives every Linux it starts Apple's device tree as that partition.
fn adt_partition(table: &str) -> Result<(u32, usize)> {
    let mut found = table.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        let number = words.next()?.strip_prefix("mtd")?.strip_suffix(':')?.parse::<u32>().ok()?;
        let size = usize::from_str_radix(words.next()?, 16).ok()?;
        (words.nth(1)? == "\"adt\"" && words.next().is_none()).then_some((number, size))
    });
    match (found.next(), found.next()) {
        (Some((number, size)), None) if (8..=serial::LIMIT).contains(&size) => Ok((number, size)),
        (Some(_), None) => Err(Error::new(Code::Format, "the device tree's partition has a size that cannot be right")),
        _ => Err(Error::new(Code::NotFound, "this system has not exactly one partition named adt")
            .hint("m1n1 gives it to the Linux it starts; a 32-bit board's loader gives none")),
    }
}

/// Apple's device tree as the running RAM payload has it, read over its USB
/// serial console, and the device it came from. Nothing is written there.
pub fn adt(device: &Selector) -> Result<(Target, Vec<u8>)> {
    let target = target(device)?;
    if !target.payload() {
        return Err(Error::new(Code::Unsupported, "an installed system's serial console is a login, not a shell")
            .hint("capture the device tree from a RAM payload on the same device"));
    }
    let mut console = console(&target)?;
    let (code, table) = console.run("cat /proc/mtd", Duration::from_secs(15))?;
    if code != 0 {
        return Err(Error::new(Code::NotFound, "the payload has no /proc/mtd"));
    }
    let (number, size) = adt_partition(&table)?;
    let tree = console.capture_exact(&format!("cat /dev/mtd{number}"), size, Duration::from_secs(90))?;
    target.check()?;
    Ok((target, tree))
}

/// The serial console of a payload or of the install system, opened.
fn console(target: &Target) -> Result<Console<Tty>> {
    if !target.payload() && !target.installing() {
        return Err(Error::new(Code::Unsupported, "an installed system's serial console is a login, not a shell")
            .hint("--serial is for RAM payloads and the install system"));
    }
    let port = target.console.as_deref().ok_or_else(|| Error::new(Code::NotFound, "the device has no USB serial port here"))?;
    target.check()?;
    Ok(Console::new(Tty::open(port)?))
}

fn status(command: &mut Command) -> Result<i32> {
    let status = command.status().map_err(|e| Error::new(Code::NotFound, e.to_string()).context("ssh"))?;
    Ok(status.code().unwrap_or(255))
}

/// A shell on the system, at this terminal. Its exit status.
pub fn shell(cache: &Path, reach: &Reach) -> Result<i32> {
    let argv = connect(cache, reach)?;
    let (address, options) = argv.split_last().expect("ssh and its address");
    status(Command::new(&options[0]).args(&options[1..]).arg("-t").arg(address))
}

/// How long a command over the serial console may take.
const OVER_SERIAL: Duration = Duration::from_secs(600);

/// `line` on a serial console: its exit status and what it printed, with
/// the console's line ends made plain.
fn over_serial<W: serial::Wire>(console: &mut Console<W>, line: &str) -> Result<(i32, String)> {
    let (code, printed) = console.run(&format!("{PATH}{line}"), OVER_SERIAL)?;
    Ok((i32::from(code), printed.replace("\r\n", "\n")))
}

/// Runs `words` as one command on the system. Its exit status. On the
/// install system over its serial console: what it printed comes at its end,
/// up to 64 KB.
pub fn exec(cache: &Path, reach: &Reach, words: &[String]) -> Result<i32> {
    let line = words.iter().map(|word| quote(word)).collect::<Vec<_>>().join(" ");
    if reach.host.is_none() && !reach.ram {
        let target = target(&reach.device)?;
        if target.installing() {
            let (code, printed) = over_serial(&mut console(&target)?, &line)?;
            print!("{printed}");
            return Ok(code);
        }
    }
    let argv = connect(cache, reach)?;
    status(Command::new(&argv[0]).args(&argv[1..]).arg(format!("{PATH}{line}")))
}

/// A file that was copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copied {
    pub from: String,
    pub to: String,
    pub size: u64,
    pub sha256: String,
}

fn sha256_of(path: &Path) -> Result<(String, u64)> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).context(path.display())?;
    let (mut hash, mut size, mut block) = (Sha256::new(), 0u64, vec![0u8; 1 << 20]);
    loop {
        let n = file.read(&mut block).context(path.display())?;
        if n == 0 {
            break;
        }
        hash.update(&block[..n]);
        size += n as u64;
    }
    Ok((hash.finalize().iter().map(|b| format!("{b:02x}")).collect(), size))
}

/// The checksum in what `sha256sum` printed.
fn remote_sha256(printed: &str) -> Result<String> {
    let first = printed.trim().split_whitespace().next().unwrap_or("");
    match first.len() == 64 && first.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        true => Ok(first.to_owned()),
        false => {
            let tail: String = printed.trim().chars().rev().take(200).collect::<Vec<_>>().into_iter().rev().collect();
            Err(Error::new(Code::Format, format!("the device gave no checksum: {tail}")))
        }
    }
}

/// One command over SSH, its output captured.
fn asked(argv: &[OsString], command: &str) -> Result<String> {
    let output = Command::new(&argv[0])
        .args(&argv[1..])
        .arg(command)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| Error::new(Code::NotFound, e.to_string()).context("ssh"))?;
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        false => Err(Error::new(Code::Refused, format!("{command} failed on the device ({})", output.status))),
    }
}

/// One transfer over SSH. A connection that drops (the device can stall
/// under load until SSH gives up) is made again once, and the file starts
/// over. Returns the command line that worked.
fn transfer(
    cache: &Path,
    reach: &Reach,
    mut argv: Vec<OsString>,
    command: &str,
    stream: &dyn Fn() -> Result<(Stdio, Stdio)>,
) -> Result<Vec<OsString>> {
    for attempt in 1..=2 {
        let (input, output) = stream()?;
        let status = Command::new(&argv[0])
            .args(&argv[1..])
            .arg(command)
            .stdin(input)
            .stdout(output)
            .status()
            .map_err(|e| Error::new(Code::NotFound, e.to_string()).context("ssh"))?;
        match status.code() {
            Some(0) => return Ok(argv),
            Some(255) | None if attempt == 1 => {
                eprintln!("The connection to the device dropped; connecting again");
                argv = connect(cache, reach)?;
            }
            Some(255) | None => return Err(Error::new(Code::Io, "the transfer failed: the connection to the device dropped twice")),
            Some(code) => return Err(Error::new(Code::Refused, format!("the transfer failed on the device (exit {code})"))),
        }
    }
    unreachable!("two attempts, each returns or connects again")
}

/// Copies a file of this computer to the system. It is written beside its
/// place, checked, and moved there only when its checksum is the file's.
pub fn push(cache: &Path, reach: &Reach, local: &Path, remote: &str, over_serial: bool) -> Result<Copied> {
    if over_serial && (reach.host.is_some() || reach.ram) {
        return Err(Error::new(Code::InvalidInput, "--serial is the cable: not with --host or --ram"));
    }
    let (expected, size) = sha256_of(local)?;
    let part = format!("{remote}.part");
    let (to, to_part) = (quote(remote), quote(&part));
    let actual = if over_serial {
        if size == 0 {
            return Err(Error::new(Code::InvalidInput, "the file is empty; a serial transfer sends at least one byte").hint("over SSH (without --serial) an empty file is copied too"));
        }
        if size as usize > serial::LIMIT {
            return Err(Error::new(Code::TooLarge, "a serial transfer is up to 16 MiB; larger files go over SSH"));
        }
        let mut console = console(&target(&reach.device)?)?;
        let data = std::fs::read(local).context(local.display())?;
        // Asked first, in a shell of its own: a place that cannot be written
        // ends here, before any byte of the file is sent.
        if console.run(&format!(": > {to_part}"), Duration::from_secs(25))?.0 != 0 {
            return Err(Error::new(Code::Refused, format!("{part}: the device cannot write there")));
        }
        console.send_file(&to_part, &data, Duration::from_secs(60 + size / 8000))?;
        let (code, printed) = console.run(&format!("sha256sum {to_part}"), Duration::from_secs(25))?;
        let actual = match code {
            0 => remote_sha256(&printed)?,
            _ => String::new(),
        };
        if actual == expected && console.run(&format!("mv {to_part} {to}"), Duration::from_secs(25))?.0 != 0 {
            return Err(Error::new(Code::Refused, format!("{remote}: copied as {part}, but it could not be moved into place")));
        }
        actual
    } else {
        let argv = connect(cache, reach)?;
        let argv = transfer(cache, reach, argv, &format!("cat > {to_part}"), &|| {
            Ok((std::fs::File::open(local).context(local.display())?.into(), Stdio::inherit()))
        })?;
        let actual = remote_sha256(&asked(&argv, &format!("sha256sum {to_part}"))?)?;
        if actual == expected {
            asked(&argv, &format!("mv {to_part} {to}"))?;
        }
        actual
    };
    if actual != expected {
        return Err(Error::new(Code::Format, format!("{remote}: the checksum differs after the transfer; left as {part}")));
    }
    Ok(Copied { from: local.display().to_string(), to: remote.to_owned(), size, sha256: expected })
}

/// Copies a file of the system to this computer. It is written beside its
/// place and moved there only when its checksum is the file's.
pub fn pull(cache: &Path, reach: &Reach, remote: &str, local: &Path, over_serial: bool) -> Result<Copied> {
    if over_serial && (reach.host.is_some() || reach.ram) {
        return Err(Error::new(Code::InvalidInput, "--serial is the cable: not with --host or --ram"));
    }
    let from = quote(remote);
    let mut name = local.file_name().ok_or_else(|| Error::new(Code::InvalidInput, "the local path names no file"))?.to_owned();
    name.push(".part");
    let part = local.with_file_name(name);
    let expected = if over_serial {
        let mut console = console(&target(&reach.device)?)?;
        let (code, printed) = console.run(&format!("wc -c < {from}; sha256sum {from}"), Duration::from_secs(25))?;
        let mut words = printed.split_whitespace();
        let size = words.next().filter(|_| code == 0).and_then(|n| n.parse::<usize>().ok());
        let (Some(size), Some(sum)) = (size, words.next()) else {
            return Err(Error::new(Code::NotFound, format!("{remote}: not readable on the device")));
        };
        let expected = remote_sha256(sum)?;
        let data = console.capture_exact(&format!("cat {from}"), size, Duration::from_secs(60 + size as u64 / 8000))?;
        std::fs::write(&part, data).context(part.display())?;
        expected
    } else {
        let argv = connect(cache, reach)?;
        let expected = remote_sha256(&asked(&argv, &format!("sha256sum {from}"))?)?;
        transfer(cache, reach, argv, &format!("cat {from}"), &|| {
            Ok((Stdio::null(), std::fs::File::create(&part).context(part.display())?.into()))
        })?;
        expected
    };
    let (actual, size) = sha256_of(&part)?;
    if actual != expected {
        return Err(Error::new(Code::Format, format!("{remote}: the checksum differs after the transfer; left as {}", part.display())));
    }
    std::fs::rename(&part, local).context(local.display())?;
    Ok(Copied { from: remote.to_owned(), to: local.display().to_string(), size, sha256: expected })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(system: Option<System>, location: &str) -> Device {
        Device {
            mode: Mode::Linux,
            system,
            location: location.into(),
            address: 1,
            product: None,
            identity: orchard_usb::Identity::default(),
            approval_pending: false,
        }
    }

    // This is a connection-plan contract, not a live networking test.
    // Linux can rename an interface between USB discovery and the eventual
    // ProxyCommand. Rebuilding the plan with the same selected device but
    // a new interface name should not change the identity used by the proxy.
    #[cfg(target_os = "linux")]
    fn installed_proxy(location: &str, unit: &str, interface: &str) -> String {
        let mut selected = device(Some(System::Installed), location);
        selected.identity.unit = Some(unit.into());
        let target = Target {
            device: selected,
            console: None,
            interface: Some(interface.into()),
        };
        let alias = alias(unit);
        let argv = ssh::system(
            Path::new("identity"),
            Path::new("known_hosts"),
            "tablet",
            ssh::HOST,
            Some(&alias),
        );
        through(argv, &target)
            .unwrap()
            .iter()
            .find_map(|arg| arg.to_str()?.strip_prefix("ProxyCommand=").map(str::to_owned))
            .expect("a selected USB system has a proxy")
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_same_installed_device_keeps_its_proxy_identity_across_a_rename() {
        let before = installed_proxy("001-2.3", "0123456789ab", "usb0");
        let after = installed_proxy("001-2.3", "0123456789ab", "enx020000000001");
        assert_eq!(before, after, "a transient interface name changed the connection plan");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_reused_interface_name_does_not_identify_another_installed_device() {
        let before = installed_proxy("001-2.3", "0123456789ab", "usb0");
        let foreign = installed_proxy("001-2.4", "abcdef012345", "usb0");
        assert_ne!(before, foreign, "the same transient name selected different USB devices");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_named_installed_system_resolves_by_unit_at_proxy_invocation() {
        let command = installed_proxy("001-2.3", "0123456789ab", "usb0");
        assert!(command.ends_with("net-proxy --unit 0123456789ab %h %p"), "{command}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_legacy_installed_system_retains_its_selected_interface() {
        let target = Target {
            device: device(Some(System::Installed), "001-2.3"),
            console: None,
            interface: Some("usb0".into()),
        };
        let argv = ssh::system(Path::new("identity"), Path::new("known_hosts"), "tablet", ssh::HOST, None);
        let args = through(argv, &target).unwrap();
        assert!(args.iter().any(|arg| {
            arg.to_str().is_some_and(|s| s.starts_with("ProxyCommand=") && s.ends_with("net-proxy --interface usb0 %h %p"))
        }));
        // A malformed unit must not invoke the special "any" selector.
        let command = installed_proxy("001-2.3", "any", "usb0");
        assert!(command.ends_with("net-proxy --interface usb0 %h %p"), "{command}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_ram_payload_without_a_unit_retains_its_selected_interface() {
        let target = Target {
            device: device(Some(System::Ram), "001-2.3"),
            console: None,
            interface: Some("usb0".into()),
        };
        let argv = ssh::payload(Path::new("identity"), Path::new("known_hosts"), ssh::HOST, true);
        let args = through(argv, &target).unwrap();
        assert!(args.iter().any(|arg| {
            arg.to_str().is_some_and(|s| s.starts_with("ProxyCommand=") && s.ends_with("net-proxy --interface usb0 %h %p"))
        }));
        assert!(args.iter().any(|arg| arg == "StrictHostKeyChecking=yes"));
    }

    /// tools#453: the install system was signed in to as the installed
    /// system of the same unit, and its host key refused.
    #[test]
    fn the_install_system_is_reached_over_its_console() {
        let target = |system| Target { device: device(Some(system), "1"), console: None, interface: None };
        assert!(target(System::Install).installing() && !target(System::Install).payload());
        assert!(!target(System::Ram).installing() && !target(System::Installed).installing());
        // Its console is opened (there is no port in this test); an
        // installed system's is a login.
        assert_eq!(console(&target(System::Install)).err().unwrap().code, Code::NotFound);
        assert_eq!(console(&target(System::Installed)).err().unwrap().code, Code::Unsupported);
        let script = serial::tests::Script::new(true, |line| {
            assert!(line.contains("uname") && line.contains("/usr/sbin"), "{line}");
            (b"Linux\r\n7.4\r\n".to_vec(), 3)
        });
        let (code, printed) = over_serial(&mut Console::new(script), "uname -a").unwrap();
        assert_eq!(code, 3);
        assert!(printed.contains("Linux\n7.4") && !printed.contains('\r'), "{printed:?}");
    }

    #[test]
    fn one_running_system_is_chosen_and_two_need_a_name() {
        let ram = device(Some(System::Ram), "1");
        let installed = device(Some(System::Installed), "2");
        let other = device(None, "3");
        let any = Selector::default();
        let at = |location: &str| Selector { location: Some(location.into()), ..Selector::default() };
        let pick = |listed: &[Device], device: &Selector, system| choose(listed, device, system).map(|Chosen(i)| listed[i].location.clone());
        let code = |listed: &[Device], device: &Selector, system| choose(listed, device, system).err().unwrap().code;
        // Alone, each is found without a name.
        assert_eq!(pick(&[other.clone(), ram.clone()], &any, None).unwrap(), "1");
        assert_eq!(pick(&[other.clone(), installed.clone()], &any, None).unwrap(), "2");
        assert_eq!(code(&[other.clone()], &any, None), Code::NoDevice);
        // Two running systems: another session's device is never guessed.
        let both = [other.clone(), installed.clone(), ram.clone()];
        assert_eq!(code(&both, &any, None), Code::Ambiguous);
        assert_eq!(code(&[ram.clone(), device(Some(System::Ram), "4")], &any, None), Code::Ambiguous);
        assert_eq!(pick(&both, &at("1"), None).unwrap(), "1");
        assert_eq!(pick(&both, &at("2"), None).unwrap(), "2");
        assert_eq!(code(&both, &at("3"), None), Code::NoDevice);
        assert_eq!(code(&both, &at("9"), None), Code::NoDevice);
        // An installed system is what ssh-access wants: the payload beside
        // it is no question, but naming the payload is a mistake.
        assert_eq!(pick(&both, &any, Some(System::Installed)).unwrap(), "2");
        assert_eq!(code(&both, &at("1"), Some(System::Installed)), Code::NoDevice);
        // By ECID, in any spelling.
        let mut known = ram.clone();
        known.identity.ecid = Some("000A45D028BBE0A6".into());
        let by_ecid = Selector { ecid: Some("0xa45d028bbe0a6".into()), ..Selector::default() };
        assert_eq!(pick(&[installed.clone(), known], &by_ecid, None).unwrap(), "1");
        // By board (--device): only the systems of that board, as their
        // serial names it.
        let of = |board: &str, location: &str| {
            let mut d = device(Some(System::Installed), location);
            d.identity.board = Some(board.into());
            d
        };
        let tablets = [of("j71b", "5"), of("j71b", "6"), of("n42", "7")];
        let board = |b: &str| Selector { board: Some(b.into()), ..Selector::default() };
        assert_eq!(pick(&tablets, &board("n42"), None).unwrap(), "7");
        assert_eq!(pick(&tablets, &board("N42"), None).unwrap(), "7");
        assert_eq!(code(&tablets, &board("j71b"), None), Code::Ambiguous);
        assert_eq!(code(&tablets, &board("tank"), None), Code::NoDevice);
        assert_eq!(pick(&tablets, &Selector { location: Some("6".into()), ..board("j71b") }, None).unwrap(), "6");
        let several = choose(&tablets, &board("j71b"), None).err().unwrap();
        assert!(several.hint.unwrap().contains("--device BOARD"));
    }

    #[test]
    fn each_device_keeps_its_own_pinned_key() {
        let boot = "0b1c2d3e-0000-4000-8000-0123456789ab";
        assert_eq!(port_name("0x2100000"), "0x2100000");
        assert_eq!(port_name("001-2.3"), "001-2-3");
        assert!(earlier_start(&format!("known_hosts-0x2100000-{boot}"), "0x2100000"));
        assert!(earlier_start(&format!("known_hosts-{boot}"), "0x2100000"));
        assert!(!earlier_start(&format!("known_hosts-0x1100000-{boot}"), "0x2100000"));
        assert!(!earlier_start("network_known_hosts", "0x2100000"));
        assert!(!earlier_start("id_ed25519", "0x2100000"));
    }

    #[test]
    fn a_payloads_start_and_key_come_off_its_console() {
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIabc";
        let (boot, got) = boot_and_key(&format!("\r\n0B1c2d3e-0000-4000-8000-0123456789ab\r\n{key}\r\n")).unwrap();
        assert_eq!((boot.as_str(), got.as_str()), ("0b1c2d3e-0000-4000-8000-0123456789ab", key));
        assert!(boot_and_key(&format!("not-a-boot-id\n{key}\n")).is_err());
        assert!(boot_and_key("0b1c2d3e-0000-4000-8000-0123456789ab\n").is_err());
    }

    #[test]
    fn checksums_and_users_are_read_strictly() {
        let sum = "a".repeat(64);
        assert_eq!(remote_sha256(&format!("{sum}  /tmp/x\n")).unwrap(), sum);
        assert!(remote_sha256("sha256sum: /tmp/x: No such file\n").is_err());
        assert!(remote_sha256(&"A".repeat(64)).is_err());

        let dir = tempfile::tempdir().unwrap();
        let keys = Keys::new(dir.path());
        assert_eq!(keys.user(None, None).unwrap_err().code, Code::InvalidInput);
        assert_eq!(keys.user(Some("tablet"), None).unwrap(), "tablet");
        assert!(keys.user(Some("-oProxyCommand=x"), None).is_err());
        // What an install with SSH allowed leaves (runtime's ssh_keys).
        std::fs::create_dir_all(dir.path().join("private/ssh")).unwrap();
        std::fs::write(dir.path().join("private/ssh/user"), "tablet\n").unwrap();
        assert_eq!(keys.user(None, None).unwrap(), "tablet");
        // A second tablet has its own user; one this computer did not
        // install falls back to the last install's.
        std::fs::write(dir.path().join("private/ssh/user-0123456789ab"), "other\n").unwrap();
        assert_eq!(keys.user(None, Some("0123456789ab")).unwrap(), "other");
        assert_eq!(keys.user(None, Some("ffffffffffff")).unwrap(), "tablet");
        assert_eq!(keys.user(Some("named"), Some("0123456789ab")).unwrap(), "named");
        assert_eq!(alias("0123456789ab"), "orchard-0123456789ab");
        // No key yet: said, with what makes one.
        assert!(keys.payload_identity().unwrap_err().hint.unwrap().contains("orchard build"));
        assert!(keys.system_identity().unwrap_err().hint.unwrap().contains("install --ssh"));
    }

    #[test]
    fn an_address_given_by_hand_needs_no_device() {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["private/ram-ssh", "private/ssh"] {
            std::fs::create_dir_all(dir.path().join(sub)).unwrap();
            std::fs::write(dir.path().join(sub).join("id_ed25519"), "key").unwrap();
        }
        let reach = |user: Option<&str>, host: Option<&str>, ram| Reach { user: user.map(str::to_owned), host: host.map(str::to_owned), ram, device: Selector::default() };
        let argv = connect(dir.path(), &reach(None, Some("10.0.0.5"), true)).unwrap();
        assert_eq!(argv.last().unwrap(), "root@10.0.0.5");
        let argv = connect(dir.path(), &reach(Some("tablet"), Some("ipad.local"), false)).unwrap();
        assert_eq!(argv.last().unwrap(), "tablet@ipad.local");
        for bad in [reach(None, None, true), reach(Some("tablet"), Some("10.0.0.5"), true), reach(None, Some("-oX=y"), true), reach(None, Some("10.0.0.5"), false)] {
            assert_eq!(connect(dir.path(), &bad).unwrap_err().code, Code::InvalidInput, "{bad:?}");
        }
    }

    #[test]
    fn the_device_trees_partition_is_found_by_its_name() {
        let table = "dev:    size   erasesize  name\nmtd0: 00100000 00001000 \"nvram\"\nmtd1: 00054000 00004000 \"adt\"\n";
        assert_eq!(adt_partition(table).unwrap(), (1, 0x54000));
        assert_eq!(adt_partition("mtd0: 00100000 00001000 \"nvram\"\n").unwrap_err().code, Code::NotFound);
        let twice = format!("{table}mtd2: 00054000 00004000 \"adt\"\n");
        assert_eq!(adt_partition(&twice).unwrap_err().code, Code::NotFound);
        assert_eq!(adt_partition("mtd1: 00000004 00004000 \"adt\"\n").unwrap_err().code, Code::Format);
        assert_eq!(adt_partition("mtd1: 02000000 00004000 \"adt\"\n").unwrap_err().code, Code::Format);
        // A name that only starts or ends like it is another partition.
        assert!(adt_partition("mtd1: 00054000 00004000 \"adt\" x\nmtd2: 00054000 00004000 \"adt2\"\n").is_err());
    }

    #[test]
    fn a_file_is_hashed_with_its_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"abc").unwrap();
        let (sum, size) = sha256_of(&path).unwrap();
        assert_eq!(size, 3);
        assert_eq!(sum, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
