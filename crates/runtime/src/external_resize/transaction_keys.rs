//! Durable per-run SSH keys shared by P105 native and Linux recovery.
//!
//! A fresh transaction creates both Ed25519 keypairs in one private staging
//! directory and publishes the complete set with one rename. Resuming a run
//! accepts those exact files as its sole key authority. A partial published
//! set requires inspection.

use base64::Engine;
use orchard_cache::{Code, Context, Error, Result};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const CLIENT_PRIVATE: &str = "client_ed25519";
const CLIENT_PUBLIC: &str = "client_ed25519.pub";
const HOST_PRIVATE: &str = "native_host_ed25519";
const HOST_PUBLIC: &str = "native_host_ed25519.pub";
const RUN_ID: &str = "run-id";
const PRIVATE_BYTES: u64 = 419;
const CLIENT_PUBLIC_BYTES: usize = 108;
const HOST_PUBLIC_BYTES: usize = 106;
const LINUX_AUTHORIZED_BYTES: usize = 81;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_OUTPUT: usize = 64 << 10;
const POLL: Duration = Duration::from_millis(10);
const PIPE_CLOSE_GRACE: Duration = Duration::from_millis(100);
const SSH_KEYGEN: &str = "/usr/bin/ssh-keygen";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicKey {
    pub path: PathBuf,
    pub line: String,
    pub comment: String,
    pub line_sha256: String,
    pub blob_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionKeys {
    pub run_id: String,
    pub directory: PathBuf,
    pub client_private: PathBuf,
    pub client_public: PublicKey,
    pub native_host_private: PathBuf,
    pub native_host_public: PublicKey,
    pub native_host_ssh_key: String,
    pub linux_authorized_line: String,
    pub linux_authorized_sha256: String,
}

/// Creates one complete key set or verifies the already published set.
/// `directory` must be an absent child of a private transaction directory,
/// or the complete directory from an earlier invocation of the same run.
pub fn load_or_create(directory: &Path, run_id: &str) -> Result<TransactionKeys> {
    let suffix = run_suffix(run_id)?;
    let parent = directory
        .parent()
        .ok_or_else(|| format_error("the transaction key directory has no parent"))?;
    require_private_directory(parent, "transaction state")?;
    match fs::symlink_metadata(directory) {
        Ok(_) => return load(directory, run_id, &suffix),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context(directory.display()),
    }

    let staging = staging_path(directory);
    match fs::symlink_metadata(&staging) {
        Ok(_) => {
            return Err(format_error(
                "an interrupted transaction key staging directory requires inspection",
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context(staging.display()),
    }
    if let Err(error) = create_private_directory(&staging) {
        if fs::symlink_metadata(&staging).is_ok() {
            return Err(format_error(
                "another transaction key creation is already in progress",
            ));
        }
        return Err(error);
    }
    let result = (|| {
        let client_comment = format!("orchard-p105-client-{suffix}");
        let host_comment = format!("orchard-p105-host-{suffix}");
        write_private(&staging.join(RUN_ID), format!("{run_id}\n").as_bytes())?;
        generate(&staging.join(CLIENT_PRIVATE), &client_comment)?;
        generate(&staging.join(HOST_PRIVATE), &host_comment)?;
        set_mode(&staging.join(CLIENT_PUBLIC), 0o600)?;
        set_mode(&staging.join(HOST_PUBLIC), 0o600)?;

        let client = read_public(
            &staging.join(CLIENT_PUBLIC),
            &client_comment,
            CLIENT_PUBLIC_BYTES,
            "client public key",
        )?;
        let linux = format!("ssh-ed25519 {}\n", client.encoded);
        if linux.len() != LINUX_AUTHORIZED_BYTES {
            return Err(format_error(
                "the generated Linux authorized key has another size",
            ));
        }
        load(&staging, run_id, &suffix)?;
        sync_tree(&staging)?;
        sync_dir(parent)?;

        match publish_exclusive(&staging, directory) {
            Ok(()) => {
                sync_dir(parent)?;
                load(directory, run_id, &suffix)
            }
            Err(_) if fs::symlink_metadata(directory).is_ok() => {
                remove_created_tree(&staging, parent);
                // Another process won the atomic publication. Its complete
                // set is the transaction authority for this run.
                load(directory, run_id, &suffix)
            }
            Err(error) => Err(error).context(directory.display()),
        }
    })();
    if result.is_err() {
        remove_created_tree(&staging, parent);
    }
    result
}

fn load(directory: &Path, run_id: &str, suffix: &str) -> Result<TransactionKeys> {
    require_private_directory(directory, "transaction key")?;
    require_inventory(directory)?;
    let stored_run_id = read_file(
        &directory.join(RUN_ID),
        (run_id.len() + 1) as u64,
        0o600,
        "transaction run ID",
    )?;
    if stored_run_id != format!("{run_id}\n").as_bytes() {
        return Err(format_error(
            "the transaction key state belongs to another run",
        ));
    }
    let client_comment = format!("orchard-p105-client-{suffix}");
    let host_comment = format!("orchard-p105-host-{suffix}");
    let client_private = directory.join(CLIENT_PRIVATE);
    let host_private = directory.join(HOST_PRIVATE);
    let client_private_bytes =
        read_file(&client_private, PRIVATE_BYTES, 0o600, "client private key")?;
    let host_private_bytes = read_file(
        &host_private,
        PRIVATE_BYTES,
        0o600,
        "native host private key",
    )?;
    require_private_key(&client_private_bytes, "client private key")?;
    require_private_key(&host_private_bytes, "native host private key")?;

    let client_path = directory.join(CLIENT_PUBLIC);
    let host_path = directory.join(HOST_PUBLIC);
    let client = read_public(
        &client_path,
        &client_comment,
        CLIENT_PUBLIC_BYTES,
        "client public key",
    )?;
    let host = read_public(
        &host_path,
        &host_comment,
        HOST_PUBLIC_BYTES,
        "native host public key",
    )?;
    require_pair(&client_private, &client, "client")?;
    require_pair(&host_private, &host, "native host")?;

    let linux_line = format!("ssh-ed25519 {}\n", client.encoded);
    if linux_line.len() != LINUX_AUTHORIZED_BYTES {
        return Err(format_error("the Linux authorized key has another size"));
    }

    Ok(TransactionKeys {
        run_id: run_id.to_owned(),
        directory: directory.to_owned(),
        client_private,
        client_public: PublicKey {
            path: client_path,
            line: client.line.clone(),
            comment: client_comment,
            line_sha256: sha256(client.line.as_bytes()),
            blob_sha256: sha256(&client.blob),
        },
        native_host_private: host_private,
        native_host_public: PublicKey {
            path: host_path,
            line: host.line.clone(),
            comment: host_comment,
            line_sha256: sha256(host.line.as_bytes()),
            blob_sha256: sha256(&host.blob),
        },
        native_host_ssh_key: format!("ssh-ed25519 {}", host.encoded),
        linux_authorized_sha256: sha256(linux_line.as_bytes()),
        linux_authorized_line: linux_line,
    })
}

struct ParsedPublic {
    line: String,
    encoded: String,
    blob: Vec<u8>,
}

fn read_public(path: &Path, comment: &str, bytes: usize, name: &str) -> Result<ParsedPublic> {
    let raw = read_file(path, bytes as u64, 0o600, name)?;
    let line =
        String::from_utf8(raw).map_err(|_| format_error(format!("the {name} is not UTF-8")))?;
    let without_newline = line
        .strip_suffix('\n')
        .ok_or_else(|| format_error(format!("the {name} has no final newline")))?;
    let mut fields = without_newline.split(' ');
    let algorithm = fields.next();
    let encoded = fields.next();
    let seen_comment = fields.next();
    if line.len() != bytes
        || algorithm != Some("ssh-ed25519")
        || seen_comment != Some(comment)
        || fields.next().is_some()
    {
        return Err(format_error(format!(
            "the {name} is not the exact transaction public line"
        )));
    }
    let encoded = encoded.unwrap_or_default();
    let blob = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| format_error(format!("the {name} is not canonical base64")))?;
    if blob.len() != 51
        || blob.get(0..4) != Some(11u32.to_be_bytes().as_slice())
        || blob.get(4..15) != Some(b"ssh-ed25519")
        || blob.get(15..19) != Some(32u32.to_be_bytes().as_slice())
        || base64::engine::general_purpose::STANDARD.encode(&blob) != encoded
    {
        return Err(format_error(format!(
            "the {name} is not an Ed25519 SSH public blob"
        )));
    }
    let encoded = encoded.to_owned();
    Ok(ParsedPublic {
        line,
        encoded,
        blob,
    })
}

fn require_pair(private: &Path, public: &ParsedPublic, name: &str) -> Result<()> {
    let output = run(
        SSH_KEYGEN,
        &["-y".into(), "-f".into(), private.as_os_str().to_owned()],
        COMMAND_TIMEOUT,
        &format!("verify {name} keypair"),
    )?;
    let derived = String::from_utf8(output.stdout)
        .map_err(|_| format_error(format!("ssh-keygen returned non-UTF-8 for the {name} key")))?;
    let mut fields = derived.split_whitespace();
    let algorithm = fields.next();
    let encoded = fields.next();
    let _comment = fields.next();
    if algorithm != Some("ssh-ed25519")
        || encoded != Some(public.encoded.as_str())
        || fields.next().is_some()
    {
        return Err(format_error(format!(
            "the {name} public key does not match its private key"
        )));
    }
    Ok(())
}

fn generate(path: &Path, comment: &str) -> Result<()> {
    let path = path
        .to_str()
        .ok_or_else(|| Error::new(Code::Unsupported, "the transaction key path is not UTF-8"))?;
    run(
        SSH_KEYGEN,
        &[
            "-q".into(),
            "-t".into(),
            "ed25519".into(),
            "-N".into(),
            "".into(),
            "-C".into(),
            comment.into(),
            "-f".into(),
            path.into(),
        ],
        COMMAND_TIMEOUT,
        "generate transaction Ed25519 key",
    )?;
    Ok(())
}

#[derive(Debug)]
struct Output {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run(
    program: &str,
    arguments: &[std::ffi::OsString],
    timeout: Duration,
    action: &str,
) -> Result<Output> {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: setsid is async-signal-safe and touches no Rust state.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
    }
    let mut child = command.spawn().map_err(|error| {
        Error::new(
            Code::NotFound,
            format!("{program} is required to {action}: {error}"),
        )
    })?;
    let pid = child.id() as i32;
    let deadline = Instant::now() + timeout;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let terminal = Arc::new(AtomicBool::new(false));
    let stdout_terminal = Arc::clone(&terminal);
    let stderr_terminal = Arc::clone(&terminal);
    let stdout_reader = thread::spawn(move || read_capped(stdout, deadline, stdout_terminal));
    let stderr_reader = thread::spawn(move || read_capped(stderr, deadline, stderr_terminal));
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
    stop_group(pid, &mut child);
    terminal.store(true, Ordering::Release);
    let waited = child.wait().ok();
    let stdout = stdout_reader
        .join()
        .map_err(|_| Error::new(Code::Io, format!("{action} stdout reader panicked")))??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| Error::new(Code::Io, format!("{action} stderr reader panicked")))??;
    if timed_out {
        return Err(Error::new(Code::Timeout, format!("{action} timed out")));
    }
    if let Some(error) = wait_error {
        return Err(Error::from(error).context(format!("wait to {action}")));
    }
    if !stdout.eof || !stderr.eof {
        return Err(Error::new(
            Code::Timeout,
            format!("{action} descendant kept an output pipe open"),
        ));
    }
    if stdout.overflow || stderr.overflow {
        return Err(Error::new(
            Code::TooLarge,
            format!("{action} wrote too much output"),
        ));
    }
    let status = status
        .or(waited)
        .ok_or_else(|| Error::new(Code::Io, format!("{action} did not return a status")))?;
    let output = Output {
        status,
        stdout: stdout.bytes,
        stderr: stderr.bytes,
    };
    if !output.status.success() {
        return Err(Error::new(
            Code::Io,
            format!(
                "{action} failed; stderr bytes {}, sha256 {}",
                output.stderr.len(),
                sha256(&output.stderr)
            ),
        ));
    }
    Ok(output)
}

struct CappedOutput {
    bytes: Vec<u8>,
    overflow: bool,
    eof: bool,
}

fn read_capped(
    mut reader: impl Read + AsRawFd,
    deadline: Instant,
    terminal: Arc<AtomicBool>,
) -> std::io::Result<CappedOutput> {
    set_nonblocking(reader.as_raw_fd())?;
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
        match reader.read(&mut buffer) {
            Ok(0) => {
                return Ok(CappedOutput {
                    bytes,
                    overflow,
                    eof: true,
                });
            }
            Ok(count) => {
                let keep = count.min(MAX_OUTPUT.saturating_sub(bytes.len()));
                bytes.extend_from_slice(&buffer[..keep]);
                overflow |= keep != count;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(POLL.min(deadline.saturating_duration_since(now)));
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn set_nonblocking(descriptor: i32) -> std::io::Result<()> {
    // SAFETY: fcntl is called for the live pipe descriptor owned by the reader.
    let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: F_SETFL changes only status flags on the same live descriptor.
    if unsafe { libc::fcntl(descriptor, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn stop_group(pid: i32, child: &mut std::process::Child) {
    #[cfg(unix)]
    unsafe {
        libc::killpg(pid, libc::SIGKILL);
    }
    let _ = child.kill();
}

fn staging_path(directory: &Path) -> PathBuf {
    let mut digest = Sha256::new();
    digest.update(b"orchard-p105-transaction-keys\0");
    digest.update(directory.as_os_str().as_encoded_bytes());
    let digest = format!("{:x}", digest.finalize());
    directory
        .parent()
        .expect("the caller checked the parent")
        .join(format!(".transaction-keys-{}.partial", &digest[..32]))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn publish_exclusive(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    fn path(path: &Path) -> std::io::Result<CString> {
        CString::new(path.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
    }

    let from = path(from)?;
    let to = path(to)?;
    #[cfg(target_os = "macos")]
    let result = unsafe {
        libc::renameatx_np(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn publish_exclusive(_from: &Path, _to: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "exclusive directory publication is unavailable on this host",
    ))
}

fn run_suffix(run_id: &str) -> Result<String> {
    if run_id.len() != 36
        || run_id.as_bytes().get(8) != Some(&b'-')
        || run_id.as_bytes().get(13) != Some(&b'-')
        || run_id.as_bytes().get(18) != Some(&b'-')
        || run_id.as_bytes().get(23) != Some(&b'-')
        || run_id.bytes().enumerate().any(|(index, byte)| {
            !matches!(index, 8 | 13 | 18 | 23)
                && (!byte.is_ascii_hexdigit() || byte.is_ascii_uppercase())
        })
    {
        return Err(format_error(
            "the transaction run ID is not a canonical lowercase UUID",
        ));
    }
    Ok(run_id
        .bytes()
        .filter(|byte| *byte != b'-')
        .take(6)
        .map(char::from)
        .collect())
}

fn require_inventory(directory: &Path) -> Result<()> {
    let expected: BTreeSet<String> = [
        CLIENT_PRIVATE,
        CLIENT_PUBLIC,
        HOST_PRIVATE,
        HOST_PUBLIC,
        RUN_ID,
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let mut found = BTreeSet::new();
    for entry in fs::read_dir(directory).context(directory.display())? {
        let entry = entry.context(directory.display())?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| format_error("the transaction key inventory has a non-UTF-8 name"))?;
        if !found.insert(name) {
            return Err(format_error("the transaction key inventory repeats a name"));
        }
    }
    if found != expected {
        return Err(format_error(
            "the transaction key inventory is partial or has extra files",
        ));
    }
    Ok(())
}

fn require_private_key(bytes: &[u8], name: &str) -> Result<()> {
    if !bytes.starts_with(b"-----BEGIN OPENSSH PRIVATE KEY-----\n")
        || !bytes.ends_with(b"-----END OPENSSH PRIVATE KEY-----\n")
    {
        return Err(format_error(format!(
            "the {name} is not an OpenSSH private key"
        )));
    }
    Ok(())
}

fn read_file(path: &Path, bytes: u64, mode: u32, name: &str) -> Result<Vec<u8>> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(path).context(path.display())?;
    let metadata = file.metadata().context(path.display())?;
    if !metadata.file_type().is_file()
        || !owned_by_current_user(&metadata)
        || links(&metadata) != 1
        || mode_of(&metadata) != mode
        || metadata.len() != bytes
    {
        return Err(format_error(format!(
            "the {name} has unsafe type, owner, links, mode, or size"
        )));
    }
    let mut value = Vec::with_capacity(bytes as usize);
    file.read_to_end(&mut value).context(path.display())?;
    if value.len() as u64 != bytes {
        return Err(format_error(format!("the {name} changed while reading")));
    }
    Ok(value)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).context(path.display())?;
    file.write_all(bytes).context(path.display())?;
    file.sync_all().context(path.display())?;
    Ok(())
}

fn create_private_directory(path: &Path) -> Result<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).context(path.display())?;
    set_mode(path, 0o700)
}

fn require_private_directory(path: &Path, name: &str) -> Result<()> {
    if !path.is_absolute() {
        return Err(format_error(format!(
            "the {name} directory is not absolute"
        )));
    }
    let metadata = fs::symlink_metadata(path).context(path.display())?;
    if !metadata.file_type().is_dir()
        || metadata.file_type().is_symlink()
        || !owned_by_current_user(&metadata)
        || mode_of(&metadata) != 0o700
    {
        return Err(format_error(format!(
            "the {name} directory has unsafe type, owner, or mode"
        )));
    }
    Ok(())
}

fn sync_tree(directory: &Path) -> Result<()> {
    for name in [
        CLIENT_PRIVATE,
        CLIENT_PUBLIC,
        HOST_PRIVATE,
        HOST_PUBLIC,
        RUN_ID,
    ] {
        File::open(directory.join(name))
            .and_then(|file| file.sync_all())
            .context(directory.join(name).display())?;
    }
    sync_dir(directory)
}

fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)
        .and_then(|file| file.sync_all())
        .context(path.display())
}

fn remove_created_tree(path: &Path, parent: &Path) {
    if fs::symlink_metadata(path).is_ok() {
        let _ = fs::remove_dir_all(path);
        let _ = sync_dir(parent);
    }
}

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).context(path.display())?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

#[cfg(unix)]
fn owned_by_current_user(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.uid() == unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn owned_by_current_user(_metadata: &fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
fn links(metadata: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    metadata.nlink()
}

#[cfg(not(unix))]
fn links(_metadata: &fs::Metadata) -> u64 {
    1
}

#[cfg(unix)]
fn mode_of(metadata: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o7777
}

#[cfg(not(unix))]
fn mode_of(_metadata: &fs::Metadata) -> u32 {
    0o600
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn format_error(message: impl Into<String>) -> Error {
    Error::new(Code::Format, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    const RUN: &str = "12345678-1234-4234-8234-123456789abc";

    fn ssh_keygen_available() -> bool {
        Command::new(SSH_KEYGEN).arg("-?").output().is_ok()
    }

    fn parent() -> tempfile::TempDir {
        let temporary = tempfile::tempdir().unwrap();
        fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700)).unwrap();
        temporary
    }

    #[test]
    fn fresh_keys_resume_without_regeneration_and_share_one_client_blob() {
        if !ssh_keygen_available() {
            return;
        }
        let temporary = parent();
        let directory = temporary.path().join("keys");
        let first = load_or_create(&directory, RUN).unwrap();
        let second = load_or_create(&directory, RUN).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.client_public.line.len(), CLIENT_PUBLIC_BYTES);
        assert_eq!(first.native_host_public.line.len(), HOST_PUBLIC_BYTES);
        assert_eq!(first.linux_authorized_line.len(), LINUX_AUTHORIZED_BYTES);
        assert_eq!(first.native_host_ssh_key.len(), 80);
        assert_eq!(
            first.client_public.line_sha256,
            sha256(&fs::read(&first.client_public.path).unwrap())
        );
        assert_eq!(
            first.native_host_public.line_sha256,
            sha256(&fs::read(&first.native_host_public.path).unwrap())
        );
        let client_blob = base64::engine::general_purpose::STANDARD
            .decode(
                first
                    .linux_authorized_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(client_blob.len(), 51);
        assert_eq!(first.client_public.blob_sha256, sha256(&client_blob));
        assert!(first
            .client_public
            .line
            .ends_with(" orchard-p105-client-123456\n"));
        assert!(first
            .native_host_public
            .line
            .ends_with(" orchard-p105-host-123456\n"));
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 5);
        assert_eq!(
            fs::read_to_string(directory.join(RUN_ID)).unwrap(),
            format!("{RUN}\n")
        );
        assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 1);
    }

    #[test]
    fn invalid_run_and_partial_or_permissive_state_are_refused() {
        if !ssh_keygen_available() {
            return;
        }
        let temporary = parent();
        assert!(load_or_create(
            &temporary.path().join("uppercase"),
            "12345678-1234-4234-8234-123456789ABC"
        )
        .is_err());

        let partial = temporary.path().join("partial");
        create_private_directory(&partial).unwrap();
        write_private(&partial.join(CLIENT_PRIVATE), b"partial").unwrap();
        assert!(load_or_create(&partial, RUN).is_err());
        assert_eq!(fs::read(partial.join(CLIENT_PRIVATE)).unwrap(), b"partial");

        let directory = temporary.path().join("keys");
        load_or_create(&directory, RUN).unwrap();
        assert!(load_or_create(&directory, "12345699-1234-4234-8234-123456789abc").is_err());
        assert_eq!(
            fs::read_to_string(directory.join(RUN_ID)).unwrap(),
            format!("{RUN}\n")
        );
        fs::set_permissions(
            directory.join(CLIENT_PRIVATE),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(load_or_create(&directory, RUN).is_err());
    }

    #[test]
    fn links_comments_and_keypair_replacements_are_refused() {
        if !ssh_keygen_available() {
            return;
        }
        let temporary = parent();
        let directory = temporary.path().join("keys");
        load_or_create(&directory, RUN).unwrap();
        fs::remove_file(directory.join(HOST_PUBLIC)).unwrap();
        symlink(CLIENT_PUBLIC, directory.join(HOST_PUBLIC)).unwrap();
        assert!(load_or_create(&directory, RUN).is_err());

        let first = temporary.path().join("first");
        let second = temporary.path().join("second");
        load_or_create(&first, RUN).unwrap();
        load_or_create(&second, RUN).unwrap();
        fs::copy(second.join(CLIENT_PUBLIC), first.join(CLIENT_PUBLIC)).unwrap();
        fs::set_permissions(first.join(CLIENT_PUBLIC), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(load_or_create(&first, RUN).is_err());

        let line = fs::read_to_string(second.join(HOST_PUBLIC)).unwrap();
        fs::write(
            second.join(HOST_PUBLIC),
            line.replace("host-123456", "host-654321"),
        )
        .unwrap();
        fs::set_permissions(second.join(HOST_PUBLIC), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(load_or_create(&second, RUN).is_err());
    }

    #[test]
    fn interrupted_staging_and_existing_publication_are_refused() {
        let temporary = parent();
        let directory = temporary.path().join("keys");
        let staging = staging_path(&directory);
        create_private_directory(&staging).unwrap();
        write_private(&staging.join(RUN_ID), format!("{RUN}\n").as_bytes()).unwrap();
        assert!(load_or_create(&directory, RUN).is_err());
        assert!(staging.is_dir());
        assert!(!directory.exists());

        let source = temporary.path().join("source");
        let destination = temporary.path().join("destination");
        create_private_directory(&source).unwrap();
        create_private_directory(&destination).unwrap();
        assert!(publish_exclusive(&source, &destination).is_err());
        assert!(source.is_dir());
        assert!(destination.is_dir());
    }

    #[test]
    fn bounded_runner_kills_a_descendant_which_holds_its_pipes() {
        let temporary = parent();
        let pid_path = temporary.path().join("pid");
        let script = format!("sleep 30 & echo $! > {} ; wait", pid_path.display());
        let error = run(
            "/bin/sh",
            &["-c".into(), script.into()],
            Duration::from_millis(100),
            "test process group",
        )
        .unwrap_err();
        assert_eq!(error.code, Code::Timeout);
        let pid: i32 = fs::read_to_string(pid_path)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if unsafe { libc::kill(pid, 0) } != 0 {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("the timed-out descendant is still alive");
    }

    #[test]
    fn bounded_runner_rejects_excess_output() {
        let error = run(
            "/usr/bin/head",
            &["-c".into(), "70000".into(), "/dev/zero".into()],
            Duration::from_secs(2),
            "test output cap",
        )
        .unwrap_err();
        assert_eq!(error.code, Code::TooLarge);
    }

    #[test]
    fn escaped_session_cannot_hold_key_helper_pipes() {
        let source = "import os, time\nif os.fork() == 0:\n    os.setsid()\n    time.sleep(1)\n    os._exit(0)\nos._exit(0)";
        let started = Instant::now();
        let error = run(
            "/usr/bin/python3",
            &["-I".into(), "-B".into(), "-c".into(), source.into()],
            Duration::from_secs(2),
            "test escaped process",
        )
        .unwrap_err();
        assert_eq!(error.code, Code::Timeout);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn key_helper_receives_only_fixed_environment() {
        let output = run(
            "/usr/bin/env",
            &[],
            Duration::from_secs(1),
            "inspect helper environment",
        )
        .unwrap();
        let mut lines: Vec<_> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        lines.sort();
        assert_eq!(lines, ["LANG=C", "LC_ALL=C", "PATH=/usr/bin:/bin"]);
    }
}
