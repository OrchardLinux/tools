//! Handing open files to the commands a session runs.
//!
//! A child process inherits an open file as a numbered descriptor, and the
//! number travels in an environment variable. What the file gives its
//! holders (a lock, or content no other user can reach) is then shared by
//! the whole session and gone with its last process.
use crate::Result;
#[cfg(not(unix))]
use crate::{Code, Error};
use std::fs::{File, Metadata};
use std::process::Command;

/// Lets `command` inherit `file` and tells it the descriptor in `var`.
///
/// Only that command inherits it: the descriptor stays closed-on-exec here
/// and is opened up in the child alone, after it is forked. Cleared here,
/// any other program this process started meanwhile, from any thread,
/// would inherit it too, and with it a device's lock for as long as it ran.
pub fn pass(file: &File, command: &mut Command, var: &str) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        let fd = file.as_raw_fd();
        // SAFETY: runs in the child between fork and exec, and calls only
        // fcntl, which is async-signal-safe. `fd` is open there, since the
        // child gets a copy of every descriptor this process has.
        unsafe {
            command.pre_exec(move || match libc::fcntl(fd, libc::F_SETFD, 0) {
                0 => Ok(()),
                _ => Err(std::io::Error::last_os_error()),
            });
        }
        command.env(var, fd.to_string());
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = (file, command, var);
        Err(Error::new(
            Code::Unsupported,
            "sessions for scripts need macOS or Linux",
        ))
    }
}

/// The file a surrounding session left open for us under the descriptor
/// named in `var`, if `is_it` recognises it.
pub fn take(var: &str, is_it: impl FnOnce(&Metadata) -> bool) -> Option<File> {
    let fd = std::env::var(var).ok()?.parse().ok()?;
    adopt(fd, is_it)
}

#[cfg(unix)]
pub fn adopt(fd: i32, is_it: impl FnOnce(&Metadata) -> bool) -> Option<File> {
    use std::mem::ManuallyDrop;
    use std::os::fd::FromRawFd;
    // SAFETY: the number comes from the environment, so it may be any
    // descriptor of ours or none. It is only looked at and duplicated, and
    // never closed: `ManuallyDrop` keeps it open for our own child processes.
    let original = ManuallyDrop::new(unsafe { File::from_raw_fd(fd) });
    if !is_it(&original.metadata().ok()?) {
        return None;
    }
    // The duplicate shares the open file: its lock, and its content.
    original.try_clone().ok()
}

#[cfg(not(unix))]
pub fn adopt(_fd: i32, _is_it: impl FnOnce(&Metadata) -> bool) -> Option<File> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsRawFd;

    /// What `sh` reads from the descriptor named in `TEST_FD`, if it can
    /// (through /dev/fd: dash redirects only single-digit descriptors).
    fn read_in(command: &mut Command) -> String {
        let output = command.arg("-c").arg(r#"cat "/dev/fd/$TEST_FD" 2>/dev/null"#).output().unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    #[test]
    fn only_the_command_given_inherits_the_file() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"shared").unwrap();
        let fd = file.as_raw_fd();
        let mut given = Command::new("sh");
        pass(&file, &mut given, "TEST_FD").unwrap();
        // Here it stays closed on exec, so no other program gets it.
        // SAFETY: only reads the flags of a descriptor this test owns.
        assert_eq!(unsafe { libc::fcntl(fd, libc::F_GETFD) } & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
        let mut other = Command::new("sh");
        other.env("TEST_FD", fd.to_string());
        assert_eq!(read_in(&mut other), "");
        // The command it was given to reads it, from where it was written to.
        use std::io::Seek;
        (&file).seek(std::io::SeekFrom::Start(0)).unwrap();
        assert_eq!(read_in(&mut given), "shared");
    }
}
