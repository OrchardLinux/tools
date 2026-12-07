//! Private SSH transports used by the external resize transaction.
//!
//! A restored iOS device takes a password once. Orchard leaves that secret in
//! the terminal and keeps only an OpenSSH control socket. Recovery transports
//! use a copied transaction key. Their host key comes from the native payload
//! provider or is learned after serial identity proves the Linux recovery boot.
use orchard_cache::{Code, Context, Error, Result};
use sha2::{Digest, Sha256};
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const CONTROL_PERSIST: &str = "30m";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const ADMISSION_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const READY_CHECK_TIMEOUT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(25);
const MAX_KEY_BYTES: u64 = 64 << 10;
const MAX_KNOWN_HOSTS_BYTES: u64 = 32 << 10;
static TEMPORARY: AtomicU64 = AtomicU64::new(0);

/// The fields passed to the external driver's `ssh` request member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTransport {
    pub alias: String,
    pub config: PathBuf,
    pub known_hosts: PathBuf,
    kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    Ios,
    RecoveryPinned,
    RecoveryLearnAfterIdentity,
}

/// A route supplied by a board-pinned native recovery provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryEndpoint {
    UsbMux { udid: String },
    UsbNetwork { interface: String },
}

/// Whether a live admission reused an authenticated master or opened one by
/// asking in the caller's terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Reused,
    Opened,
    Pinned,
    Learned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandOutcome {
    Success,
    Failed,
    TimedOut,
}

/// Executes SSH command lines. The real implementation inherits the terminal
/// only for the one call which may ask for host-key and password approval.
pub trait SshRunner {
    fn run(
        &mut self,
        argv: &[OsString],
        interactive: bool,
        timeout: Duration,
    ) -> std::io::Result<CommandOutcome>;

    fn open_master(
        &mut self,
        argv: &[OsString],
        ready: &[OsString],
        timeout: Duration,
    ) -> std::io::Result<CommandOutcome>;
}

pub struct ProcessRunner;

impl SshRunner for ProcessRunner {
    fn run(
        &mut self,
        argv: &[OsString],
        interactive: bool,
        timeout: Duration,
    ) -> std::io::Result<CommandOutcome> {
        let mut child = spawn_group(argv, interactive)?;
        let pid = child.id() as i32;
        let deadline = Instant::now() + timeout;
        let outcome = loop {
            match child.try_wait() {
                Err(error) => {
                    stop_group(pid, &mut child);
                    return Err(error);
                }
                Ok(Some(status)) if status.success() => break CommandOutcome::Success,
                Ok(Some(_)) => break CommandOutcome::Failed,
                Ok(None) if Instant::now() >= deadline => break CommandOutcome::TimedOut,
                Ok(None) => std::thread::sleep(POLL),
            }
        };
        stop_group(pid, &mut child);
        Ok(outcome)
    }

    fn open_master(
        &mut self,
        argv: &[OsString],
        ready: &[OsString],
        timeout: Duration,
    ) -> std::io::Result<CommandOutcome> {
        let mut master = spawn_group(argv, true)?;
        let pid = master.id() as i32;
        let deadline = Instant::now() + timeout;
        loop {
            match master.try_wait() {
                Ok(Some(_)) => {
                    stop_group(pid, &mut master);
                    return Ok(CommandOutcome::Failed);
                }
                Ok(None) => {}
                Err(error) => {
                    stop_group(pid, &mut master);
                    return Err(error);
                }
            }
            let now = Instant::now();
            if now >= deadline {
                stop_group(pid, &mut master);
                return Ok(CommandOutcome::TimedOut);
            }
            let check = deadline
                .saturating_duration_since(now)
                .min(READY_CHECK_TIMEOUT);
            let checked = match self.run(ready, false, check) {
                Ok(outcome) => outcome,
                Err(error) => {
                    stop_group(pid, &mut master);
                    return Err(error);
                }
            };
            match checked {
                CommandOutcome::Success => {
                    // The transaction later closes this foreground master
                    // with `ssh -O exit`; its reaper prevents a zombie.
                    std::thread::spawn(move || {
                        let _ = master.wait();
                    });
                    return Ok(CommandOutcome::Success);
                }
                CommandOutcome::Failed | CommandOutcome::TimedOut => {}
            }
            std::thread::sleep(POLL);
        }
    }
}

impl SshTransport {
    /// Creates the frozen iOS transport for one selected normal-mode device.
    /// `records` is the transaction's private mode-0700 directory.
    pub fn ios(
        records: &Path,
        ecid: u64,
        udid: &str,
        orchard_program: &Path,
    ) -> Result<SshTransport> {
        require_private_directory(records)?;
        validate_target(ecid, udid)?;
        let orchard_program = executable(orchard_program, "Orchard USB proxy program")?;
        let alias = format!("orchard-resize-ios-{ecid:x}");
        let known_hosts = records.join("ios-known-hosts");
        private_file_if_missing(&known_hosts)?;
        let control_directory = short_control_directory(records)?;
        let control_path = control_directory.join("ssh-control");
        let config = records.join("ios-ssh-config");
        let text = ios_config(&alias, &known_hosts, &control_path, &orchard_program, udid)?;
        atomic_private(&config, text.as_bytes())?;
        Ok(SshTransport {
            alias,
            config,
            known_hosts,
            kind: Kind::Ios,
        })
    }

    /// Creates a native recovery transport whose provider supplied the host
    /// key. The board route selects either usbmux or one USB interface.
    pub fn native_recovery(
        records: &Path,
        ecid: u64,
        boot_id: &str,
        endpoint: RecoveryEndpoint,
        orchard_program: &Path,
        identity: &Path,
        host_key: &str,
    ) -> Result<SshTransport> {
        let alias = recovery_alias("native", ecid, boot_id)?;
        recovery(
            records,
            &alias,
            "native",
            endpoint,
            orchard_program,
            identity,
            Some(host_key),
            Kind::RecoveryPinned,
        )
    }

    /// Creates the Linux recovery transport after the serial receiver proved
    /// the board, ECID and boot ID on the selected USB interface.
    pub fn linux_recovery_after_identity(
        records: &Path,
        ecid: u64,
        boot_id: &str,
        interface: &str,
        orchard_program: &Path,
        identity: &Path,
    ) -> Result<SshTransport> {
        let alias = recovery_alias("linux", ecid, boot_id)?;
        recovery(
            records,
            &alias,
            "linux",
            RecoveryEndpoint::UsbNetwork {
                interface: interface.to_owned(),
            },
            orchard_program,
            identity,
            None,
            Kind::RecoveryLearnAfterIdentity,
        )
    }

    /// Opens or reuses the password-authenticated iOS master. OpenSSH owns
    /// the prompt and secret; Orchard receives only the exit status.
    pub fn admit(&self) -> Result<Admission> {
        self.admit_with(&mut ProcessRunner)
    }

    pub fn admit_with(&self, runner: &mut impl SshRunner) -> Result<Admission> {
        match self.kind {
            Kind::Ios => self.admit_ios(runner),
            Kind::RecoveryPinned => self.admit_pinned_recovery(runner),
            Kind::RecoveryLearnAfterIdentity => self.admit_learning_recovery(runner),
        }
    }

    /// Ends the admitted master before a requested reboot or at transaction
    /// completion. A device reboot may already have removed it.
    pub fn close(&self) {
        if self.kind == Kind::Ios {
            let mut runner = ProcessRunner;
            let _ = runner.run(&self.control("exit"), false, COMMAND_TIMEOUT);
        }
    }

    fn admit_ios(&self, runner: &mut impl SshRunner) -> Result<Admission> {
        if checked_run(
            runner,
            &self.control("check"),
            false,
            COMMAND_TIMEOUT,
            "check iOS SSH master",
        )? {
            require_known_host(&self.known_hosts, &self.alias)?;
            if checked_run(
                runner,
                &self.probe(false),
                false,
                COMMAND_TIMEOUT,
                "probe reused iOS SSH master",
            )? {
                return Ok(Admission::Reused);
            }
            let _ = runner.run(&self.control("exit"), false, COMMAND_TIMEOUT);
            return Err(Error::new(
                Code::Refused,
                "the reused iOS SSH master failed its read-only probe",
            ));
        }
        if !checked_open(
            runner,
            &self.open(),
            &self.control("check"),
            ADMISSION_TIMEOUT,
            "open iOS SSH master",
        )? {
            return Err(Error::new(
                Code::Refused,
                "iOS refused the SSH password or host-key approval",
            )
            .hint(
                "confirm the restored jailbreak is active, then enter its current root password",
            ));
        }
        require_known_host(&self.known_hosts, &self.alias)?;
        if !checked_run(
            runner,
            &self.probe(false),
            false,
            COMMAND_TIMEOUT,
            "probe iOS SSH master",
        )? {
            let _ = runner.run(&self.control("exit"), false, COMMAND_TIMEOUT);
            return Err(Error::new(
                Code::Refused,
                "the admitted iOS SSH session did not pass its read-only probe",
            ));
        }
        Ok(Admission::Opened)
    }

    fn admit_pinned_recovery(&self, runner: &mut impl SshRunner) -> Result<Admission> {
        require_known_host(&self.known_hosts, &self.alias)?;
        if !checked_run(
            runner,
            &self.probe(false),
            false,
            COMMAND_TIMEOUT,
            "probe pinned recovery SSH",
        )? {
            return Err(Error::new(
                Code::Refused,
                "the pinned recovery SSH session did not pass its read-only probe",
            ));
        }
        Ok(Admission::Pinned)
    }

    fn admit_learning_recovery(&self, runner: &mut impl SshRunner) -> Result<Admission> {
        match known_host(&self.known_hosts, &self.alias)? {
            KnownHost::Pinned => {
                if !checked_run(
                    runner,
                    &self.probe(false),
                    false,
                    COMMAND_TIMEOUT,
                    "probe learned recovery SSH",
                )? {
                    return Err(Error::new(
                        Code::Refused,
                        "the learned recovery SSH session did not pass its read-only probe",
                    ));
                }
                Ok(Admission::Reused)
            }
            KnownHost::Empty => {
                if !checked_run(
                    runner,
                    &self.probe(true),
                    false,
                    COMMAND_TIMEOUT,
                    "learn recovery SSH host key",
                )? {
                    return Err(Error::new(
                        Code::Refused,
                        "the identity-bound recovery SSH session refused its keyed probe",
                    ));
                }
                require_known_host(&self.known_hosts, &self.alias)?;
                if !checked_run(
                    runner,
                    &self.probe(false),
                    false,
                    COMMAND_TIMEOUT,
                    "verify learned recovery SSH host key",
                )? {
                    return Err(Error::new(
                        Code::Refused,
                        "the learned recovery SSH host key failed a strict probe",
                    ));
                }
                Ok(Admission::Learned)
            }
        }
    }

    fn base(&self) -> Vec<OsString> {
        vec![
            "ssh".into(),
            "-F".into(),
            self.config.as_os_str().to_owned(),
        ]
    }

    fn control(&self, operation: &str) -> Vec<OsString> {
        let mut argv = self.base();
        argv.extend([
            OsString::from("-O"),
            operation.into(),
            self.alias.clone().into(),
        ]);
        argv
    }

    fn open(&self) -> Vec<OsString> {
        let mut argv = self.base();
        argv.extend([
            OsString::from("-o"),
            OsString::from("BatchMode=no"),
            OsString::from("-o"),
            OsString::from("StrictHostKeyChecking=ask"),
            OsString::from("-o"),
            OsString::from("ControlMaster=yes"),
            OsString::from("-o"),
            format!("ControlPersist={CONTROL_PERSIST}").into(),
            OsString::from("-MN"),
            self.alias.clone().into(),
        ]);
        argv
    }

    fn probe(&self, learn: bool) -> Vec<OsString> {
        let mut argv = self.base();
        if learn {
            argv.extend([
                OsString::from("-o"),
                OsString::from("StrictHostKeyChecking=accept-new"),
            ]);
        }
        argv.extend([
            OsString::from("-o"),
            OsString::from("BatchMode=yes"),
            self.alias.clone().into(),
            OsString::from(":"),
        ]);
        argv
    }
}

fn recovery(
    records: &Path,
    alias: &str,
    name: &str,
    endpoint: RecoveryEndpoint,
    orchard_program: &Path,
    identity: &Path,
    host_key: Option<&str>,
    kind: Kind,
) -> Result<SshTransport> {
    require_private_directory(records)?;
    let orchard_program = executable(orchard_program, "Orchard recovery proxy program")?;
    let identity = copy_private_identity(records, name, identity)?;
    let boot = alias
        .rsplit('-')
        .next()
        .ok_or_else(|| Error::new(Code::Format, "the recovery alias has no boot ID"))?;
    let known_hosts = records.join(format!("{name}-{boot}-known-hosts"));
    match host_key {
        Some(key) => {
            let key = validate_host_key(key)?;
            write_once_or_same(
                &known_hosts,
                format!("{alias} {key}\n").as_bytes(),
                "recovery known-hosts",
            )?;
        }
        None => private_file_if_missing(&known_hosts)?,
    }
    let proxy = recovery_proxy(&endpoint, &orchard_program)?;
    let config = records.join(format!("{name}-{boot}-ssh-config"));
    atomic_private(
        &config,
        recovery_config(alias, &known_hosts, &identity, &proxy)?.as_bytes(),
    )?;
    Ok(SshTransport {
        alias: alias.to_owned(),
        config,
        known_hosts,
        kind,
    })
}

fn ios_config(
    alias: &str,
    known_hosts: &Path,
    control_path: &Path,
    orchard_program: &Path,
    udid: &str,
) -> Result<String> {
    Ok(format!(
        "Host {alias}\n\
         \x20   HostName p105-ios-usb\n\
         \x20   User root\n\
         \x20   HostKeyAlias {alias}\n\
         \x20   UserKnownHostsFile {}\n\
         \x20   GlobalKnownHostsFile /dev/null\n\
         \x20   StrictHostKeyChecking yes\n\
         \x20   HashKnownHosts no\n\
         \x20   CheckHostIP no\n\
         \x20   BatchMode yes\n\
         \x20   PasswordAuthentication yes\n\
         \x20   KbdInteractiveAuthentication no\n\
         \x20   PreferredAuthentications password\n\
         \x20   NumberOfPasswordPrompts 1\n\
         \x20   PubkeyAuthentication no\n\
         \x20   ConnectTimeout 10\n\
         \x20   ConnectionAttempts 1\n\
         \x20   ServerAliveInterval 5\n\
         \x20   ServerAliveCountMax 3\n\
         \x20   ClearAllForwardings yes\n\
         \x20   ForwardAgent no\n\
         \x20   ControlMaster auto\n\
         \x20   ControlPersist {CONTROL_PERSIST}\n\
         \x20   ControlPath {}\n\
         \x20   HostKeyAlgorithms +ssh-rsa\n\
         \x20   ProxyCommand {} usbmux-proxy 22 {udid}\n",
        config_word(known_hosts.as_os_str())?,
        config_word(control_path.as_os_str())?,
        config_word(orchard_program.as_os_str())?,
    ))
}

fn recovery_config(
    alias: &str,
    known_hosts: &Path,
    identity: &Path,
    proxy: &str,
) -> Result<String> {
    Ok(format!(
        "Host {alias}\n\
         \x20   HostName 172.16.42.1\n\
         \x20   User root\n\
         \x20   HostKeyAlias {alias}\n\
         \x20   UserKnownHostsFile {}\n\
         \x20   GlobalKnownHostsFile /dev/null\n\
         \x20   StrictHostKeyChecking yes\n\
         \x20   HashKnownHosts no\n\
         \x20   CheckHostIP no\n\
         \x20   BatchMode yes\n\
         \x20   PasswordAuthentication no\n\
         \x20   KbdInteractiveAuthentication no\n\
         \x20   PubkeyAuthentication yes\n\
         \x20   IdentityFile {}\n\
         \x20   IdentitiesOnly yes\n\
         \x20   ConnectTimeout 10\n\
         \x20   ConnectionAttempts 1\n\
         \x20   ServerAliveInterval 5\n\
         \x20   ServerAliveCountMax 3\n\
         \x20   ClearAllForwardings yes\n\
         \x20   ForwardAgent no\n\
         \x20   ControlMaster no\n\
         \x20   ControlPath none\n\
         \x20   ControlPersist no\n\
         \x20   HostKeyAlgorithms ssh-ed25519\n\
         \x20   ProxyCommand {proxy}\n",
        config_word(known_hosts.as_os_str())?,
        config_word(identity.as_os_str())?,
    ))
}

fn recovery_proxy(endpoint: &RecoveryEndpoint, orchard_program: &Path) -> Result<String> {
    let program = orchard_program
        .to_str()
        .ok_or_else(|| Error::new(Code::Unsupported, "the Orchard program path is not UTF-8"))?;
    match endpoint {
        RecoveryEndpoint::UsbMux { udid } => {
            validate_udid(udid)?;
            Ok(format!(
                "{} usbmux-proxy 22 {udid}",
                config_word(orchard_program.as_os_str())?
            ))
        }
        RecoveryEndpoint::UsbNetwork { interface } => {
            if !orchard_usb::network_interface_name(interface) {
                return Err(Error::new(
                    Code::InvalidInput,
                    "the recovery USB network interface is invalid",
                ));
            }
            Ok(orchard_remote::proxy::command(program, interface))
        }
    }
}

fn checked_run(
    runner: &mut impl SshRunner,
    argv: &[OsString],
    interactive: bool,
    timeout: Duration,
    action: &str,
) -> Result<bool> {
    match runner.run(argv, interactive, timeout).context(action)? {
        CommandOutcome::Success => Ok(true),
        CommandOutcome::Failed => Ok(false),
        CommandOutcome::TimedOut => Err(Error::new(Code::Timeout, format!("{action} timed out"))),
    }
}

fn checked_open(
    runner: &mut impl SshRunner,
    argv: &[OsString],
    ready: &[OsString],
    timeout: Duration,
    action: &str,
) -> Result<bool> {
    match runner.open_master(argv, ready, timeout).context(action)? {
        CommandOutcome::Success => Ok(true),
        CommandOutcome::Failed => Ok(false),
        CommandOutcome::TimedOut => Err(Error::new(Code::Timeout, format!("{action} timed out"))),
    }
}

fn spawn_group(argv: &[OsString], interactive: bool) -> std::io::Result<Child> {
    let program = argv
        .first()
        .ok_or_else(|| std::io::Error::new(ErrorKind::InvalidInput, "empty SSH command"))?;
    let mut command = Command::new(program);
    command.args(&argv[1..]);
    if !interactive {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    }
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn()
}

fn stop_group(pid: i32, child: &mut Child) {
    unsafe {
        libc::killpg(pid, libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn recovery_alias(role: &str, ecid: u64, boot_id: &str) -> Result<String> {
    if ecid == 0 {
        return Err(Error::new(
            Code::InvalidInput,
            "the resize target has no ECID",
        ));
    }
    if !valid_boot_id(boot_id) {
        return Err(Error::new(
            Code::InvalidInput,
            "the recovery system has an invalid boot ID",
        ));
    }
    Ok(format!(
        "orchard-resize-{role}-{ecid:x}-{}",
        boot_id.replace('-', "")
    ))
}

fn valid_boot_id(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
        })
}

fn validate_target(ecid: u64, udid: &str) -> Result<()> {
    if ecid == 0 {
        return Err(Error::new(
            Code::InvalidInput,
            "the resize target has no ECID",
        ));
    }
    validate_udid(udid)
}

fn validate_udid(udid: &str) -> Result<()> {
    if !(8..=64).contains(&udid.len())
        || !udid
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(Error::new(
            Code::InvalidInput,
            "the resize target has an invalid iOS UDID",
        ));
    }
    Ok(())
}

fn executable(path: &Path, name: &str) -> Result<PathBuf> {
    let path = fs::canonicalize(path).context(format!("{name} {}", path.display()))?;
    let metadata = fs::metadata(&path).context(path.display())?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
        return Err(Error::new(
            Code::NotFound,
            format!("{name} is not an executable file"),
        ));
    }
    Ok(path)
}

fn config_word(value: &OsStr) -> Result<String> {
    let value = value
        .to_str()
        .ok_or_else(|| Error::new(Code::Unsupported, "an SSH state path is not UTF-8"))?
        .replace('%', "%%");
    Ok(format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

fn short_control_directory(records: &Path) -> Result<PathBuf> {
    let base = if Path::new("/private/tmp").is_dir() {
        Path::new("/private/tmp")
    } else {
        Path::new("/tmp")
    };
    let root = base.join(format!("orchard-resize-{}", unsafe { libc::geteuid() }));
    make_or_require_private_directory(&root)?;
    let canonical = fs::canonicalize(records).context(records.display())?;
    let digest = Sha256::digest(canonical.as_os_str().as_encoded_bytes());
    let component: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let transaction = root.join(component);
    make_or_require_private_directory(&transaction)?;
    Ok(transaction)
}

fn make_or_require_private_directory(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => require_private_directory(path),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let mut builder = DirBuilder::new();
            builder.mode(0o700);
            match builder.create(path) {
                Ok(()) => sync_parent(path)?,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(Error::from(error).context(path.display())),
            }
            require_private_directory(path)
        }
        Err(error) => Err(Error::from(error).context(path.display())),
    }
}

fn require_private_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context(path.display())?;
    if !metadata.file_type().is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o777 != 0o700
    {
        return Err(Error::new(
            Code::Refused,
            format!(
                "{} is not a current-user mode-0700 directory",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn private_file_if_missing(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => require_private_file(path, &metadata),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .context(path.display())?
                .sync_all()
                .context(path.display())?;
            sync_parent(path)
        }
        Err(error) => Err(Error::from(error).context(path.display())),
    }
}

fn require_private_file(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o777 != 0o600
        || metadata.nlink() != 1
    {
        return Err(Error::new(
            Code::Refused,
            format!(
                "{} is not a single-link current-user mode-0600 regular file",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn copy_private_identity(records: &Path, name: &str, source: &Path) -> Result<PathBuf> {
    let bytes = read_private_file(source, MAX_KEY_BYTES)?;
    if bytes.is_empty() {
        return Err(Error::new(
            Code::Format,
            "the recovery SSH identity has an invalid size",
        ));
    }
    let destination = records.join(format!("{name}-identity"));
    write_once_or_same(&destination, &bytes, "recovery SSH identity")?;
    Ok(destination)
}

fn write_once_or_same(path: &Path, bytes: &[u8], name: &str) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            require_private_file(path, &metadata)?;
            if read_private_file(path, bytes.len() as u64)? != bytes {
                return Err(Error::new(
                    Code::Refused,
                    format!("the existing {name} differs from this transaction"),
                ));
            }
            Ok(())
        }
        Err(error) if error.kind() == ErrorKind::NotFound => atomic_private(path, bytes),
        Err(error) => Err(Error::from(error).context(path.display())),
    }
}

fn read_private_file(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .context(path.display())?;
    let metadata = file.metadata().context(path.display())?;
    require_private_file(path, &metadata)?;
    if metadata.len() > limit {
        return Err(Error::new(
            Code::TooLarge,
            format!("{} is too large", path.display()),
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.read_to_end(&mut bytes).context(path.display())?;
    Ok(bytes)
}

fn atomic_private(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        require_private_file(path, &metadata)?;
    }
    let sequence = TEMPORARY.fetch_add(1, Ordering::Relaxed);
    let temporary = path.with_extension(format!("new-{}-{sequence}", std::process::id()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .context(temporary.display())?;
        file.write_all(bytes).context(temporary.display())?;
        file.sync_all().context(temporary.display())?;
        fs::rename(&temporary, path).context(path.display())?;
        sync_parent(path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn sync_parent(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::new(Code::Format, "the SSH state path has no parent"))?;
    fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .context(parent.display())
}

fn validate_host_key(value: &str) -> Result<String> {
    let mut words = value.split_whitespace();
    let kind = words.next();
    let data = words.next();
    let valid_data = data.is_some_and(|data| {
        (40..=2048).contains(&data.len())
            && data
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+/=".contains(&byte))
    });
    if kind != Some("ssh-ed25519") || !valid_data || words.next().is_some() {
        return Err(Error::new(
            Code::Format,
            "the recovery provider did not supply one ed25519 SSH host key",
        ));
    }
    Ok(format!(
        "ssh-ed25519 {}",
        data.expect("validated host-key data")
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KnownHost {
    Empty,
    Pinned,
}

fn known_host(path: &Path, alias: &str) -> Result<KnownHost> {
    let bytes = read_private_file(path, MAX_KNOWN_HOSTS_BYTES)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| Error::new(Code::Format, "the SSH known-hosts file is not UTF-8"))?;
    if text.is_empty() {
        return Ok(KnownHost::Empty);
    }
    let mut lines = text.lines();
    let mut words = lines.next().unwrap_or_default().split_whitespace();
    let named = words.next() == Some(alias);
    let valid_kind = matches!(words.next(), Some("ssh-ed25519" | "ssh-rsa"));
    let valid_data = words.next().is_some_and(|data| {
        (40..=2048).contains(&data.len())
            && data
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+/=".contains(&byte))
    });
    if !named
        || !valid_kind
        || !valid_data
        || words.next().is_some()
        || lines.next().is_some()
        || !text.ends_with('\n')
    {
        return Err(Error::new(
            Code::Refused,
            "the SSH known-hosts file is not bound to this transaction alias",
        ));
    }
    Ok(KnownHost::Pinned)
}

fn require_known_host(path: &Path, alias: &str) -> Result<()> {
    if known_host(path, alias)? != KnownHost::Pinned {
        return Err(Error::new(
            Code::Refused,
            "the SSH admission produced no pinned host key",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    const BOOT: &str = "12345678-1234-4abc-8def-123456789abc";

    #[derive(Default)]
    struct Fake {
        answers: Vec<CommandOutcome>,
        calls: Vec<Call>,
        learn: Option<(PathBuf, String)>,
    }

    #[derive(Debug)]
    struct Call {
        master: bool,
        interactive: bool,
        timeout: Duration,
        argv: Vec<String>,
        ready: Vec<String>,
    }

    impl Fake {
        fn record(
            &mut self,
            master: bool,
            interactive: bool,
            timeout: Duration,
            argv: &[OsString],
            ready: &[OsString],
        ) -> CommandOutcome {
            let argv: Vec<String> = argv
                .iter()
                .map(|word| word.to_string_lossy().into_owned())
                .collect();
            if argv
                .iter()
                .any(|word| word == "StrictHostKeyChecking=accept-new")
            {
                if let Some((path, line)) = &self.learn {
                    fs::write(path, line).unwrap();
                    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
                }
            }
            self.calls.push(Call {
                master,
                interactive,
                timeout,
                argv,
                ready: ready
                    .iter()
                    .map(|word| word.to_string_lossy().into_owned())
                    .collect(),
            });
            self.answers.remove(0)
        }
    }

    impl SshRunner for Fake {
        fn run(
            &mut self,
            argv: &[OsString],
            interactive: bool,
            timeout: Duration,
        ) -> std::io::Result<CommandOutcome> {
            Ok(self.record(false, interactive, timeout, argv, &[]))
        }

        fn open_master(
            &mut self,
            argv: &[OsString],
            ready: &[OsString],
            timeout: Duration,
        ) -> std::io::Result<CommandOutcome> {
            Ok(self.record(true, true, timeout, argv, ready))
        }
    }

    fn made() -> (tempfile::TempDir, SshTransport) {
        let directory = tempfile::tempdir().unwrap();
        let orchard = directory.path().join("orchard cli");
        fs::write(&orchard, b"program").unwrap();
        fs::set_permissions(&orchard, fs::Permissions::from_mode(0o700)).unwrap();
        let records = directory.path().join("records");
        fs::create_dir(&records).unwrap();
        fs::set_permissions(&records, fs::Permissions::from_mode(0o700)).unwrap();
        let transport = SshTransport::ios(
            &records,
            0x1f5e41c7da8,
            "af73dd5a34c97619915b3befa86654b54b97b1be",
            &orchard,
        )
        .unwrap();
        (directory, transport)
    }

    fn host_key() -> String {
        format!("ssh-ed25519 {}", "A".repeat(68))
    }

    fn pin(transport: &SshTransport) {
        fs::write(
            &transport.known_hosts,
            format!("{} {}\n", transport.alias, host_key()),
        )
        .unwrap();
        fs::set_permissions(&transport.known_hosts, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn recovery_fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let records = directory.path().join("records");
        fs::create_dir(&records).unwrap();
        fs::set_permissions(&records, fs::Permissions::from_mode(0o700)).unwrap();
        let orchard = directory.path().join("orchard cli");
        fs::write(&orchard, b"program").unwrap();
        fs::set_permissions(&orchard, fs::Permissions::from_mode(0o700)).unwrap();
        let identity = directory.path().join("identity");
        fs::write(&identity, b"private key fixture").unwrap();
        fs::set_permissions(&identity, fs::Permissions::from_mode(0o600)).unwrap();
        (directory, records, orchard, identity)
    }

    fn control_path(config: &Path) -> PathBuf {
        let value = fs::read_to_string(config)
            .unwrap()
            .lines()
            .find(|line| line.trim_start().starts_with("ControlPath "))
            .unwrap()
            .trim()
            .strip_prefix("ControlPath ")
            .unwrap()
            .trim_matches('"')
            .to_owned();
        assert!(!value.contains('%'));
        PathBuf::from(value)
    }

    #[test]
    fn ios_config_is_private_target_bound_and_driver_compatible() {
        let (_directory, transport) = made();
        let config = fs::read_to_string(&transport.config).unwrap();
        assert!(config.contains("Host orchard-resize-ios-1f5e41c7da8\n"));
        assert!(config.contains("StrictHostKeyChecking yes\n"));
        assert!(config.contains("BatchMode yes\n"));
        assert!(config.contains("ControlMaster auto\n"));
        assert!(config.contains("ControlPath \"/private/tmp/orchard-resize-"));
        assert!(config.contains("usbmux-proxy 22 af73dd5a34c97619915b3befa86654b54b97b1be\n"));
        assert!(config.contains("ProxyCommand \"") && config.contains("orchard cli\""));
        assert!(!config.to_ascii_lowercase().contains("include "));
        assert!(!config.to_ascii_lowercase().contains("match "));
        for path in [&transport.config, &transport.known_hosts] {
            let metadata = fs::metadata(path).unwrap();
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
            assert_eq!(metadata.nlink(), 1);
        }
        let control = control_path(&transport.config);
        assert_eq!(control.file_name().unwrap(), "ssh-control");
        assert!(control.as_os_str().as_encoded_bytes().len() < 100);
    }

    #[test]
    fn admission_prompts_once_then_requires_the_control_and_probe() {
        let (_directory, transport) = made();
        pin(&transport);
        let mut fake = Fake {
            answers: vec![
                CommandOutcome::Failed,
                CommandOutcome::Success,
                CommandOutcome::Success,
            ],
            ..Fake::default()
        };
        assert_eq!(transport.admit_with(&mut fake).unwrap(), Admission::Opened);
        assert_eq!(fake.calls.len(), 3);
        assert!(!fake.calls[0].interactive);
        assert!(fake.calls[1].master && fake.calls[1].interactive);
        assert_eq!(fake.calls[1].timeout, ADMISSION_TIMEOUT);
        assert!(fake.calls[1]
            .argv
            .contains(&"StrictHostKeyChecking=ask".into()));
        assert!(fake.calls[1].argv.contains(&"-MN".into()));
        assert!(fake.calls[1].ready.contains(&"check".into()));
        assert!(!fake.calls[2].interactive);
        assert_eq!(fake.calls[2].argv.last().map(String::as_str), Some(":"));
    }

    #[test]
    fn admission_reuses_a_live_master_without_a_prompt() {
        let (_directory, transport) = made();
        pin(&transport);
        let mut fake = Fake {
            answers: vec![CommandOutcome::Success, CommandOutcome::Success],
            ..Fake::default()
        };
        assert_eq!(transport.admit_with(&mut fake).unwrap(), Admission::Reused);
        assert_eq!(fake.calls.len(), 2);
        assert!(!fake.calls[0].interactive && !fake.calls[1].interactive);
        assert_eq!(fake.calls[1].argv.last().map(String::as_str), Some(":"));
    }

    #[test]
    fn failed_admission_and_failed_probe_stop_before_driver_work() {
        let (_directory, transport) = made();
        let mut rejected = Fake {
            answers: vec![CommandOutcome::Failed, CommandOutcome::Failed],
            ..Fake::default()
        };
        assert_eq!(
            transport.admit_with(&mut rejected).unwrap_err().code,
            Code::Refused
        );
        pin(&transport);
        let mut bad_probe = Fake {
            answers: vec![
                CommandOutcome::Failed,
                CommandOutcome::Success,
                CommandOutcome::Failed,
                CommandOutcome::Success,
            ],
            ..Fake::default()
        };
        assert_eq!(
            transport.admit_with(&mut bad_probe).unwrap_err().code,
            Code::Refused
        );
        assert_eq!(bad_probe.calls.last().unwrap().argv[3], "-O");
        assert_eq!(bad_probe.calls.last().unwrap().argv[4], "exit");

        let mut stale = Fake {
            answers: vec![
                CommandOutcome::Success,
                CommandOutcome::Failed,
                CommandOutcome::Success,
            ],
            ..Fake::default()
        };
        assert_eq!(
            transport.admit_with(&mut stale).unwrap_err().code,
            Code::Refused
        );
        assert_eq!(stale.calls.last().unwrap().argv[4], "exit");
    }

    #[test]
    fn admission_timeout_is_typed_and_bounded() {
        let (_directory, transport) = made();
        let mut fake = Fake {
            answers: vec![CommandOutcome::Failed, CommandOutcome::TimedOut],
            ..Fake::default()
        };
        assert_eq!(
            transport.admit_with(&mut fake).unwrap_err().code,
            Code::Timeout
        );
        assert_eq!(fake.calls[1].timeout, ADMISSION_TIMEOUT);
    }

    #[test]
    fn control_paths_are_short_and_isolated_by_private_records_directory() {
        let (first_directory, first) = made();
        let (second_directory, second) = made();
        let first_path = control_path(&first.config);
        let second_path = control_path(&second.config);
        assert_ne!(first_path, second_path);
        assert!(
            first_path.as_os_str().as_encoded_bytes().len() < 100
                && second_path.as_os_str().as_encoded_bytes().len() < 100
        );
        drop((first_directory, second_directory));
    }

    #[test]
    fn parallel_transactions_do_not_share_control_state() {
        let mut joins = Vec::new();
        for index in 0..4 {
            joins.push(thread::spawn(move || {
                let directory = tempfile::tempdir().unwrap();
                let records = directory.path().join(format!("records-{index}"));
                fs::create_dir(&records).unwrap();
                fs::set_permissions(&records, fs::Permissions::from_mode(0o700)).unwrap();
                let orchard = directory.path().join("orchard");
                fs::write(&orchard, b"program").unwrap();
                fs::set_permissions(&orchard, fs::Permissions::from_mode(0o700)).unwrap();
                let transport = SshTransport::ios(
                    &records,
                    0x1f5e41c7da8 + index,
                    &format!("af73dd5a34c97619915b3befa86654b54b97b{index:02x}"),
                    &orchard,
                )
                .unwrap();
                control_path(&transport.config)
            }));
        }
        let mut paths: Vec<PathBuf> = joins.into_iter().map(|join| join.join().unwrap()).collect();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), 4);
    }

    #[test]
    fn native_recovery_uses_only_its_provider_pin() {
        let (_directory, records, orchard, identity) = recovery_fixture();
        let transport = SshTransport::native_recovery(
            &records,
            0x1f5e41c7da8,
            BOOT,
            RecoveryEndpoint::UsbMux {
                udid: "af73dd5a34c97619915b3befa86654b54b97b1be".into(),
            },
            &orchard,
            &identity,
            &host_key(),
        )
        .unwrap();
        let config = fs::read_to_string(&transport.config).unwrap();
        assert!(config.contains("PasswordAuthentication no\n"));
        assert!(config.contains("HostKeyAlgorithms ssh-ed25519\n"));
        assert!(config.contains("usbmux-proxy 22 af73dd5a34c97619915b3befa86654b54b97b1be\n"));
        assert_eq!(
            fs::read_to_string(&transport.known_hosts).unwrap(),
            format!("{} {}\n", transport.alias, host_key())
        );
        let mut fake = Fake {
            answers: vec![CommandOutcome::Success],
            ..Fake::default()
        };
        assert_eq!(transport.admit_with(&mut fake).unwrap(), Admission::Pinned);
        assert!(!fake.calls[0]
            .argv
            .contains(&"StrictHostKeyChecking=accept-new".into()));
    }

    #[test]
    fn linux_recovery_learns_once_after_identity_then_is_strict() {
        let (_directory, records, orchard, identity) = recovery_fixture();
        let transport = SshTransport::linux_recovery_after_identity(
            &records,
            0x1f5e41c7da8,
            BOOT,
            "en7",
            &orchard,
            &identity,
        )
        .unwrap();
        let mut fake = Fake {
            answers: vec![CommandOutcome::Success, CommandOutcome::Success],
            learn: Some((
                transport.known_hosts.clone(),
                format!("{} {}\n", transport.alias, host_key()),
            )),
            ..Fake::default()
        };
        assert_eq!(transport.admit_with(&mut fake).unwrap(), Admission::Learned);
        assert!(fake.calls[0]
            .argv
            .contains(&"StrictHostKeyChecking=accept-new".into()));
        assert!(!fake.calls[1]
            .argv
            .contains(&"StrictHostKeyChecking=accept-new".into()));
        let mut reused = Fake {
            answers: vec![CommandOutcome::Success],
            ..Fake::default()
        };
        assert_eq!(
            transport.admit_with(&mut reused).unwrap(),
            Admission::Reused
        );
        assert!(!reused.calls[0]
            .argv
            .contains(&"StrictHostKeyChecking=accept-new".into()));
        let config = fs::read_to_string(&transport.config).unwrap();
        assert!(config.contains("net-proxy --interface en7 %h %p\n"));
        assert!(!config.contains("private key fixture"));
    }

    #[test]
    fn recovery_pins_and_configs_are_scoped_to_the_exact_boot() {
        let (_directory, records, orchard, identity) = recovery_fixture();
        let first = SshTransport::native_recovery(
            &records,
            0x1f5e41c7da8,
            BOOT,
            RecoveryEndpoint::UsbNetwork {
                interface: "en7".into(),
            },
            &orchard,
            &identity,
            &host_key(),
        )
        .unwrap();
        let second = SshTransport::native_recovery(
            &records,
            0x1f5e41c7da8,
            "87654321-4321-4abc-8def-cba987654321",
            RecoveryEndpoint::UsbNetwork {
                interface: "en7".into(),
            },
            &orchard,
            &identity,
            &host_key(),
        )
        .unwrap();
        assert_ne!(first.alias, second.alias);
        assert_ne!(first.config, second.config);
        assert_ne!(first.known_hosts, second.known_hosts);
        assert_eq!(
            fs::read_to_string(&first.known_hosts).unwrap(),
            format!("{} {}\n", first.alias, host_key())
        );
        assert_eq!(
            fs::read_to_string(&second.known_hosts).unwrap(),
            format!("{} {}\n", second.alias, host_key())
        );
    }

    #[test]
    fn invalid_recovery_identity_and_route_are_refused() {
        let (_directory, records, orchard, identity) = recovery_fixture();
        assert_eq!(
            SshTransport::linux_recovery_after_identity(
                &records,
                0x1f5e41c7da8,
                "12345678-1234-4ABC-8def-123456789abc",
                "en7",
                &orchard,
                &identity,
            )
            .unwrap_err()
            .code,
            Code::InvalidInput
        );
        assert_eq!(
            SshTransport::linux_recovery_after_identity(
                &records,
                0x1f5e41c7da8,
                BOOT,
                "en7 -oX",
                &orchard,
                &identity,
            )
            .unwrap_err()
            .code,
            Code::InvalidInput
        );
        fs::set_permissions(&identity, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            SshTransport::linux_recovery_after_identity(
                &records,
                0x1f5e41c7da8,
                BOOT,
                "en7",
                &orchard,
                &identity,
            )
            .unwrap_err()
            .code,
            Code::Refused
        );
    }

    #[test]
    fn non_utf8_paths_are_refused_by_the_config_boundary() {
        use std::os::unix::ffi::OsStringExt;

        assert_eq!(
            config_word(&OsString::from_vec(b"records-\xff".to_vec()))
                .unwrap_err()
                .code,
            Code::Unsupported
        );
    }

    #[test]
    fn process_timeout_stops_the_whole_command_group() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("descendant-finished");
        let argv = vec![
            OsString::from("/bin/sh"),
            OsString::from("-c"),
            OsString::from("(sleep 0.25; printf child > \"$1\") & sleep 30"),
            OsString::from("sh"),
            marker.as_os_str().to_owned(),
        ];
        let started = Instant::now();
        let mut runner = ProcessRunner;
        assert_eq!(
            runner.run(&argv, false, Duration::from_millis(75)).unwrap(),
            CommandOutcome::TimedOut
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        thread::sleep(Duration::from_millis(400));
        assert!(!marker.exists());
    }

    #[test]
    fn normal_parent_exit_still_stops_its_descendants() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("orphan-finished");
        let argv = vec![
            OsString::from("/bin/sh"),
            OsString::from("-c"),
            OsString::from("(sleep 0.25; printf child > \"$1\") & exit 0"),
            OsString::from("sh"),
            marker.as_os_str().to_owned(),
        ];
        let mut runner = ProcessRunner;
        assert_eq!(
            runner.run(&argv, false, Duration::from_secs(2)).unwrap(),
            CommandOutcome::Success
        );
        thread::sleep(Duration::from_millis(400));
        assert!(!marker.exists());
    }

    #[test]
    fn unsafe_target_or_private_state_is_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let orchard = directory.path().join("orchard");
        fs::write(&orchard, b"program").unwrap();
        let records = directory.path().join("records");
        fs::create_dir(&records).unwrap();
        fs::set_permissions(&records, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            SshTransport::ios(&records, 1, "valid-udid", &orchard)
                .unwrap_err()
                .code,
            Code::Refused
        );
        fs::set_permissions(&records, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            SshTransport::ios(&records, 1, "../../bad", &orchard)
                .unwrap_err()
                .code,
            Code::InvalidInput
        );

        fs::set_permissions(&orchard, fs::Permissions::from_mode(0o700)).unwrap();
        let elsewhere = directory.path().join("known-hosts-elsewhere");
        fs::write(&elsewhere, b"").unwrap();
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&elsewhere, records.join("ios-known-hosts")).unwrap();
        assert_eq!(
            SshTransport::ios(&records, 1, "valid-udid", &orchard)
                .unwrap_err()
                .code,
            Code::Refused
        );

        fs::remove_file(records.join("ios-known-hosts")).unwrap();
        fs::write(records.join("ios-known-hosts"), b"").unwrap();
        fs::set_permissions(
            records.join("ios-known-hosts"),
            fs::Permissions::from_mode(0o400),
        )
        .unwrap();
        assert_eq!(
            SshTransport::ios(&records, 1, "valid-udid", &orchard)
                .unwrap_err()
                .code,
            Code::Refused
        );
    }
}
