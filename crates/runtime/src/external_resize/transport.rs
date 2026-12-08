//! Private SSH transports used by the external resize transaction.
//!
//! A restored iOS device takes a password once. Orchard leaves that secret in
//! the terminal and keeps only an OpenSSH control socket. Recovery transports
//! use a copied transaction key. Their host key comes from the native payload
//! provider or is learned after serial identity proves the Linux recovery boot.
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use orchard_cache::{Code, Context, Error, Result};
use sha2::{Digest, Sha256};
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const CONTROL_PERSIST: &str = "30m";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const ADMISSION_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const READY_CHECK_TIMEOUT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(25);
const PIPE_CLOSE_GRACE: Duration = Duration::from_millis(100);
const MAX_REMOTE_COMMAND: usize = 16 << 10;
const MAX_REMOTE_INPUT: usize = 4 << 20;
const MAX_REMOTE_OUTPUT: usize = 4 << 20;
const MAX_REMOTE_STDERR: usize = 64 << 10;
const MAX_TRANSITION_MARKER: usize = 128;
const REBOOT_EXEC_MARKER: &str = "ORCHARD REBOOT EXEC 1";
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
    expected_config_sha256: String,
    expected_known_hosts_sha256: Option<String>,
}

/// Authenticated public evidence for one admitted SSH transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportEvidence {
    pub alias: String,
    pub config_sha256: String,
    pub known_hosts_sha256: String,
    pub host_key_blob_sha256: String,
}

struct HeldPrivateFile {
    _file: fs::File,
    path: PathBuf,
    bytes: Vec<u8>,
    dev: u64,
    ino: u64,
}

/// An admitted SSH transport with the exact config and known-host files held
/// open. Every later use rechecks their names and bytes around OpenSSH.
pub struct AdmittedSshTransport {
    transport: SshTransport,
    config: HeldPrivateFile,
    known_hosts: HeldPrivateFile,
    evidence: TransportEvidence,
}

impl std::fmt::Debug for AdmittedSshTransport {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AdmittedSshTransport")
            .field("alias", &self.transport.alias)
            .field("evidence", &self.evidence)
            .finish_non_exhaustive()
    }
}

impl AdmittedSshTransport {
    pub fn evidence(&self) -> &TransportEvidence {
        &self.evidence
    }

    pub(crate) fn command(&self, command: &str, timeout: Duration) -> Result<RemoteOutput> {
        self.command_with(command, timeout, &mut ProcessRunner)
    }

    fn command_with(
        &self,
        command: &str,
        timeout: Duration,
        runner: &mut impl SshCommandRunner,
    ) -> Result<RemoteOutput> {
        self.validate_files()?;
        let result = self.transport.command_with(command, timeout, runner);
        self.validate_files()?;
        result
    }

    fn validate_files(&self) -> Result<()> {
        self.config.validate()?;
        self.known_hosts.validate()
    }

    /// Runs one caller operation while the exact admitted SSH records remain
    /// held and checks that their named files stayed unchanged around it.
    pub(crate) fn with_transport<T>(
        &self,
        operation: impl FnOnce(&SshTransport) -> Result<T>,
    ) -> Result<T> {
        self.validate_files()?;
        let result = operation(&self.transport);
        self.validate_files()?;
        result
    }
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

/// The terminal state of one isolated command whose standard streams were
/// bounded by the same deadline as its process lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapturedStatus {
    Exited(i32),
    Signaled,
    TimedOut,
    InputIncomplete,
    OutputLimit,
    PipeHeld,
}

/// Captured bytes stay available to the route implementation. Debug output
/// carries only lengths so a remote peer cannot place private material in a
/// host diagnostic through stdout or stderr.
#[derive(Clone, PartialEq, Eq)]
pub struct CapturedCommand {
    pub status: CapturedStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl std::fmt::Debug for CapturedCommand {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CapturedCommand")
            .field("status", &self.status)
            .field("stdout_bytes", &self.stdout.len())
            .field("stderr_bytes", &self.stderr.len())
            .finish()
    }
}

/// Runs a noninteractive SSH command with bounded input and output. Tests use
/// this boundary to exercise route behavior without opening a device session.
pub trait SshCommandRunner {
    fn capture(
        &mut self,
        argv: &[OsString],
        input: &[u8],
        timeout: Duration,
        stdout_limit: usize,
        stderr_limit: usize,
    ) -> std::io::Result<CapturedCommand>;
}

/// Successful output from an ordinary remote command. Its Debug form is
/// redacted for the same reason as [`CapturedCommand`].
#[derive(Clone, PartialEq, Eq)]
pub struct RemoteOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl std::fmt::Debug for RemoteOutput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RemoteOutput")
            .field("stdout_bytes", &self.stdout.len())
            .field("stderr_bytes", &self.stderr.len())
            .finish()
    }
}

/// A transition command may tear down SSH before it can return. Every state
/// remains explicit so the durable route ledger can require observation or
/// inspection without replaying the command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionState {
    InspectionRequired,
    Returned,
    Disconnected,
    Failed,
    Signaled,
    TimedOut,
    InputIncomplete,
    OutputLimit,
    PipeHeld,
}

#[derive(Clone, PartialEq, Eq)]
pub struct TransitionOutput {
    pub state: TransitionState,
    pub dispatched: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl std::fmt::Debug for TransitionOutput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TransitionOutput")
            .field("state", &self.state)
            .field("dispatched", &self.dispatched)
            .field("stdout_bytes", &self.stdout.len())
            .field("stderr_bytes", &self.stderr.len())
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadState {
    Created,
    Reused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadReceipt {
    pub path: String,
    pub bytes: u64,
    pub mode: u32,
    pub sha256: String,
    pub state: UploadState,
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
        let deadline = Instant::now().checked_add(timeout).ok_or_else(|| {
            std::io::Error::new(ErrorKind::InvalidInput, "invalid SSH command deadline")
        })?;
        let mut child = spawn_group(argv, interactive)?;
        let pid = child.id() as i32;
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
        let deadline = Instant::now().checked_add(timeout).ok_or_else(|| {
            std::io::Error::new(ErrorKind::InvalidInput, "invalid SSH master deadline")
        })?;
        let mut master = spawn_group(argv, true)?;
        let pid = master.id() as i32;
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

impl SshCommandRunner for ProcessRunner {
    fn capture(
        &mut self,
        argv: &[OsString],
        input: &[u8],
        timeout: Duration,
        stdout_limit: usize,
        stderr_limit: usize,
    ) -> std::io::Result<CapturedCommand> {
        capture_group(argv, input, timeout, stdout_limit, stderr_limit)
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
            expected_config_sha256: hex_sha256(text.as_bytes()),
            expected_known_hosts_sha256: None,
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
            Kind::RecoveryPinned => self.admit_pinned_recovery(runner, COMMAND_TIMEOUT),
            Kind::RecoveryLearnAfterIdentity => self.admit_learning_recovery(runner),
        }
    }

    /// Opens or reuses the iOS master while one caller-owned deadline covers
    /// every control check, prompt and read-only probe.
    pub fn admit_ios_bounded(&self, timeout: Duration) -> Result<Admission> {
        self.admit_ios_bounded_with(timeout, &mut ProcessRunner)
    }

    pub fn admit_ios_bounded_with(
        &self,
        timeout: Duration,
        runner: &mut impl SshRunner,
    ) -> Result<Admission> {
        if self.kind != Kind::Ios {
            return Err(Error::new(
                Code::Refused,
                "this SSH transport is not the selected iOS endpoint",
            ));
        }
        if timeout.is_zero() {
            return Err(Error::new(
                Code::InvalidInput,
                "the iOS SSH deadline is zero",
            ));
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| Error::new(Code::InvalidInput, "the iOS SSH deadline is invalid"))?;
        self.admit_ios_before(deadline, runner)
    }

    /// Admits a provider-pinned native recovery endpoint within the caller's
    /// remaining deadline. Other SSH roles keep their own admission flows.
    pub fn admit_pinned(&self, timeout: Duration) -> Result<Admission> {
        self.admit_pinned_with(timeout, &mut ProcessRunner)
    }

    pub fn admit_pinned_with(
        &self,
        timeout: Duration,
        runner: &mut impl SshRunner,
    ) -> Result<Admission> {
        if self.kind != Kind::RecoveryPinned {
            return Err(Error::new(
                Code::Refused,
                "this SSH transport is not a provider-pinned recovery endpoint",
            ));
        }
        if timeout.is_zero() {
            return Err(Error::new(
                Code::InvalidInput,
                "the pinned recovery SSH deadline is zero",
            ));
        }
        Instant::now().checked_add(timeout).ok_or_else(|| {
            Error::new(
                Code::InvalidInput,
                "the pinned recovery SSH deadline is invalid",
            )
        })?;
        self.admit_pinned_recovery(runner, timeout)
    }

    /// Admits the provider-pinned endpoint while holding and rechecking the
    /// exact config and known-host files used by every later proof command.
    pub(crate) fn admit_pinned_session(self, timeout: Duration) -> Result<AdmittedSshTransport> {
        self.admit_pinned_session_with(timeout, &mut ProcessRunner)
    }

    pub(crate) fn admit_pinned_session_with(
        self,
        timeout: Duration,
        runner: &mut impl SshRunner,
    ) -> Result<AdmittedSshTransport> {
        let config = read_private_file_with(&self.config, 64 << 10, |_| {})?;
        let known_hosts = read_private_file_with(&self.known_hosts, MAX_KNOWN_HOSTS_BYTES, |_| {})?;
        self.validate_generated_records(&config, &known_hosts)?;
        let evidence = transport_evidence(&self.alias, &config.bytes, &known_hosts.bytes)?;
        if self.admit_pinned_with(timeout, runner)? != Admission::Pinned {
            return Err(Error::new(
                Code::Refused,
                "the recovery SSH endpoint was not provider-pinned",
            ));
        }
        let session = AdmittedSshTransport {
            transport: self,
            config,
            known_hosts,
            evidence,
        };
        session.validate_files()?;
        Ok(session)
    }

    fn validate_generated_records(
        &self,
        config: &HeldPrivateFile,
        known_hosts: &HeldPrivateFile,
    ) -> Result<()> {
        if hex_sha256(&config.bytes) != self.expected_config_sha256
            || self
                .expected_known_hosts_sha256
                .as_deref()
                .is_some_and(|expected| hex_sha256(&known_hosts.bytes) != expected)
        {
            return Err(Error::new(
                Code::DeviceChanged,
                "the SSH records differ from their generated transport",
            ));
        }
        Ok(())
    }

    /// Reopens the protected SSH records and returns only public digests.
    /// Callers use this after admission to bind a driver session to the exact
    /// configuration and learned host key without retaining key text.
    pub fn evidence(&self) -> Result<TransportEvidence> {
        let config = read_private_file(&self.config, 64 << 10)?;
        let known_hosts = read_private_file(&self.known_hosts, MAX_KNOWN_HOSTS_BYTES)?;
        transport_evidence(&self.alias, &config, &known_hosts)
    }

    /// Runs an ordinary remote command after admission. The same deadline
    /// covers stdin delivery, process exit and output-pipe drainage.
    pub fn command(&self, command: &str, timeout: Duration) -> Result<RemoteOutput> {
        self.command_with(command, timeout, &mut ProcessRunner)
    }

    pub fn command_with(
        &self,
        command: &str,
        timeout: Duration,
        runner: &mut impl SshCommandRunner,
    ) -> Result<RemoteOutput> {
        let captured = self.capture_with(command, &[], timeout, MAX_REMOTE_OUTPUT, runner)?;
        require_command_success(captured)
    }

    /// Dispatches a command which may remove the SSH endpoint. A disconnect or
    /// deadline is evidence about this one submission, never permission to
    /// submit it again.
    pub fn transition(
        &self,
        command: &str,
        exec_marker: &str,
        timeout: Duration,
    ) -> Result<TransitionOutput> {
        self.transition_with(command, exec_marker, timeout, &mut ProcessRunner)
    }

    pub fn transition_with(
        &self,
        command: &str,
        exec_marker: &str,
        timeout: Duration,
        runner: &mut impl SshCommandRunner,
    ) -> Result<TransitionOutput> {
        validate_transition_marker(exec_marker)?;
        let captured = self.capture_with(command, &[], timeout, MAX_REMOTE_OUTPUT, runner)?;
        Ok(transition_output(captured, exec_marker))
    }

    /// Flushes the recovery filesystem and submits one reboot. The caller must
    /// observe the next USB identity before continuing.
    pub fn reboot(&self, timeout: Duration) -> Result<TransitionOutput> {
        self.reboot_with(timeout, &mut ProcessRunner)
    }

    pub fn reboot_with(
        &self,
        timeout: Duration,
        runner: &mut impl SshCommandRunner,
    ) -> Result<TransitionOutput> {
        self.transition_with(
            "set -eu; /bin/sync; printf 'ORCHARD REBOOT EXEC 1\\n'; exec /sbin/reboot",
            REBOOT_EXEC_MARKER,
            timeout,
            runner,
        )
    }

    /// Creates one remote file or verifies the exact file left by an earlier
    /// staging attempt. The remote digest, byte count, mode and full readback
    /// must all match before the receipt is returned.
    pub fn upload_exact(
        &self,
        path: &str,
        mode: u32,
        bytes: &[u8],
        timeout: Duration,
    ) -> Result<UploadReceipt> {
        self.upload_exact_with(path, mode, bytes, timeout, &mut ProcessRunner)
    }

    pub fn upload_exact_with(
        &self,
        path: &str,
        mode: u32,
        bytes: &[u8],
        timeout: Duration,
        runner: &mut impl SshCommandRunner,
    ) -> Result<UploadReceipt> {
        validate_remote_path(path)?;
        if !matches!(mode, 0o600 | 0o700) {
            return Err(Error::new(
                Code::InvalidInput,
                "the staged remote file mode is not 0600 or 0700",
            ));
        }
        if bytes.is_empty() || bytes.len() > MAX_REMOTE_INPUT {
            return Err(Error::new(
                Code::TooLarge,
                "the staged remote file has an invalid byte count",
            ));
        }
        let deadline = Instant::now().checked_add(timeout).ok_or_else(|| {
            Error::new(Code::InvalidInput, "the remote upload deadline is invalid")
        })?;
        let state = require_command_success(self.capture_with(
            &remote_state_command(path),
            &[],
            remaining_upload_time(deadline)?,
            32,
            runner,
        )?)?;
        if !state.stderr.is_empty() {
            return Err(Error::new(
                Code::Refused,
                "the remote file-state probe wrote an unexpected diagnostic",
            ));
        }
        let state = match state.stdout.as_slice() {
            b"absent\n" => UploadState::Created,
            b"regular\n" => UploadState::Reused,
            b"unsafe\n" => {
                return Err(Error::new(
                    Code::Refused,
                    "the staged remote path is not an ordinary file slot",
                ))
            }
            _ => {
                return Err(Error::new(
                    Code::Format,
                    "the remote file-state probe returned another result",
                ))
            }
        };
        if state == UploadState::Created {
            let write = format!(
                "set -eu; umask 077; set -C; cat > {path}; chmod {:o} {path}",
                mode
            );
            let write = require_command_success(self.capture_with(
                &write,
                bytes,
                remaining_upload_time(deadline)?,
                64,
                runner,
            )?)?;
            if !write.stdout.is_empty() || !write.stderr.is_empty() {
                return Err(Error::new(
                    Code::Refused,
                    "the remote file write produced an unexpected diagnostic",
                ));
            }
        }
        let sha256 = hex_sha256(bytes);
        self.verify_remote_file(path, mode, bytes, &sha256, deadline, runner)?;
        Ok(UploadReceipt {
            path: path.to_owned(),
            bytes: bytes.len() as u64,
            mode,
            sha256,
            state,
        })
    }

    /// Creates or verifies the private per-run directory used for direct iOS
    /// kloader inputs. The path remains fixed for the transaction.
    pub fn prepare_private_stage(&self, path: &str, timeout: Duration) -> Result<()> {
        self.prepare_private_stage_with(path, timeout, &mut ProcessRunner)
    }

    pub fn prepare_private_stage_with(
        &self,
        path: &str,
        timeout: Duration,
        runner: &mut impl SshCommandRunner,
    ) -> Result<()> {
        if self.kind != Kind::Ios {
            return Err(Error::new(
                Code::Refused,
                "only the selected iOS endpoint may stage kloader inputs",
            ));
        }
        validate_remote_path(path)?;
        let command = format!(
            "set -eu; if [ -L {path} ]; then exit 73; elif [ -e {path} ] && [ ! -d {path} ]; then exit 73; elif [ ! -d {path} ]; then umask 077; mkdir {path}; fi; test -d {path}; test ! -L {path}; m=$(/usr/bin/stat -f %Lp {path} 2>/dev/null || /usr/bin/stat -c %a {path} 2>/dev/null || stat -c %a {path}); u=$(/usr/bin/stat -f %u {path} 2>/dev/null || /usr/bin/stat -c %u {path} 2>/dev/null || stat -c %u {path}); test \"$m\" = 700; test \"$u\" = 0; printf 'ready\\n'"
        );
        let output = self.command_with(&command, timeout, runner)?;
        if output.stdout != b"ready\n" || !output.stderr.is_empty() {
            return Err(Error::new(
                Code::Refused,
                "the iOS kloader staging directory failed verification",
            ));
        }
        Ok(())
    }

    fn verify_remote_file(
        &self,
        path: &str,
        mode: u32,
        bytes: &[u8],
        sha256: &str,
        deadline: Instant,
        runner: &mut impl SshCommandRunner,
    ) -> Result<()> {
        let metadata = require_command_success(self.capture_with(
            &remote_metadata_command(path),
            &[],
            remaining_upload_time(deadline)?,
            256,
            runner,
        )?)?;
        if !metadata.stderr.is_empty() {
            return Err(Error::new(
                Code::Refused,
                "the remote file metadata check wrote an unexpected diagnostic",
            ));
        }
        let metadata = std::str::from_utf8(&metadata.stdout)
            .map_err(|_| Error::new(Code::Format, "the remote file metadata is not UTF-8"))?;
        let mut fields = metadata.lines();
        let seen_mode = fields
            .next()
            .and_then(|value| u32::from_str_radix(value, 8).ok());
        let seen_bytes = fields.next().and_then(|value| value.parse::<u64>().ok());
        let seen_sha256 = fields.next();
        if fields.next().is_some()
            || seen_mode != Some(mode)
            || seen_bytes != Some(bytes.len() as u64)
            || seen_sha256 != Some(sha256)
        {
            return Err(Error::new(
                Code::Refused,
                "the staged remote file metadata differs from its retained bytes",
            ));
        }
        let readback = require_command_success(self.capture_with(
            &format!("set -eu; cat {path}"),
            &[],
            remaining_upload_time(deadline)?,
            bytes.len(),
            runner,
        )?)?;
        if !readback.stderr.is_empty() || readback.stdout != bytes {
            return Err(Error::new(
                Code::Refused,
                "the staged remote file readback differs from its retained bytes",
            ));
        }
        Ok(())
    }

    fn capture_with(
        &self,
        command: &str,
        input: &[u8],
        timeout: Duration,
        stdout_limit: usize,
        runner: &mut impl SshCommandRunner,
    ) -> Result<CapturedCommand> {
        validate_remote_command(command)?;
        if timeout.is_zero() {
            return Err(Error::new(
                Code::InvalidInput,
                "the remote SSH deadline is zero",
            ));
        }
        if input.len() > MAX_REMOTE_INPUT || stdout_limit > MAX_REMOTE_OUTPUT {
            return Err(Error::new(
                Code::TooLarge,
                "the remote SSH stream bound is too large",
            ));
        }
        require_known_host(&self.known_hosts, &self.alias)?;
        runner
            .capture(
                &self.remote(command),
                input,
                timeout,
                stdout_limit,
                MAX_REMOTE_STDERR,
            )
            .context("run the bounded remote SSH command")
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

    fn admit_ios_before(
        &self,
        deadline: Instant,
        runner: &mut impl SshRunner,
    ) -> Result<Admission> {
        if checked_run(
            runner,
            &self.control("check"),
            false,
            remaining_admission_time(deadline)?,
            "check iOS SSH master",
        )? {
            require_known_host(&self.known_hosts, &self.alias)?;
            if checked_run(
                runner,
                &self.probe(false),
                false,
                remaining_admission_time(deadline)?,
                "probe reused iOS SSH master",
            )? {
                return Ok(Admission::Reused);
            }
            if let Ok(timeout) = remaining_admission_time(deadline) {
                let _ = runner.run(&self.control("exit"), false, timeout);
            }
            return Err(Error::new(
                Code::Refused,
                "the reused iOS SSH master failed its read-only probe",
            ));
        }
        if !checked_open(
            runner,
            &self.open(),
            &self.control("check"),
            remaining_admission_time(deadline)?,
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
            remaining_admission_time(deadline)?,
            "probe iOS SSH master",
        )? {
            if let Ok(timeout) = remaining_admission_time(deadline) {
                let _ = runner.run(&self.control("exit"), false, timeout);
            }
            return Err(Error::new(
                Code::Refused,
                "the admitted iOS SSH session did not pass its read-only probe",
            ));
        }
        Ok(Admission::Opened)
    }

    fn admit_pinned_recovery(
        &self,
        runner: &mut impl SshRunner,
        timeout: Duration,
    ) -> Result<Admission> {
        require_known_host(&self.known_hosts, &self.alias)?;
        if !checked_run(
            runner,
            &self.probe(false),
            false,
            timeout,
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

    fn remote(&self, command: &str) -> Vec<OsString> {
        let mut argv = self.base();
        argv.extend([
            OsString::from("-o"),
            OsString::from("BatchMode=yes"),
            self.alias.clone().into(),
            command.into(),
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
    let expected_known_hosts_sha256 = match host_key {
        Some(key) => {
            let key = validate_host_key(key)?;
            let bytes = format!("{alias} {key}\n").into_bytes();
            write_once_or_same(&known_hosts, &bytes, "recovery known-hosts")?;
            Some(hex_sha256(&bytes))
        }
        None => {
            private_file_if_missing(&known_hosts)?;
            None
        }
    };
    let proxy = recovery_proxy(&endpoint, &orchard_program)?;
    let config = records.join(format!("{name}-{boot}-ssh-config"));
    let text = recovery_config(alias, &known_hosts, &identity, &proxy)?;
    atomic_private(&config, text.as_bytes())?;
    Ok(SshTransport {
        alias: alias.to_owned(),
        config,
        known_hosts,
        kind,
        expected_config_sha256: hex_sha256(text.as_bytes()),
        expected_known_hosts_sha256,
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

fn require_command_success(captured: CapturedCommand) -> Result<RemoteOutput> {
    match captured.status {
        CapturedStatus::Exited(0) => Ok(RemoteOutput {
            stdout: captured.stdout,
            stderr: captured.stderr,
        }),
        CapturedStatus::TimedOut => Err(Error::new(
            Code::Timeout,
            "the remote SSH command exceeded its deadline",
        )),
        CapturedStatus::InputIncomplete => Err(Error::new(
            Code::Io,
            "the remote SSH command did not consume its complete input",
        )),
        CapturedStatus::OutputLimit => Err(Error::new(
            Code::TooLarge,
            "the remote SSH command exceeded its output bound",
        )),
        CapturedStatus::PipeHeld => Err(Error::new(
            Code::Timeout,
            "the remote SSH command retained an output pipe after exit",
        )),
        CapturedStatus::Exited(_) | CapturedStatus::Signaled => {
            Err(Error::new(Code::Refused, "the remote SSH command failed"))
        }
    }
}

fn transition_output(captured: CapturedCommand, exec_marker: &str) -> TransitionOutput {
    let mut expected = exec_marker.as_bytes().to_vec();
    expected.push(b'\n');
    let dispatched = captured.stdout == expected;
    let state = if !dispatched {
        TransitionState::InspectionRequired
    } else {
        match captured.status {
            CapturedStatus::Exited(0) => TransitionState::Returned,
            CapturedStatus::Exited(255) => TransitionState::Disconnected,
            CapturedStatus::Exited(_) => TransitionState::Failed,
            CapturedStatus::Signaled => TransitionState::Signaled,
            CapturedStatus::TimedOut => TransitionState::TimedOut,
            CapturedStatus::InputIncomplete => TransitionState::InputIncomplete,
            CapturedStatus::OutputLimit => TransitionState::OutputLimit,
            CapturedStatus::PipeHeld => TransitionState::PipeHeld,
        }
    };
    TransitionOutput {
        state,
        dispatched,
        stdout: captured.stdout,
        stderr: captured.stderr,
    }
}

fn validate_transition_marker(marker: &str) -> Result<()> {
    if marker.is_empty()
        || marker.len() > MAX_TRANSITION_MARKER
        || !marker.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
    {
        return Err(Error::new(
            Code::InvalidInput,
            "the remote transition marker is not bounded printable ASCII",
        ));
    }
    Ok(())
}

fn validate_remote_command(command: &str) -> Result<()> {
    if command.is_empty()
        || command.len() > MAX_REMOTE_COMMAND
        || !command.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
    {
        return Err(Error::new(
            Code::InvalidInput,
            "the remote SSH command is not bounded printable ASCII",
        ));
    }
    Ok(())
}

fn remaining_upload_time(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| {
            Error::new(
                Code::Timeout,
                "the remote file upload exceeded its deadline",
            )
        })
}

fn remaining_admission_time(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| Error::new(Code::Timeout, "the iOS SSH admission deadline expired"))
}

fn validate_remote_path(path: &str) -> Result<()> {
    let valid_component = |component: &str| {
        !component.is_empty()
            && component != "."
            && component != ".."
            && component
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    };
    if path.len() > 240
        || !path.starts_with('/')
        || path.ends_with('/')
        || !path[1..].split('/').all(valid_component)
    {
        return Err(Error::new(
            Code::InvalidInput,
            "the staged remote path is not a plain absolute path",
        ));
    }
    Ok(())
}

fn remote_state_command(path: &str) -> String {
    format!(
        "set -eu; if [ -L {path} ]; then printf 'unsafe\\n'; elif [ -f {path} ]; then printf 'regular\\n'; elif [ -e {path} ]; then printf 'unsafe\\n'; else printf 'absent\\n'; fi"
    )
}

fn remote_metadata_command(path: &str) -> String {
    format!(
        "set -eu; test -f {path}; test ! -L {path}; m=$(/usr/bin/stat -f %Lp {path} 2>/dev/null || /usr/bin/stat -c %a {path} 2>/dev/null || stat -c %a {path}); n=$(/usr/bin/wc -c < {path}); n=${{n##* }}; if [ -x /usr/bin/openssl ]; then d=$(/usr/bin/openssl dgst -sha256 < {path}); d=${{d##* }}; elif command -v sha256sum >/dev/null 2>&1; then d=$(sha256sum {path}); d=${{d%% *}}; else exit 69; fi; printf '%s\\n%s\\n%s\\n' \"$m\" \"$n\" \"$d\""
    )
}

fn hex_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn capture_group(
    argv: &[OsString],
    input: &[u8],
    timeout: Duration,
    stdout_limit: usize,
    stderr_limit: usize,
) -> std::io::Result<CapturedCommand> {
    let program = argv
        .first()
        .ok_or_else(|| std::io::Error::new(ErrorKind::InvalidInput, "empty SSH command"))?;
    let mut command = Command::new(program);
    command.args(&argv[1..]);
    capture_command(command, input, timeout, stdout_limit, stderr_limit)
}

/// Runs a prepared command with one deadline for the process and its pipes.
pub(super) fn capture_command(
    mut command: Command,
    input: &[u8],
    timeout: Duration,
    stdout_limit: usize,
    stderr_limit: usize,
) -> std::io::Result<CapturedCommand> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| std::io::Error::new(ErrorKind::InvalidInput, "invalid command deadline"))?;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let pid = child.id() as i32;
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let input = input.to_vec();
    let terminal = Arc::new(AtomicBool::new(false));
    let stdout_terminal = Arc::clone(&terminal);
    let stderr_terminal = Arc::clone(&terminal);
    let writer_terminal = Arc::clone(&terminal);
    let writer = thread::spawn(move || write_input(stdin, &input, deadline, writer_terminal));
    let stdout =
        thread::spawn(move || read_capped(stdout, stdout_limit, deadline, stdout_terminal));
    let stderr =
        thread::spawn(move || read_capped(stderr, stderr_limit, deadline, stderr_terminal));

    let mut timed_out = false;
    let mut wait_error = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
            Ok(None) => {
                timed_out = true;
                break None;
            }
            Err(error) => {
                wait_error = Some(error);
                break None;
            }
        }
    };

    // A child may stop reading stdin or leave output pipes with descendants.
    // End the isolated group before joining any stream worker on every path.
    stop_group(pid, &mut child);
    terminal.store(true, Ordering::Release);
    let writer = writer.join();
    let stdout = stdout.join();
    let stderr = stderr.join();
    let input_complete = writer.map_err(|_| std::io::Error::other("stdin writer failed"))??;
    let stdout = stdout.map_err(|_| std::io::Error::other("stdout reader failed"))??;
    let stderr = stderr.map_err(|_| std::io::Error::other("stderr reader failed"))??;
    if let Some(error) = wait_error {
        return Err(error);
    }

    let status = if timed_out {
        CapturedStatus::TimedOut
    } else if !input_complete {
        CapturedStatus::InputIncomplete
    } else if !stdout.eof || !stderr.eof {
        CapturedStatus::PipeHeld
    } else if stdout.overflow || stderr.overflow {
        CapturedStatus::OutputLimit
    } else {
        match status
            .expect("a completed command has an exit status")
            .code()
        {
            Some(code) => CapturedStatus::Exited(code),
            None => CapturedStatus::Signaled,
        }
    };
    Ok(CapturedCommand {
        status,
        stdout: stdout.bytes,
        stderr: stderr.bytes,
    })
}

fn write_input(
    mut output: impl Write + AsRawFd,
    input: &[u8],
    deadline: Instant,
    terminal: Arc<AtomicBool>,
) -> std::io::Result<bool> {
    set_nonblocking(output.as_raw_fd())?;
    let mut offset = 0;
    while offset < input.len() {
        let now = Instant::now();
        if now >= deadline || terminal.load(Ordering::Acquire) {
            return Ok(false);
        }
        match output.write(&input[offset..]) {
            Ok(0) => return Ok(false),
            Ok(count) => offset += count,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                thread::sleep(POLL.min(deadline.saturating_duration_since(now)));
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.kind() == ErrorKind::BrokenPipe => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

struct CappedOutput {
    bytes: Vec<u8>,
    overflow: bool,
    eof: bool,
}

fn read_capped(
    mut input: impl Read + AsRawFd,
    limit: usize,
    deadline: Instant,
    terminal: Arc<AtomicBool>,
) -> std::io::Result<CappedOutput> {
    set_nonblocking(input.as_raw_fd())?;
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 8192];
    let mut overflow = false;
    let mut terminal_seen = None;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Ok(CappedOutput {
                bytes,
                overflow,
                eof: false,
            });
        }
        if terminal.load(Ordering::Acquire) {
            let seen = terminal_seen.get_or_insert(now);
            if now.duration_since(*seen) >= PIPE_CLOSE_GRACE {
                return Ok(CappedOutput {
                    bytes,
                    overflow,
                    eof: false,
                });
            }
        }
        match input.read(&mut buffer) {
            Ok(0) => {
                return Ok(CappedOutput {
                    bytes,
                    overflow,
                    eof: true,
                })
            }
            Ok(count) => {
                let keep = count.min(limit.saturating_sub(bytes.len()));
                bytes.extend_from_slice(&buffer[..keep]);
                overflow |= keep != count;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                thread::sleep(POLL.min(deadline.saturating_duration_since(now)));
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn set_nonblocking(descriptor: i32) -> std::io::Result<()> {
    let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(descriptor, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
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
    if !orchard_usb::canonical_boot_id(boot_id) {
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
    Ok(read_private_file_with(path, limit, |_| {})?.bytes)
}

fn read_private_file_with<F>(
    path: &Path,
    limit: u64,
    before_named_check: F,
) -> Result<HeldPrivateFile>
where
    F: FnOnce(&Path),
{
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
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
    if bytes.len() as u64 != metadata.len() {
        return Err(Error::new(
            Code::DeviceChanged,
            format!("{} changed while it was read", path.display()),
        ));
    }
    before_named_check(path);
    let named = fs::symlink_metadata(path).context(path.display())?;
    require_private_file(path, &named)?;
    if named.dev() != metadata.dev()
        || named.ino() != metadata.ino()
        || named.len() != metadata.len()
    {
        return Err(Error::new(
            Code::DeviceChanged,
            format!("{} changed while it was read", path.display()),
        ));
    }
    Ok(HeldPrivateFile {
        _file: file,
        path: path.to_owned(),
        bytes,
        dev: metadata.dev(),
        ino: metadata.ino(),
    })
}

impl HeldPrivateFile {
    fn validate(&self) -> Result<()> {
        let current = read_private_file_with(&self.path, self.bytes.len() as u64, |_| {})?;
        if current.dev != self.dev || current.ino != self.ino || current.bytes != self.bytes {
            return Err(Error::new(
                Code::DeviceChanged,
                format!("{} changed after SSH admission", self.path.display()),
            ));
        }
        Ok(())
    }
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
    Ok(if known_host_blob(&bytes, alias)?.is_some() {
        KnownHost::Pinned
    } else {
        KnownHost::Empty
    })
}

fn known_host_blob(bytes: &[u8], alias: &str) -> Result<Option<Vec<u8>>> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| Error::new(Code::Format, "the SSH known-hosts file is not UTF-8"))?;
    if text.is_empty() {
        return Ok(None);
    }
    let mut lines = text.lines();
    let mut words = lines.next().unwrap_or_default().split_whitespace();
    let named = words.next() == Some(alias);
    let valid_kind = matches!(words.next(), Some("ssh-ed25519" | "ssh-rsa"));
    let data = words.next();
    let valid_data = data.is_some_and(|data| {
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
    let blob = BASE64
        .decode(data.expect("validated known-host key data"))
        .map_err(|_| Error::new(Code::Format, "the SSH host-key blob is not valid base64"))?;
    if blob.is_empty() {
        return Err(Error::new(Code::Format, "the SSH host-key blob is empty"));
    }
    Ok(Some(blob))
}

fn transport_evidence(alias: &str, config: &[u8], known_hosts: &[u8]) -> Result<TransportEvidence> {
    let blob = known_host_blob(known_hosts, alias)?.ok_or_else(|| {
        Error::new(
            Code::Refused,
            "the SSH admission produced no pinned host key",
        )
    })?;
    Ok(TransportEvidence {
        alias: alias.into(),
        config_sha256: hex_sha256(config),
        known_hosts_sha256: hex_sha256(known_hosts),
        host_key_blob_sha256: hex_sha256(&blob),
    })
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

    #[derive(Default)]
    struct CaptureFake {
        answers: Vec<CapturedCommand>,
        calls: Vec<CaptureCall>,
        delay: Duration,
    }

    #[derive(Debug)]
    struct CaptureCall {
        argv: Vec<String>,
        input: Vec<u8>,
        timeout: Duration,
        stdout_limit: usize,
        stderr_limit: usize,
    }

    impl SshCommandRunner for CaptureFake {
        fn capture(
            &mut self,
            argv: &[OsString],
            input: &[u8],
            timeout: Duration,
            stdout_limit: usize,
            stderr_limit: usize,
        ) -> std::io::Result<CapturedCommand> {
            self.calls.push(CaptureCall {
                argv: argv
                    .iter()
                    .map(|word| word.to_string_lossy().into_owned())
                    .collect(),
                input: input.to_vec(),
                timeout,
                stdout_limit,
                stderr_limit,
            });
            thread::sleep(self.delay);
            Ok(self.answers.remove(0))
        }
    }

    struct ReplacingCapture {
        answer: Option<CapturedCommand>,
        path: PathBuf,
        replacement: Vec<u8>,
    }

    impl SshCommandRunner for ReplacingCapture {
        fn capture(
            &mut self,
            _argv: &[OsString],
            _input: &[u8],
            _timeout: Duration,
            _stdout_limit: usize,
            _stderr_limit: usize,
        ) -> std::io::Result<CapturedCommand> {
            let replacement = self.path.with_extension("replacement");
            fs::write(&replacement, &self.replacement)?;
            fs::set_permissions(&replacement, fs::Permissions::from_mode(0o600))?;
            fs::rename(replacement, &self.path)?;
            Ok(self.answer.take().unwrap())
        }
    }

    fn captured(status: CapturedStatus, stdout: impl Into<Vec<u8>>) -> CapturedCommand {
        CapturedCommand {
            status,
            stdout: stdout.into(),
            stderr: Vec::new(),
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
    fn bounded_ios_admission_shares_one_caller_deadline() {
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
        let timeout = Duration::from_secs(7);
        assert_eq!(
            transport
                .admit_ios_bounded_with(timeout, &mut fake)
                .unwrap(),
            Admission::Opened
        );
        assert_eq!(fake.calls.len(), 3);
        assert!(fake.calls.iter().all(|call| call.timeout <= timeout));
        assert_eq!(
            transport
                .admit_ios_bounded_with(Duration::ZERO, &mut fake)
                .unwrap_err()
                .code,
            Code::InvalidInput
        );
    }

    #[test]
    fn transport_evidence_binds_private_config_and_decoded_host_key() {
        let (_directory, transport) = made();
        pin(&transport);
        let evidence = transport.evidence().unwrap();
        let config = fs::read(&transport.config).unwrap();
        let known_hosts = fs::read(&transport.known_hosts).unwrap();
        let blob = BASE64.decode("A".repeat(68)).unwrap();
        assert_eq!(evidence.alias, transport.alias);
        assert_eq!(evidence.config_sha256, hex_sha256(&config));
        assert_eq!(evidence.known_hosts_sha256, hex_sha256(&known_hosts));
        assert_eq!(evidence.host_key_blob_sha256, hex_sha256(&blob));
    }

    #[test]
    fn transport_evidence_rejects_an_empty_or_malformed_host_key() {
        let (_directory, transport) = made();
        assert_eq!(transport.evidence().unwrap_err().code, Code::Refused);
        fs::write(
            &transport.known_hosts,
            format!("{} ssh-ed25519 {}\n", transport.alias, "!".repeat(68)),
        )
        .unwrap();
        fs::set_permissions(&transport.known_hosts, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(
            transport.evidence().unwrap_err().code,
            Code::Refused | Code::Format
        ));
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

        let mut bounded = Fake {
            answers: vec![CommandOutcome::Success],
            ..Fake::default()
        };
        assert_eq!(
            transport
                .admit_pinned_with(Duration::from_secs(7), &mut bounded)
                .unwrap(),
            Admission::Pinned
        );
        assert_eq!(bounded.calls[0].timeout, Duration::from_secs(7));
        assert_eq!(
            transport
                .admit_pinned_with(Duration::ZERO, &mut bounded)
                .unwrap_err()
                .code,
            Code::InvalidInput
        );
        assert_eq!(
            transport
                .admit_pinned_with(Duration::MAX, &mut bounded)
                .unwrap_err()
                .code,
            Code::InvalidInput
        );
        assert_eq!(bounded.calls.len(), 1);
    }

    #[test]
    fn pinned_session_rejects_replaced_config_and_known_hosts() {
        for replace_known_hosts in [false, true] {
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
            let mut admission = Fake {
                answers: vec![CommandOutcome::Success],
                ..Fake::default()
            };
            let path = if replace_known_hosts {
                transport.known_hosts.clone()
            } else {
                transport.config.clone()
            };
            let session = transport
                .admit_pinned_session_with(Duration::from_secs(7), &mut admission)
                .unwrap();
            let replacement = vec![b'x'; fs::metadata(&path).unwrap().len() as usize];
            let mut command = ReplacingCapture {
                answer: Some(captured(CapturedStatus::Exited(0), b"ready\n")),
                path,
                replacement,
            };
            assert_eq!(
                session
                    .command_with("printf 'ready\\n'", Duration::from_secs(2), &mut command)
                    .unwrap_err()
                    .code,
                Code::DeviceChanged
            );
        }
    }

    #[test]
    fn pinned_session_rejects_records_replaced_before_admission() {
        for replace_known_hosts in [false, true] {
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
            let path = if replace_known_hosts {
                transport.known_hosts.clone()
            } else {
                transport.config.clone()
            };
            let original = fs::read(&path).unwrap();
            fs::write(&path, vec![b'x'; original.len()]).unwrap();
            let mut admission = Fake::default();
            assert_eq!(
                transport
                    .admit_pinned_session_with(Duration::from_secs(7), &mut admission)
                    .unwrap_err()
                    .code,
                Code::DeviceChanged
            );
            assert!(admission.calls.is_empty());
        }
    }

    #[test]
    fn private_file_read_rejects_a_named_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("private-record");
        fs::write(&path, b"first").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let error = read_private_file_with(&path, 64, |path| {
            let replacement = path.with_extension("replacement");
            fs::write(&replacement, b"later").unwrap();
            fs::set_permissions(&replacement, fs::Permissions::from_mode(0o600)).unwrap();
            fs::rename(replacement, path).unwrap();
        })
        .err()
        .unwrap();
        assert_eq!(error.code, Code::DeviceChanged);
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
    fn bounded_capture_kills_descendants_before_it_drains_their_pipes() {
        let argv = vec![
            OsString::from("/bin/sh"),
            OsString::from("-c"),
            OsString::from("(sleep 30) & printf ready"),
        ];
        let started = Instant::now();
        let result = capture_group(&argv, &[], Duration::from_secs(2), 64, 64).unwrap();
        assert_eq!(result.status, CapturedStatus::Exited(0));
        assert_eq!(result.stdout, b"ready");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn bounded_capture_deadline_covers_a_blocked_stdin_writer() {
        let argv = vec![
            OsString::from("/bin/sh"),
            OsString::from("-c"),
            OsString::from("sleep 30"),
        ];
        let input = vec![b'x'; 2 << 20];
        let started = Instant::now();
        let result = capture_group(&argv, &input, Duration::from_millis(75), 64, 64).unwrap();
        assert_eq!(result.status, CapturedStatus::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn bounded_capture_rejects_an_unrepresentable_deadline_before_spawn() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("spawned");
        let argv = vec![
            OsString::from("/usr/bin/touch"),
            marker.as_os_str().to_owned(),
        ];
        let error = capture_group(&argv, &[], Duration::MAX, 64, 64).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert!(!marker.exists());
    }

    #[test]
    fn process_runner_rejects_unrepresentable_deadlines_before_spawn() {
        let directory = tempfile::tempdir().unwrap();
        let run_marker = directory.path().join("run-spawned");
        let run_argv = vec![
            OsString::from("/usr/bin/touch"),
            run_marker.as_os_str().to_owned(),
        ];
        let mut runner = ProcessRunner;
        let error = runner.run(&run_argv, false, Duration::MAX).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert!(!run_marker.exists());

        let master_marker = directory.path().join("master-spawned");
        let master_argv = vec![
            OsString::from("/usr/bin/touch"),
            master_marker.as_os_str().to_owned(),
        ];
        let error = runner
            .open_master(&master_argv, &run_argv, Duration::MAX)
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert!(!master_marker.exists());
    }

    #[test]
    fn escaped_stdin_holder_helper() {
        let Some(pid_path) = std::env::var_os("ORCHARD_ESCAPED_STDIN_PID") else {
            return;
        };
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid > 0 {
            for _ in 0..100 {
                if Path::new(&pid_path).is_file() {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            unsafe { libc::_exit(0) };
        }
        assert!(unsafe { libc::setsid() } >= 0);
        unsafe {
            libc::close(libc::STDOUT_FILENO);
            libc::close(libc::STDERR_FILENO);
        }
        fs::write(pid_path, format!("{}\n", unsafe { libc::getpid() })).unwrap();
        thread::sleep(Duration::from_secs(30));
        unsafe { libc::_exit(0) };
    }

    #[test]
    fn bounded_capture_stops_writing_when_a_descendant_escapes_the_group() {
        let directory = tempfile::tempdir().unwrap();
        let pid_path = directory.path().join("escaped.pid");
        let executable = std::env::current_exe().unwrap();
        let argv = vec![
            OsString::from("/usr/bin/env"),
            OsString::from(format!("ORCHARD_ESCAPED_STDIN_PID={}", pid_path.display())),
            executable.into_os_string(),
            OsString::from("--exact"),
            OsString::from("external_resize::transport::tests::escaped_stdin_holder_helper"),
            OsString::from("--test-threads=1"),
        ];
        let input = vec![b'x'; 2 << 20];
        let started = Instant::now();
        let result = capture_group(&argv, &input, Duration::from_secs(2), 64, 64).unwrap();
        let escaped_pid = fs::read_to_string(&pid_path)
            .unwrap()
            .trim()
            .parse::<i32>()
            .unwrap();
        unsafe {
            libc::kill(escaped_pid, libc::SIGKILL);
        }
        assert_eq!(result.status, CapturedStatus::InputIncomplete);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn transition_disconnect_and_reboot_submission_stay_explicit() {
        let (_directory, transport) = made();
        pin(&transport);
        let marker = "ORCHARD KDFU EXEC 1";
        let mut transition = CaptureFake {
            answers: vec![captured(
                CapturedStatus::Exited(255),
                format!("{marker}\n").into_bytes(),
            )],
            ..CaptureFake::default()
        };
        let result = transport
            .transition_with(
                "printf 'ORCHARD KDFU EXEC 1\\n'; exec /private/var/tmp/kloader /private/var/tmp/ibss.raw",
                marker,
                Duration::from_secs(30),
                &mut transition,
            )
            .unwrap();
        assert_eq!(result.state, TransitionState::Disconnected);
        assert!(result.dispatched);

        let mut reboot = CaptureFake {
            answers: vec![captured(
                CapturedStatus::Exited(255),
                format!("{REBOOT_EXEC_MARKER}\n").into_bytes(),
            )],
            ..CaptureFake::default()
        };
        let result = transport
            .reboot_with(Duration::from_secs(20), &mut reboot)
            .unwrap();
        assert_eq!(result.state, TransitionState::Disconnected);
        assert!(result.dispatched);
        assert_eq!(
            reboot.calls[0].argv.last().map(String::as_str),
            Some("set -eu; /bin/sync; printf 'ORCHARD REBOOT EXEC 1\\n'; exec /sbin/reboot")
        );
        assert_eq!(reboot.calls[0].timeout, Duration::from_secs(20));
    }

    #[test]
    fn transition_requires_one_exact_exec_marker_before_disconnect() {
        let (_directory, transport) = made();
        pin(&transport);
        let marker = "ORCHARD KDFU EXEC 1";
        for stdout in [
            Vec::new(),
            format!("{marker}\n{marker}\n").into_bytes(),
            format!("prefix\n{marker}\n").into_bytes(),
        ] {
            let mut fake = CaptureFake {
                answers: vec![captured(CapturedStatus::Exited(255), stdout)],
                ..CaptureFake::default()
            };
            let result = transport
                .transition_with(
                    "printf 'ORCHARD KDFU EXEC 1\\n'; exec /private/var/tmp/kloader /private/var/tmp/ibss.raw",
                    marker,
                    Duration::from_secs(30),
                    &mut fake,
                )
                .unwrap();
            assert_eq!(result.state, TransitionState::InspectionRequired);
            assert!(!result.dispatched);
        }
    }

    #[test]
    fn stale_master_failure_is_fixed_and_does_not_echo_remote_output() {
        let (_directory, transport) = made();
        pin(&transport);
        let sentinel = "private-remote-sentinel";
        let mut fake = CaptureFake {
            answers: vec![CapturedCommand {
                status: CapturedStatus::Exited(255),
                stdout: sentinel.as_bytes().to_vec(),
                stderr: sentinel.as_bytes().to_vec(),
            }],
            ..CaptureFake::default()
        };
        let error = transport
            .command_with("printf ready", Duration::from_secs(2), &mut fake)
            .unwrap_err();
        assert_eq!(error.code, Code::Refused);
        assert!(!format!("{error:?}").contains(sentinel));
    }

    #[test]
    fn exact_upload_binds_mode_digest_and_full_readback() {
        let (_directory, transport) = made();
        pin(&transport);
        let bytes = b"ibss";
        let digest = hex_sha256(bytes);
        let metadata = format!("700\n{}\n{digest}\n", bytes.len());
        let mut fake = CaptureFake {
            answers: vec![
                captured(CapturedStatus::Exited(0), b"absent\n"),
                captured(CapturedStatus::Exited(0), Vec::new()),
                captured(CapturedStatus::Exited(0), metadata.into_bytes()),
                captured(CapturedStatus::Exited(0), bytes.to_vec()),
            ],
            ..CaptureFake::default()
        };
        let receipt = transport
            .upload_exact_with(
                "/private/var/tmp/orchard/ibss.raw",
                0o700,
                bytes,
                Duration::from_secs(20),
                &mut fake,
            )
            .unwrap();
        assert_eq!(receipt.state, UploadState::Created);
        assert_eq!(receipt.sha256, digest);
        assert_eq!(fake.calls.len(), 4);
        assert_eq!(fake.calls[1].input, bytes);
        assert!(fake.calls[1]
            .argv
            .last()
            .unwrap()
            .contains("set -C; cat > /private/var/tmp/orchard/ibss.raw"));
        assert_eq!(fake.calls[3].stdout_limit, bytes.len());
        assert_eq!(fake.calls[3].stderr_limit, MAX_REMOTE_STDERR);
    }

    #[test]
    fn private_stage_requires_the_ios_role_and_exact_remote_proof() {
        let (_directory, transport) = made();
        pin(&transport);
        let mut fake = CaptureFake {
            answers: vec![captured(CapturedStatus::Exited(0), b"ready\n")],
            ..CaptureFake::default()
        };
        transport
            .prepare_private_stage_with(
                "/private/var/tmp/orchard-p105-native-prove-123456789abc",
                Duration::from_secs(2),
                &mut fake,
            )
            .unwrap();
        assert_eq!(fake.calls.len(), 1);
        assert!(fake.calls[0].argv.last().unwrap().contains("test ! -L"));
        assert!(fake.calls[0]
            .argv
            .last()
            .unwrap()
            .contains("test \"$u\" = 0"));

        let mut noisy = CaptureFake {
            answers: vec![CapturedCommand {
                status: CapturedStatus::Exited(0),
                stdout: b"ready\n".to_vec(),
                stderr: b"unexpected".to_vec(),
            }],
            ..CaptureFake::default()
        };
        assert_eq!(
            transport
                .prepare_private_stage_with(
                    "/private/var/tmp/orchard-p105-native-prove-123456789abc",
                    Duration::from_secs(2),
                    &mut noisy,
                )
                .unwrap_err()
                .code,
            Code::Refused
        );
    }

    #[test]
    fn exact_upload_uses_one_deadline_and_requires_a_silent_write() {
        let (_directory, transport) = made();
        pin(&transport);
        let bytes = b"ibss";
        let digest = hex_sha256(bytes);
        let metadata = format!("700\n{}\n{digest}\n", bytes.len());
        let mut fake = CaptureFake {
            answers: vec![
                captured(CapturedStatus::Exited(0), b"absent\n"),
                captured(CapturedStatus::Exited(0), Vec::new()),
                captured(CapturedStatus::Exited(0), metadata.into_bytes()),
                captured(CapturedStatus::Exited(0), bytes.to_vec()),
            ],
            delay: Duration::from_millis(10),
            ..CaptureFake::default()
        };
        transport
            .upload_exact_with(
                "/private/var/tmp/orchard/ibss.raw",
                0o700,
                bytes,
                Duration::from_secs(2),
                &mut fake,
            )
            .unwrap();
        assert_eq!(fake.calls.len(), 4);
        assert!(fake
            .calls
            .windows(2)
            .all(|calls| calls[1].timeout < calls[0].timeout));

        let mut noisy_write = CaptureFake {
            answers: vec![
                captured(CapturedStatus::Exited(0), b"absent\n"),
                captured(CapturedStatus::Exited(0), b"unexpected\n"),
            ],
            ..CaptureFake::default()
        };
        assert_eq!(
            transport
                .upload_exact_with(
                    "/private/var/tmp/orchard/ibss.raw",
                    0o700,
                    bytes,
                    Duration::from_secs(2),
                    &mut noisy_write,
                )
                .unwrap_err()
                .code,
            Code::Refused
        );
    }

    #[test]
    fn upload_rejects_digest_readback_mode_and_symlink_changes() {
        let (_directory, transport) = made();
        pin(&transport);
        let bytes = b"kloader";
        let digest = hex_sha256(bytes);

        let mut wrong_digest = CaptureFake {
            answers: vec![
                captured(CapturedStatus::Exited(0), b"regular\n"),
                captured(
                    CapturedStatus::Exited(0),
                    format!("700\n{}\n{}\n", bytes.len(), "0".repeat(64)).into_bytes(),
                ),
            ],
            ..CaptureFake::default()
        };
        assert_eq!(
            transport
                .upload_exact_with(
                    "/private/var/tmp/orchard/kloader",
                    0o700,
                    bytes,
                    Duration::from_secs(20),
                    &mut wrong_digest,
                )
                .unwrap_err()
                .code,
            Code::Refused
        );

        let mut wrong_readback = CaptureFake {
            answers: vec![
                captured(CapturedStatus::Exited(0), b"regular\n"),
                captured(
                    CapturedStatus::Exited(0),
                    format!("700\n{}\n{digest}\n", bytes.len()).into_bytes(),
                ),
                captured(CapturedStatus::Exited(0), b"changed".to_vec()),
            ],
            ..CaptureFake::default()
        };
        assert_eq!(
            transport
                .upload_exact_with(
                    "/private/var/tmp/orchard/kloader",
                    0o700,
                    bytes,
                    Duration::from_secs(20),
                    &mut wrong_readback,
                )
                .unwrap_err()
                .code,
            Code::Refused
        );

        let mut wrong_mode = CaptureFake {
            answers: vec![
                captured(CapturedStatus::Exited(0), b"regular\n"),
                captured(
                    CapturedStatus::Exited(0),
                    format!("600\n{}\n{digest}\n", bytes.len()).into_bytes(),
                ),
            ],
            ..CaptureFake::default()
        };
        assert_eq!(
            transport
                .upload_exact_with(
                    "/private/var/tmp/orchard/kloader",
                    0o700,
                    bytes,
                    Duration::from_secs(20),
                    &mut wrong_mode,
                )
                .unwrap_err()
                .code,
            Code::Refused
        );

        let mut symlink = CaptureFake {
            answers: vec![captured(CapturedStatus::Exited(0), b"unsafe\n")],
            ..CaptureFake::default()
        };
        assert_eq!(
            transport
                .upload_exact_with(
                    "/private/var/tmp/orchard/kloader",
                    0o700,
                    bytes,
                    Duration::from_secs(20),
                    &mut symlink,
                )
                .unwrap_err()
                .code,
            Code::Refused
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
