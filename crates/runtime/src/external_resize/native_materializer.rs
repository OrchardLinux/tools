//! Durable invocation of the verified P105 native recovery materializer.
use super::native_materialization::{self, Materialization, Request};
use super::native_provider::{Member, Provider};
use orchard_cache::{Code, Context, Error, Result};
use sha2::{Digest, Sha256};
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const REQUEST_FILE: &str = "materialize-request.json";
const OUTPUT_DIRECTORY: &str = "materialized";
const MATERIALIZER_COPY: &str = "materialize-native";
const RECIPE_COPY: &str = "p105-13G36.json";
const MAX_STDOUT: usize = 64 << 10;
const MAX_STDERR: usize = 64 << 10;
const POLL: Duration = Duration::from_millis(25);
const PIPE_CLOSE_GRACE: Duration = Duration::from_millis(100);
const XCRUN: &str = "/usr/bin/xcrun";
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
const SSH_KEYGEN: &str = "/usr/bin/ssh-keygen";
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);
const SANDBOX_PROFILE: &str = r#"
(version 1)
(deny default)
(import "system.sb")
(deny network*)

; Path traversal and realpath need metadata on ancestors. File contents and
; directory enumeration remain confined by the file-read rules below.
(allow file-read-metadata)

(allow process-fork)
(allow process-exec
  (literal (param "PYBIN"))
  (literal (param "PYAPP"))
  (literal "/usr/bin/ssh-keygen"))

(allow file-map-executable
  (subpath (param "PYROOT")))

(allow file-read* file-read-metadata file-test-existence
  (subpath (param "PYANCESTOR")))

(allow file-read* file-read-metadata file-test-existence
  (literal (param "CLIENT"))
  (literal (param "HOST"))
  (literal (param "SOURCE0"))
  (literal (param "SOURCE1"))
  (literal (param "SOURCE2"))
  (literal (param "SOURCE3"))
  (literal (param "SOURCE4"))
  (literal (param "SOURCE5"))
  (literal (param "SOURCE6")))

(allow file-read* file-read-metadata file-write* file-test-existence
  (subpath (param "NATIVE")))
"#;
static TEMPORARY: AtomicU64 = AtomicU64::new(0);

/// The production deadline includes process exit and pipe drainage.
pub const MATERIALIZE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Authenticated private material from one recipe invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultReceipt {
    pub request_path: PathBuf,
    pub output_path: PathBuf,
    pub materialization: Materialization,
}

#[derive(Debug)]
struct ProcessOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

struct Captured {
    bytes: Vec<u8>,
    overflow: bool,
    eof: bool,
}

struct Python {
    executable: PathBuf,
    framework: PathBuf,
    developer: PathBuf,
    app: PathBuf,
}

struct MaterializerSandbox {
    python: Python,
    definitions: Vec<OsString>,
}

/// Materializes or resumes one transaction under the caller's private run
/// directory. Existing state must match the same request byte for byte.
pub fn materialize(
    provider: &Provider,
    request: &Request,
    run_directory: &Path,
) -> Result<ResultReceipt> {
    materialize_with_timeout(provider, request, run_directory, MATERIALIZE_TIMEOUT)
}

fn materialize_with_timeout(
    provider: &Provider,
    request: &Request,
    run_directory: &Path,
    timeout: Duration,
) -> Result<ResultReceipt> {
    require_private_directory(run_directory, "resize transaction directory")?;
    native_materialization::verify_request(provider, request)?;
    let native = run_directory.join("native");
    ensure_private_directory(&native, "native materialization directory")?;
    require_inventory(&native)?;

    let request_path = native.join(REQUEST_FILE);
    persist_request(&request_path, &request.bytes)?;
    let materializer = stage_provider_member(
        provider,
        &provider.materializer,
        &native.join(MATERIALIZER_COPY),
        "materializer",
    )?;
    let recipe = stage_provider_member(
        provider,
        &provider.recipe,
        &native.join(RECIPE_COPY),
        "recipe",
    )?;
    let output_path = native.join(OUTPUT_DIRECTORY);
    match fs::symlink_metadata(&output_path) {
        Ok(_) => {
            let materialization = native_materialization::verify(provider, request, &output_path)?;
            require_inventory(&native)?;
            return Ok(ResultReceipt {
                request_path,
                output_path,
                materialization,
            });
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(Error::from(error).context(output_path.display())),
    }

    let sandbox = MaterializerSandbox::new(request, &native)?;
    let arguments = invocation_arguments(&recipe, &request_path, &output_path)?;
    let output = run_process(&sandbox, &materializer, &arguments, &native, timeout)?;
    stage_provider_member(
        provider,
        &provider.materializer,
        &materializer,
        "materializer",
    )?;
    stage_provider_member(provider, &provider.recipe, &recipe, "recipe")?;
    persist_request(&request_path, &request.bytes)?;
    require_materializer_success(&output)?;
    let materialization = native_materialization::verify(provider, request, &output_path)?;
    require_inventory(&native)?;
    Ok(ResultReceipt {
        request_path,
        output_path,
        materialization,
    })
}

fn require_materializer_success(output: &ProcessOutput) -> Result<()> {
    std::str::from_utf8(&output.stderr).map_err(|_| {
        Error::new(
            Code::Format,
            "native materializer stderr is not valid UTF-8",
        )
    })?;
    if !output.stdout.is_empty() {
        return Err(Error::new(
            Code::Format,
            "native materializer wrote to its reserved stdout",
        ));
    }
    if !output.status.success() {
        return Err(Error::new(
            Code::Io,
            "native materializer exited unsuccessfully",
        ));
    }
    Ok(())
}

fn invocation_arguments(recipe: &Path, request: &Path, output: &Path) -> Result<Vec<OsString>> {
    Ok(vec![
        "--recipe".into(),
        absolute_utf8(recipe, "native recipe")?.into(),
        "--request".into(),
        absolute_utf8(request, "native materialization request")?.into(),
        "--output".into(),
        absolute_utf8(output, "native materialization output")?.into(),
    ])
}

fn stage_provider_member(
    provider: &Provider,
    member: &Member,
    target: &Path,
    name: &str,
) -> Result<PathBuf> {
    let path = provider.root.join(&member.path);
    if !path.is_absolute() {
        return Err(Error::new(
            Code::Format,
            format!("native {name} path is not absolute"),
        ));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .context(path.display())?;
    let metadata = file.metadata().context(path.display())?;
    if !metadata.file_type().is_file()
        || metadata.uid() != effective_uid()
        || metadata.nlink() != 1
        || metadata.mode() & 0o7777 != member.mode
        || metadata.len() != member.bytes
    {
        return Err(Error::new(
            Code::Refused,
            format!("native {name} no longer matches its provider receipt"),
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    (&mut file)
        .take(member.bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .context(path.display())?;
    let after = file.metadata().context(path.display())?;
    if bytes.len() as u64 != member.bytes
        || after.len() != metadata.len()
        || after.mode() != metadata.mode()
        || after.uid() != metadata.uid()
        || after.nlink() != metadata.nlink()
        || hex_sha256(&bytes) != member.sha256
    {
        return Err(Error::new(
            Code::Refused,
            format!("native {name} no longer matches its provider receipt"),
        ));
    }
    persist_exact(target, &bytes, member.mode, name)?;
    Ok(target.to_owned())
}

impl MaterializerSandbox {
    fn new(request: &Request, native: &Path) -> Result<Self> {
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (request, native);
            return Err(Error::new(
                Code::Unsupported,
                "P105 native materialization requires macOS Seatbelt",
            ));
        }
        #[cfg(target_os = "macos")]
        {
            let python = discover_python()?;
            Self::from_paths(
                python,
                native,
                &request.keys.client_public_path,
                &request.keys.host_private_path,
                request.sources.values().map(|source| source.path.as_path()),
            )
        }
    }

    #[cfg(target_os = "macos")]
    fn from_paths<'a>(
        python: Python,
        native: &Path,
        client: &Path,
        host: &Path,
        sources: impl Iterator<Item = &'a Path>,
    ) -> Result<Self> {
        let mut definitions = vec![
            definition("PYROOT", &python.framework)?,
            definition("PYANCESTOR", &python.developer)?,
            definition("PYBIN", &python.executable)?,
            definition("PYAPP", &python.app)?,
            canonical_definition("CLIENT", client)?,
            canonical_definition("HOST", host)?,
            canonical_definition("NATIVE", native)?,
        ];
        let sources: Vec<_> = sources.collect();
        if sources.len() != 7 {
            return Err(Error::new(
                Code::Format,
                "native materialization does not have seven sandboxed sources",
            ));
        }
        for (index, source) in sources.into_iter().enumerate() {
            definitions.push(canonical_definition(&format!("SOURCE{index}"), source)?);
        }
        Ok(Self {
            python,
            definitions,
        })
    }
}

#[cfg(target_os = "macos")]
fn discover_python() -> Result<Python> {
    for path in [XCRUN, SANDBOX_EXEC, SSH_KEYGEN] {
        require_root_executable(Path::new(path), path)?;
    }
    let mut command = Command::new(XCRUN);
    command
        .args(["--find", "python3"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = run_command(command, DISCOVERY_TIMEOUT, "locate system Python")?;
    if !output.status.success() || !output.stderr.is_empty() {
        return Err(Error::new(
            Code::Unsupported,
            format!(
                "xcrun could not select Python; status {}, stderr bytes {}, sha256 {}",
                output.status,
                output.stderr.len(),
                hex_sha256(&output.stderr)
            ),
        ));
    }
    let stdout = std::str::from_utf8(&output.stdout)
        .map_err(|_| Error::new(Code::Format, "xcrun Python path is not UTF-8"))?;
    let selected = stdout
        .strip_suffix('\n')
        .filter(|path| !path.is_empty() && !path.contains('\n'))
        .ok_or_else(|| Error::new(Code::Format, "xcrun returned another Python path shape"))?;
    let executable = fs::canonicalize(selected).context(selected)?;
    require_root_executable(&executable, "selected Python")?;
    let framework = executable
        .ancestors()
        .find(|path| path.file_name() == Some(OsStr::new("Python3.framework")))
        .ok_or_else(|| {
            Error::new(
                Code::Unsupported,
                "selected Python is not inside Python3.framework",
            )
        })?
        .to_owned();
    let developer = framework
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or_else(|| Error::new(Code::Format, "selected Python has no developer root"))?
        .to_owned();
    if !qualified_developer(&developer) {
        return Err(Error::new(
            Code::Unsupported,
            "selected Python is outside Xcode or Command Line Tools",
        ));
    }
    let versions = framework.join("Versions");
    let relative = executable
        .strip_prefix(&versions)
        .map_err(|_| Error::new(Code::Format, "selected Python has another framework layout"))?;
    let mut components = relative.components();
    let version = components
        .next()
        .ok_or_else(|| Error::new(Code::Format, "selected Python has no framework version"))?;
    if components.next().map(|component| component.as_os_str()) != Some(OsStr::new("bin"))
        || components.next().is_none()
        || components.next().is_some()
    {
        return Err(Error::new(
            Code::Format,
            "selected Python has another framework executable path",
        ));
    }
    let app = versions
        .join(version.as_os_str())
        .join("Resources/Python.app/Contents/MacOS/Python");
    require_root_executable(&app, "selected Python app")?;
    Ok(Python {
        executable,
        framework,
        developer,
        app,
    })
}

#[cfg(target_os = "macos")]
fn qualified_developer(path: &Path) -> bool {
    if path == Path::new("/Library/Developer/CommandLineTools") {
        return true;
    }
    let Some(contents) = path.parent() else {
        return false;
    };
    let Some(application) = contents.parent() else {
        return false;
    };
    path.file_name() == Some(OsStr::new("Developer"))
        && contents.file_name() == Some(OsStr::new("Contents"))
        && application.extension() == Some(OsStr::new("app"))
        && application.parent() == Some(Path::new("/Applications"))
}

#[cfg(target_os = "macos")]
fn require_root_executable(path: &Path, name: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context(path.display())?;
    if !metadata.file_type().is_file()
        || metadata.uid() != 0
        || metadata.nlink() != 1
        || metadata.mode() & 0o022 != 0
        || metadata.mode() & 0o111 == 0
    {
        return Err(Error::new(
            Code::Refused,
            format!("{name} is not a protected root-owned executable"),
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn definition(name: &str, path: &Path) -> Result<OsString> {
    if !path.is_absolute() {
        return Err(Error::new(
            Code::Format,
            format!("native sandbox path {name} is not absolute"),
        ));
    }
    let mut value = OsString::from(name);
    value.push("=");
    value.push(path);
    Ok(value)
}

#[cfg(target_os = "macos")]
fn canonical_definition(name: &str, path: &Path) -> Result<OsString> {
    let canonical = fs::canonicalize(path).context(path.display())?;
    definition(name, &canonical)
}

fn run_process(
    sandbox: &MaterializerSandbox,
    script: &Path,
    arguments: &[OsString],
    current_directory: &Path,
    timeout: Duration,
) -> Result<ProcessOutput> {
    let command = materializer_command(sandbox, script, arguments, current_directory);
    run_command(command, timeout, "native materializer")
}

fn run_command(mut command: Command, timeout: Duration, name: &str) -> Result<ProcessOutput> {
    let started = Instant::now();
    let deadline = started + timeout;
    // SAFETY: setsid is async-signal-safe and touches no Rust state.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().context(format!("start {name}"))?;
    let pid = child.id() as i32;
    let stdout = child.stdout.take().expect("piped materializer stdout");
    let stderr = child.stderr.take().expect("piped materializer stderr");
    let terminal = Arc::new(AtomicBool::new(false));
    let stdout_terminal = Arc::clone(&terminal);
    let stderr_terminal = Arc::clone(&terminal);
    let stdout =
        std::thread::spawn(move || bounded_read(stdout, MAX_STDOUT, deadline, stdout_terminal));
    let stderr =
        std::thread::spawn(move || bounded_read(stderr, MAX_STDERR, deadline, stderr_terminal));
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(error) => {
                stop_group(pid, &mut child);
                terminal.store(true, Ordering::Release);
                let _ = stdout.join();
                let _ = stderr.join();
                return Err(Error::from(error).context(format!("wait for {name}")));
            }
        }
        if started.elapsed() >= timeout {
            timed_out = true;
            break None;
        }
        std::thread::sleep(POLL);
    };
    // A helper may retain either pipe after the direct child exits. End the
    // isolated group before joining readers on every terminal path.
    stop_group(pid, &mut child);
    terminal.store(true, Ordering::Release);
    let stdout = stdout
        .join()
        .map_err(|_| Error::new(Code::Io, "native materializer stdout reader failed"))??;
    let stderr = stderr
        .join()
        .map_err(|_| Error::new(Code::Io, "native materializer stderr reader failed"))??;
    if timed_out {
        return Err(Error::new(Code::Timeout, "native materializer timed out"));
    }
    if !stdout.eof || !stderr.eof {
        return Err(Error::new(
            Code::Timeout,
            "native materializer descendant kept an output pipe open",
        ));
    }
    if stdout.overflow || stderr.overflow {
        return Err(Error::new(
            Code::TooLarge,
            "native materializer output exceeded its limit",
        ));
    }
    Ok(ProcessOutput {
        status: status.expect("completed materializer has an exit status"),
        stdout: stdout.bytes,
        stderr: stderr.bytes,
    })
}

fn materializer_command(
    sandbox: &MaterializerSandbox,
    script: &Path,
    arguments: &[OsString],
    current_directory: &Path,
) -> Command {
    let mut command = Command::new(SANDBOX_EXEC);
    for definition in &sandbox.definitions {
        command.arg("-D").arg(definition);
    }
    command
        .arg("-p")
        .arg(SANDBOX_PROFILE)
        .arg(&sandbox.python.executable)
        .arg("-I")
        .arg("-B")
        .arg(script)
        .args(arguments)
        .current_dir(current_directory)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn bounded_read(
    mut input: impl Read + AsRawFd,
    limit: usize,
    deadline: Instant,
    terminal: Arc<AtomicBool>,
) -> Result<Captured> {
    set_nonblocking(input.as_raw_fd())?;
    let mut kept = Vec::new();
    let mut buffer = [0u8; 8192];
    let mut overflow = false;
    let mut terminal_seen = None;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Ok(Captured {
                bytes: kept,
                overflow,
                eof: false,
            });
        }
        if terminal.load(Ordering::Acquire) {
            let seen = terminal_seen.get_or_insert(now);
            if now.duration_since(*seen) >= PIPE_CLOSE_GRACE {
                return Ok(Captured {
                    bytes: kept,
                    overflow,
                    eof: false,
                });
            }
        }
        match input.read(&mut buffer) {
            Ok(0) => {
                return Ok(Captured {
                    bytes: kept,
                    overflow,
                    eof: true,
                });
            }
            Ok(count) => {
                let room = limit.saturating_sub(kept.len());
                kept.extend_from_slice(&buffer[..count.min(room)]);
                overflow |= count > room;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(POLL.min(deadline.saturating_duration_since(now)));
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
}

fn set_nonblocking(descriptor: i32) -> Result<()> {
    // SAFETY: fcntl is called for the live pipe descriptor owned by the reader.
    let flags = unsafe { libc::fcntl(descriptor, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: F_SETFL changes only the status flags on the same live descriptor.
    if unsafe { libc::fcntl(descriptor, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

fn stop_group(pid: i32, child: &mut std::process::Child) {
    // SAFETY: killpg receives the process group created for this child.
    unsafe {
        libc::killpg(pid, libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn require_inventory(native: &Path) -> Result<()> {
    let mut names = Vec::new();
    for entry in fs::read_dir(native).context(native.display())? {
        let entry = entry.context(native.display())?;
        let name = entry.file_name().into_string().map_err(|_| {
            Error::new(
                Code::Format,
                "native materialization state has a non-UTF-8 member",
            )
        })?;
        if name != REQUEST_FILE
            && name != OUTPUT_DIRECTORY
            && name != MATERIALIZER_COPY
            && name != RECIPE_COPY
        {
            return Err(Error::new(
                Code::Refused,
                "native materialization state contains an unexpected member",
            ));
        }
        names.push(name);
    }
    names.sort();
    names.dedup();
    if names.len() > 4 {
        return Err(Error::new(
            Code::Refused,
            "native materialization state repeats a canonical member",
        ));
    }
    Ok(())
}

fn persist_request(path: &Path, bytes: &[u8]) -> Result<()> {
    persist_exact(path, bytes, 0o600, "native materialization request")
}

fn persist_exact(path: &Path, bytes: &[u8], mode: u32, name: &str) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            require_file(path, &metadata, bytes.len() as u64, mode, name)?;
            let existing = read_nofollow(path, bytes.len() as u64, mode, name)?;
            if existing != bytes {
                return Err(Error::new(
                    Code::Refused,
                    format!("existing {name} differs from its authenticated bytes"),
                ));
            }
            return Ok(());
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(Error::from(error).context(path.display())),
    }

    let sequence = TEMPORARY.fetch_add(1, Ordering::Relaxed);
    let leaf = path
        .file_name()
        .and_then(|leaf| leaf.to_str())
        .ok_or_else(|| Error::new(Code::Format, format!("{name} path has no UTF-8 name")))?;
    let temporary = path.with_file_name(format!(".{leaf}.new-{}-{sequence}", std::process::id()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temporary)
            .context(temporary.display())?;
        file.write_all(bytes).context(temporary.display())?;
        file.sync_all().context(temporary.display())?;
        match fs::hard_link(&temporary, path) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                fs::remove_file(&temporary).context(temporary.display())?;
                return persist_exact(path, bytes, mode, name);
            }
            Err(error) => return Err(Error::from(error).context(path.display())),
        }
        fs::remove_file(&temporary).context(temporary.display())?;
        sync_directory(path.parent().expect("request has a parent"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn read_nofollow(path: &Path, maximum: u64, mode: u32, name: &str) -> Result<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .context(path.display())?;
    let metadata = file.metadata().context(path.display())?;
    require_file(path, &metadata, maximum, mode, name)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.read_to_end(&mut bytes).context(path.display())?;
    Ok(bytes)
}

fn require_file(
    path: &Path,
    metadata: &fs::Metadata,
    size: u64,
    mode: u32,
    name: &str,
) -> Result<()> {
    if !metadata.file_type().is_file()
        || metadata.uid() != effective_uid()
        || metadata.nlink() != 1
        || metadata.mode() & 0o7777 != mode
        || metadata.len() != size
    {
        return Err(Error::new(
            Code::Refused,
            format!("{} is not the protected {name}", path.display()),
        ));
    }
    Ok(())
}

fn ensure_private_directory(path: &Path, name: &str) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => require_private_directory(path, name),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let parent = path.parent().ok_or_else(|| {
                Error::new(Code::Format, format!("{name} has no parent directory"))
            })?;
            require_private_directory(parent, "resize transaction directory")?;
            match DirBuilder::new().mode(0o700).create(path) {
                Ok(()) => {
                    sync_directory(parent)?;
                    require_private_directory(path, name)
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    require_private_directory(path, name)
                }
                Err(error) => Err(Error::from(error).context(path.display())),
            }
        }
        Err(error) => Err(Error::from(error).context(path.display())),
    }
}

fn require_private_directory(path: &Path, name: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context(path.display())?;
    if !metadata.file_type().is_dir()
        || metadata.uid() != effective_uid()
        || metadata.mode() & 0o7777 != 0o700
    {
        return Err(Error::new(
            Code::Refused,
            format!("{name} is not an owned mode-0700 directory"),
        ));
    }
    Ok(())
}

fn sync_directory(path: &Path) -> Result<()> {
    fs::File::open(path)
        .and_then(|directory| directory.sync_all())
        .context(path.display())
}

fn absolute_utf8<'a>(path: &'a Path, name: &str) -> Result<&'a str> {
    if !path.is_absolute() {
        return Err(Error::new(
            Code::Format,
            format!("{name} path is not absolute"),
        ));
    }
    path.to_str()
        .ok_or_else(|| Error::new(Code::Format, format!("{name} path is not UTF-8")))
}

fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and does not dereference pointers.
    unsafe { libc::geteuid() }
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_boards::release::Receipt;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn member(path: &str, mode: u32, bytes: &[u8]) -> Member {
        Member {
            path: path.into(),
            bytes: bytes.len() as u64,
            mode,
            sha256: hex_sha256(bytes),
        }
    }

    fn provider(root: &Path, materializer: Member, recipe: Member) -> Provider {
        let receipt = || Receipt {
            url: "file:///provider".into(),
            bytes: 1,
            sha256: "a".repeat(64),
            expanded_bytes: None,
        };
        Provider {
            root: root.into(),
            route: "p105-resize-native".into(),
            platform: "darwin-arm64".into(),
            index: receipt(),
            archive: receipt(),
            manifest_sha256: "b".repeat(64),
            source_repository: "example/provider".into(),
            source_revision: "c".repeat(40),
            materializer,
            launcher: member("bin/launch-native", 0o755, b"launcher"),
            launch: super::super::native_provider::test_launch_contract(),
            recipe,
        }
    }

    fn private_directory() -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        directory
    }

    fn python_script(source: &str) -> (tempfile::TempDir, PathBuf) {
        let directory = private_directory();
        let path = directory.path().join("materializer");
        fs::write(&path, format!("#!/usr/bin/env python3\n{source}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        (directory, path)
    }

    fn python_command(path: &Path) -> Command {
        let mut command = Command::new("/usr/bin/python3");
        command
            .arg("-I")
            .arg("-B")
            .arg(path)
            .current_dir(path.parent().unwrap())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "C")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn run_python(path: &Path, timeout: Duration) -> Result<ProcessOutput> {
        run_command(python_command(path), timeout, "test Python")
    }

    fn generated_private_sentinel() -> String {
        let directory = private_directory();
        let private = directory.path().join("native_host_ed25519");
        let status = Command::new(SSH_KEYGEN)
            .args([
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-C",
                "orchard-p105-host-012345",
                "-f",
            ])
            .arg(&private)
            .status()
            .unwrap();
        assert!(status.success());
        let private = fs::read_to_string(private).unwrap();
        let fragment: String = private
            .lines()
            .nth(1)
            .unwrap()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(24)
            .collect();
        assert_eq!(fragment.len(), 24);
        format!("private-{fragment}")
    }

    #[test]
    fn invocation_uses_the_frozen_recipe_request_and_output_order() {
        let args = invocation_arguments(
            Path::new("/provider/recipe/p105-13G36.json"),
            Path::new("/private/run/native/materialize-request.json"),
            Path::new("/private/run/native/materialized"),
        )
        .unwrap();
        assert_eq!(
            args,
            [
                "--recipe",
                "/provider/recipe/p105-13G36.json",
                "--request",
                "/private/run/native/materialize-request.json",
                "--output",
                "/private/run/native/materialized",
            ]
            .map(OsString::from)
        );
    }

    #[test]
    fn request_is_durable_private_and_reused_only_when_exact() {
        let directory = private_directory();
        let path = directory.path().join(REQUEST_FILE);
        persist_request(&path, b"request").unwrap();
        persist_request(&path, b"request").unwrap();
        let metadata = fs::symlink_metadata(&path).unwrap();
        assert_eq!(metadata.mode() & 0o7777, 0o600);
        assert_eq!(metadata.nlink(), 1);
        assert!(persist_request(&path, b"changed").is_err());
    }

    #[test]
    fn request_rejects_symlinks_modes_and_unexpected_state() {
        let directory = private_directory();
        let target = directory.path().join("target");
        fs::write(&target, b"request").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        let path = directory.path().join(REQUEST_FILE);
        symlink(&target, &path).unwrap();
        assert!(persist_request(&path, b"request").is_err());
        fs::remove_file(&path).unwrap();
        fs::rename(&target, &path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(persist_request(&path, b"request").is_err());
        fs::write(directory.path().join("extra"), b"x").unwrap();
        assert!(require_inventory(directory.path()).is_err());
    }

    #[test]
    fn provider_members_are_reauthenticated_at_use() {
        let directory = private_directory();
        let bin = directory.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let materializer_path = bin.join("materialize-native");
        fs::write(&materializer_path, b"materializer").unwrap();
        fs::set_permissions(&materializer_path, fs::Permissions::from_mode(0o755)).unwrap();
        let recipe_directory = directory.path().join("recipe");
        fs::create_dir(&recipe_directory).unwrap();
        let recipe_path = recipe_directory.join("p105-13G36.json");
        fs::write(&recipe_path, b"recipe").unwrap();
        fs::set_permissions(&recipe_path, fs::Permissions::from_mode(0o644)).unwrap();
        let provider = provider(
            directory.path(),
            member("bin/materialize-native", 0o755, b"materializer"),
            member("recipe/p105-13G36.json", 0o644, b"recipe"),
        );
        let staged = directory.path().join("staged-materializer");
        assert_eq!(
            stage_provider_member(&provider, &provider.materializer, &staged, "materializer")
                .unwrap(),
            staged
        );
        assert_eq!(fs::read(&staged).unwrap(), b"materializer");
        assert_eq!(fs::metadata(&staged).unwrap().mode() & 0o7777, 0o755);
        fs::write(&materializer_path, b"materialize!").unwrap();
        assert!(
            stage_provider_member(&provider, &provider.materializer, &staged, "materializer")
                .is_err()
        );
    }

    #[test]
    fn process_requires_empty_stdout_and_utf8_stderr() {
        let (_directory, path) = python_script("import sys\nsys.stdout.write('forbidden')");
        let output = run_python(&path, Duration::from_secs(1)).unwrap();
        assert!(!output.stdout.is_empty());

        let (_directory, path) = python_script("import sys\nsys.stderr.buffer.write(b'\\xff')");
        let output = run_python(&path, Duration::from_secs(1)).unwrap();
        assert!(std::str::from_utf8(&output.stderr).is_err());
    }

    #[test]
    fn provider_stderr_and_its_digest_are_redacted() {
        let sentinel = generated_private_sentinel();
        let (_directory, path) = python_script(&format!(
            "import sys\nsys.stderr.write({sentinel:?})\nsys.exit(9)"
        ));
        let output = run_python(&path, Duration::from_secs(1)).unwrap();
        let error = require_materializer_success(&output).unwrap_err();
        let serialized = serde_json::to_string(&error).unwrap();
        let digest = hex_sha256(sentinel.as_bytes());
        for rendered in [&error.message, &serialized] {
            assert!(!rendered.contains(&sentinel));
            assert!(!rendered.contains(&digest));
        }
    }

    #[test]
    fn timeout_stops_a_descendant_holding_the_output_pipe() {
        let (_directory, path) = python_script(
            "import os, time\nif os.fork() == 0:\n    time.sleep(10)\n    os._exit(0)\nos._exit(0)",
        );
        let started = Instant::now();
        let output = run_python(&path, Duration::from_secs(1)).unwrap();
        assert!(output.status.success());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn active_timeout_is_reported() {
        let (_directory, path) = python_script("import time\ntime.sleep(10)");
        let error = run_python(&path, Duration::from_millis(100)).unwrap_err();
        assert_eq!(error.code, Code::Timeout);
    }

    #[test]
    fn an_escaped_session_cannot_hold_pipe_join_past_the_deadline() {
        let (_directory, path) = python_script(
            "import os, time\nif os.fork() == 0:\n    os.setsid()\n    time.sleep(1)\n    os._exit(0)\nos._exit(0)",
        );
        let started = Instant::now();
        let error = run_python(&path, Duration::from_secs(2)).unwrap_err();
        assert_eq!(error.code, Code::Timeout);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn materializer_uses_isolated_python_and_fixed_environment() {
        let directory = private_directory();
        let imported = directory.path().join("sitecustomize-loaded");
        fs::write(
            directory.path().join("sitecustomize.py"),
            format!(
                "from pathlib import Path\nPath({:?}).write_text('loaded')\n",
                imported.display().to_string()
            ),
        )
        .unwrap();
        let script = directory.path().join("materializer");
        fs::write(
            &script,
            "import os\nassert os.environ['PATH'] == '/usr/bin:/bin'\nassert 'PYTHONPATH' not in os.environ\nassert 'PYTHONHOME' not in os.environ\n",
        )
        .unwrap();
        let output = run_python(&script, Duration::from_secs(1)).unwrap();
        assert!(output.status.success());
        assert!(!imported.exists());

        let sandbox = MaterializerSandbox {
            python: Python {
                executable: "/xcode/python3.9".into(),
                framework: "/xcode/Python3.framework".into(),
                developer: "/xcode".into(),
                app: "/xcode/Python.app/Python".into(),
            },
            definitions: vec!["CLIENT=/private/client.pub".into()],
        };
        let command = materializer_command(&sandbox, &script, &[], directory.path());
        assert_eq!(command.get_program(), SANDBOX_EXEC);
        let arguments: Vec<_> = command.get_args().collect();
        assert_eq!(arguments[0], "-D");
        assert_eq!(arguments[1], "CLIENT=/private/client.pub");
        assert_eq!(arguments[2], "-p");
        assert_eq!(arguments[3], SANDBOX_PROFILE);
        assert_eq!(arguments[4], "/xcode/python3.9");
        assert_eq!(arguments[5], "-I");
        assert_eq!(arguments[6], "-B");
        assert_eq!(arguments[7], script.as_os_str());
        let environment: std::collections::BTreeMap<_, _> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.unwrap().to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert_eq!(
            environment,
            std::collections::BTreeMap::from([
                ("LANG".into(), "C".into()),
                ("LC_ALL".into(), "C".into()),
                ("PATH".into(), "/usr/bin:/bin".into()),
            ])
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn seatbelt_exposes_only_materializer_inputs_and_denies_network() {
        let directory = private_directory();
        let keys = directory.path().join("keys");
        let sources = directory.path().join("sources");
        let native = directory.path().join("native");
        for path in [&keys, &sources, &native] {
            fs::create_dir(path).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let client_private = keys.join("client_ed25519");
        let host_private = keys.join("native_host_ed25519");
        for (path, comment) in [
            (&client_private, "orchard-p105-client-012345"),
            (&host_private, "orchard-p105-host-012345"),
        ] {
            let status = Command::new(SSH_KEYGEN)
                .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
                .arg(path)
                .status()
                .unwrap();
            assert!(status.success());
        }
        let client_public = client_private.with_extension("pub");
        let host_public = host_private.with_extension("pub");
        let tcp_listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let tcp_port = tcp_listener.local_addr().unwrap().port();
        let socket_path = keys.join("denied.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
        let mut source_paths = Vec::new();
        for index in 0..7 {
            let path = sources.join(format!("source-{index}"));
            fs::write(&path, format!("source-{index}")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            source_paths.push(path);
        }
        let output = native.join("sandbox-output");
        let script = native.join("probe.py");
        let source_literals = source_paths
            .iter()
            .map(|path| format!("{:?}", path.to_string_lossy()))
            .collect::<Vec<_>>()
            .join(",");
        fs::write(
            &script,
            format!(
                r#"import os, pathlib, socket, subprocess
for path in [{source_literals}, {client_public:?}, {host_private:?}]:
    pathlib.Path(path).read_bytes()
subprocess.run(["/usr/bin/ssh-keygen", "-y", "-f", {host_private:?}], check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
for denied in ({client_private:?}, {host_public:?}):
    try:
        pathlib.Path(denied).read_bytes()
    except PermissionError:
        pass
    else:
        raise RuntimeError("client private key was readable")
try:
    os.listdir({keys:?})
except PermissionError:
    pass
else:
    raise RuntimeError("key directory was listable")
try:
    internet = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    internet.connect(("127.0.0.1", {tcp_port}))
except PermissionError:
    pass
else:
    raise RuntimeError("internet socket connection was available")
try:
    unix = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    unix.connect({socket_path:?})
except PermissionError:
    pass
else:
    raise RuntimeError("Unix socket connection was available")
try:
    subprocess.run(["/bin/echo", "forbidden"], check=True)
except PermissionError:
    pass
else:
    raise RuntimeError("unlisted executable ran")
pathlib.Path({output:?}).write_bytes(b"ready\n")
"#,
                client_public = client_public.to_string_lossy(),
                host_private = host_private.to_string_lossy(),
                client_private = client_private.to_string_lossy(),
                host_public = host_public.to_string_lossy(),
                tcp_port = tcp_port,
                socket_path = socket_path.to_string_lossy(),
                keys = keys.to_string_lossy(),
                output = output.to_string_lossy(),
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let sandbox = MaterializerSandbox::from_paths(
            discover_python().unwrap(),
            &native,
            &client_public,
            &host_private,
            source_paths.iter().map(PathBuf::as_path),
        )
        .unwrap();
        let completed =
            run_process(&sandbox, &script, &[], &native, Duration::from_secs(10)).unwrap();
        assert!(
            completed.status.success(),
            "sandbox probe failed: {}",
            String::from_utf8_lossy(&completed.stderr)
        );
        assert!(completed.stdout.is_empty());
        assert_eq!(fs::read(output).unwrap(), b"ready\n");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn python_discovery_accepts_only_the_canonical_developer_roots() {
        assert!(qualified_developer(Path::new(
            "/Applications/Xcode.app/Contents/Developer"
        )));
        assert!(qualified_developer(Path::new(
            "/Library/Developer/CommandLineTools"
        )));
        assert!(!qualified_developer(Path::new(
            "/Users/example/Applications/Xcode.app/Contents/Developer"
        )));
        assert!(!qualified_developer(Path::new(
            "/Applications/Xcode.app/Developer"
        )));
    }
}
