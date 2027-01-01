//! usbmux without the usbmuxd daemon: orchard talks to a device running
//! iOS over USB itself, on Linux computers where usbmuxd is not installed.
//! Nothing to install, no root, no service.
//!
//! Written from the behaviour of libimobiledevice's usbmuxd (device.c,
//! usb.c, client.c) and what devices expect, not from its code:
//! - [`usb`]: finds devices running iOS, picks the configuration with the
//!   usbmux interface and opens its bulk pipes (nusb);
//! - [`wire`] and [`conn`]: the mux packets and the TCP-like connections
//!   in them, without I/O;
//! - [`mux`]: a device's session, connections as streams;
//! - [`server`]: a usbmuxd of orchard's own on a private socket;
//! - [`store`]: pair records and the SystemBUID in the user's own files.
//!
//! The server runs as a process of its own (`orchard usbmuxd`, [`run`]),
//! started detached by the first orchard process that needs it
//! ([`ensure`]): no orchard process's end takes other processes'
//! connections with it. One server at a time: it holds a lock for its
//! whole life. Its socket is in a directory only the user can enter, and
//! both ends check the other is the same user.
pub mod conn;
pub mod mux;
pub mod server;
pub mod store;
pub mod usb;
pub mod wire;

use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The argument that makes an orchard program the server ([`run`]).
pub const COMMAND: &str = "usbmuxd";
/// The server ends after this long with no client and no device.
pub const IDLE: Duration = Duration::from_secs(60);

fn uid() -> u32 {
    unsafe { libc::getuid() }
}

/// `base/name`, made only the user's (0700) where it isn't there; refused
/// if it is there and isn't a directory of the user's that only they can
/// enter (a link, another owner, a wider mode).
fn private_dir(base: &Path, name: &str) -> io::Result<PathBuf> {
    let dir = base.join(name);
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let meta = std::fs::symlink_metadata(&dir)?;
    if !meta.file_type().is_dir() || meta.uid() != uid() || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{} is not this user's private directory", dir.display())));
    }
    Ok(dir)
}

/// The private directory: `$XDG_RUNTIME_DIR/orchard`, else
/// `orchard-<uid>` in the temporary directory.
pub fn dir() -> io::Result<PathBuf> {
    match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_absolute() && d.is_dir()) {
        Some(runtime) => private_dir(&runtime, "orchard"),
        None => private_dir(&std::env::temp_dir(), &format!("orchard-{}", uid())),
    }
}

/// The server's socket.
pub fn socket_path() -> io::Result<PathBuf> {
    Ok(dir()?.join("usbmuxd"))
}

/// The user id of the process at the other end of `stream`.
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    #[cfg(target_os = "linux")]
    {
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let r = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &mut len) };
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(cred.uid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (mut euid, mut egid) = (0, 0);
        if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut euid, &mut egid) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(euid)
    }
}

/// `stream`, if the other end is the user `expected`.
fn checked(stream: UnixStream, expected: u32) -> io::Result<UnixStream> {
    match peer_uid(&stream)? {
        u if u == expected => Ok(stream),
        u => Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("orchard's usbmux socket is served by user {u}, not this one"))),
    }
}

/// A connection to the server, if it runs (and is this user's).
pub fn connect() -> io::Result<UnixStream> {
    checked(UnixStream::connect(socket_path()?)?, uid())
}

/// Whether the server answers.
pub fn answers() -> bool {
    connect().is_ok()
}

/// The server, started where it doesn't answer: `program usbmuxd`, in a
/// session of its own (setsid), its output appended to `log`. Waits up to
/// `wait` for it to answer.
pub fn ensure(program: &Path, log: Option<&Path>, wait: Duration) -> io::Result<PathBuf> {
    if answers() {
        return socket_path();
    }
    spawn(program, log)?;
    let deadline = Instant::now() + wait;
    loop {
        if answers() {
            return socket_path();
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "orchard's own usbmux didn't start"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn spawn(program: &Path, log: Option<&Path>) -> io::Result<()> {
    let mut command = Command::new(program);
    command.arg(COMMAND).stdin(Stdio::null());
    match log.and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok()) {
        Some(file) => command.stdout(file.try_clone()?).stderr(file),
        None => command.stdout(Stdio::null()).stderr(Stdio::null()),
    };
    // Its own session: no terminal's hangup or Ctrl-C reaches it.
    unsafe {
        command.pre_exec(|| if libc::setsid() == -1 { Err(io::Error::last_os_error()) } else { Ok(()) });
    }
    let mut child = command.spawn()?;
    // Reaped when it ends, while this process lives.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// The lock that only one server holds, for its whole life; None while
/// another one holds it.
fn lock(path: &Path) -> io::Result<Option<std::fs::File>> {
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    match io::Error::last_os_error() {
        e if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
        e => Err(e),
    }
}

/// Binds `path` under the lock: a socket left there is a server's that
/// ended (the lock says no other runs); anything else stays.
fn bind(path: &Path) -> io::Result<UnixListener> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if !meta.file_type().is_socket() || meta.uid() != uid() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} is in the way", path.display())));
        }
        std::fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// The server's life (`orchard usbmuxd`): unless another one runs, serves
/// the devices running iOS on USB until nobody needs it for [`IDLE`] or
/// `system_answers` (the system's usbmuxd took over).
pub fn run(system_answers: impl Fn() -> bool + Send + 'static) -> io::Result<()> {
    let dir = dir()?;
    let Some(_held) = lock(&dir.join("usbmuxd.lock"))? else {
        eprintln!("usbmuxd: another orchard usbmux serves already");
        return Ok(());
    };
    if system_answers() {
        eprintln!("usbmuxd: the system's usbmuxd answers; not starting");
        return Ok(());
    }
    let path = dir.join("usbmuxd");
    let listener = bind(&path)?;
    let store = store::Store::new(store::default_dir().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home directory for the pair records"))?);
    eprintln!("usbmuxd: orchard's own usbmux serves at {}", path.display());
    let server = server::Server::new(Box::new(server::UsbBus), store);
    let ended = server.serve(listener, server::Options { uid: uid(), idle: IDLE, stop: Box::new(system_answers) });
    let _ = std::fs::remove_file(&path);
    match &ended {
        Ok(server::Ended::Idle) => eprintln!("usbmuxd: no client and no device for {} s; ending", IDLE.as_secs()),
        Ok(server::Ended::Stopped) => eprintln!("usbmuxd: the system's usbmuxd answers; the devices are its now"),
        Err(e) => eprintln!("usbmuxd: {e}"),
    }
    ended.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_directory_is_the_users_alone() {
        let base = tempfile::tempdir().unwrap();
        let dir = private_dir(base.path(), "orchard").unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(private_dir(base.path(), "orchard").unwrap(), dir, "again: the same");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(private_dir(base.path(), "orchard").unwrap_err().kind(), io::ErrorKind::PermissionDenied, "others may enter");
        std::os::unix::fs::symlink(base.path(), base.path().join("link")).unwrap();
        assert!(private_dir(base.path(), "link").is_err(), "a link");
        std::fs::write(base.path().join("file"), "").unwrap();
        assert!(private_dir(base.path(), "file").is_err());
    }

    #[test]
    fn both_ends_know_each_others_user() {
        let (a, b) = UnixStream::pair().unwrap();
        assert_eq!(peer_uid(&a).unwrap(), uid());
        assert!(checked(a, uid()).is_ok());
        assert_eq!(checked(b, uid() + 1).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    /// Held while a test of this binary starts a process, and while one
    /// lets go of the lock: a child forked in between has a copy of the
    /// lock's file (the same open file, so the same flock) until its exec
    /// closes it, and the lock would stay held. `spawn` returns once the
    /// child has exec'd (std reports a failed exec through a pipe).
    static FORKS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn one_server_holds_the_lock() {
        let _no_fork = FORKS.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usbmuxd.lock");
        let first = lock(&path).unwrap();
        assert!(first.is_some());
        assert!(lock(&path).unwrap().is_none(), "held");
        drop(first);
        assert!(lock(&path).unwrap().is_some(), "free again once its server ended");
    }

    #[test]
    fn a_stale_socket_is_replaced_under_the_lock_and_anything_else_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usbmuxd");
        drop(UnixListener::bind(&path).unwrap());
        let listener = bind(&path).unwrap();
        assert!(UnixStream::connect(&path).is_ok());
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        drop(listener);
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(bind(&file).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "x");
    }

    /// A program that stands in for orchard: records its argument and
    /// whether it runs in a session of its own.
    #[test]
    fn the_server_is_started_detached_with_its_command() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("orchard");
        let out = dir.path().join("out");
        // Its session (Linux) or process group (macOS, where setsid makes
        // it the group's leader too) is its own id.
        let body = "if [ -r /proc/$$/stat ]; then s=$(cut -d' ' -f6 /proc/$$/stat); else s=$(ps -o pgid= -p $$ | tr -d ' '); fi";
        std::fs::write(&script, format!("#!/bin/sh\n{body}\necho \"$1 $s $$\" > {}\necho logged >&2\n", out.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let log = dir.path().join("log");
        let no_fork = FORKS.lock().unwrap_or_else(|e| e.into_inner());
        spawn(&script, Some(&log)).unwrap();
        drop(no_fork);
        let started = Instant::now();
        while !std::fs::read_to_string(&log).is_ok_and(|l| l.contains("logged")) && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let said = std::fs::read_to_string(&out).unwrap();
        let fields: Vec<&str> = said.split_whitespace().collect();
        assert_eq!(fields[0], COMMAND);
        assert_eq!(fields[1], fields[2], "a session leader: setsid ran");
    }
}
