//! A tool run in a pseudo-terminal of orchard's own, so it writes each line
//! at once and can be followed while it runs, as in a terminal window.
//!
//! The tool is orchard's own child, in a session and process group of its
//! own, and nothing it started outlives it: when it ends, is stopped, or
//! the run that started it goes away, the whole group is killed. On Linux
//! the kernel also kills it when orchard's thread that waits for it dies,
//! a crash or a forced quit included. A checkra1n left running from an
//! earlier run takes every DFU device that shows up
//! ([`crate::leftovers`] finds those).
//!
//! This replaces `script`, which Fedora 42 and later no longer install by
//! default, and which on its own ended neither on orchard's quit nor took
//! the tool along when it was stopped.
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ExitStatus, Stdio};
use std::sync::Mutex;
use std::time::Duration;

/// The process groups of the tools running now, by their leader's pid.
static RUNNING: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// A tool to run in a pseudo-terminal; set its environment and the like
/// through the command it derefs to, then [`Terminal::spawn`] it.
pub(crate) struct Terminal {
    command: std::process::Command,
}

/// `program` with `args`, to be run in a pseudo-terminal.
pub(crate) fn command(program: &Path, args: &[impl AsRef<OsStr>]) -> Terminal {
    let mut command = std::process::Command::new(program);
    command.args(args);
    Terminal { command }
}

impl std::ops::Deref for Terminal {
    type Target = std::process::Command;
    fn deref(&self) -> &Self::Target {
        &self.command
    }
}

impl std::ops::DerefMut for Terminal {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.command
    }
}

/// What the tool reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Input {
    /// Nothing: the first read ends its input, so a question it asks is
    /// answered with the end of input at once.
    None,
    /// What [`Tool::answer`] writes.
    Answers,
}

impl Terminal {
    /// Starts the tool; what it writes, on either output, goes to `log`.
    pub(crate) fn spawn(mut self, log: File, input: Input) -> std::io::Result<Tool> {
        let (master, slave) = open_pty()?;
        let stdio = || slave.try_clone().map(Stdio::from);
        self.command.stdin(stdio()?).stdout(stdio()?).stderr(stdio()?);
        #[cfg(target_os = "linux")]
        let parent = std::process::id() as libc::pid_t;
        // SAFETY: only async-signal-safe system calls, on the child's own
        // descriptors and process.
        unsafe {
            self.command.pre_exec(move || {
                // A session of its own, with the terminal as its controlling
                // terminal, as a tool run in a terminal window has; its
                // process group is the one orchard kills.
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                #[allow(clippy::useless_conversion)]
                libc::ioctl(0, libc::TIOCSCTTY.into(), 0);
                #[cfg(target_os = "linux")]
                {
                    // Killed with orchard's waiting thread; if that went
                    // already, now.
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                    if libc::getppid() != parent {
                        libc::_exit(1);
                    }
                }
                Ok(())
            });
        }
        let child = self.command.spawn();
        // The child has its copies: the terminal ends for the reader once
        // the tool and everything it started are gone.
        drop(self.command);
        drop(slave);
        let child = child?;
        let pid = child.id() as i32;
        RUNNING.lock().expect("running tools").push(pid);
        let mut writer = File::from(master.try_clone()?);
        if input == Input::None {
            // As a terminal's Ctrl-D on an empty line: the tool's next read
            // returns the end of its input.
            writer.write_all(&[4])?;
        }
        let (done_tx, done) = std::sync::mpsc::channel();
        let reader = File::from(master);
        std::thread::spawn(move || {
            copy(reader, log);
            let _ = done_tx.send(());
        });
        Ok(Tool { child, pid, input: (input == Input::Answers).then_some(writer), done, ended: None })
    }
}

/// A pseudo-terminal: the side orchard reads and writes, and the side the
/// tool gets. Neither is inherited by any other program orchard starts.
fn open_pty() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let (mut master, mut slave) = (-1, -1);
    // Wide, so lines are not broken where a terminal window would.
    let size = libc::winsize { ws_row: 50, ws_col: 200, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: openpty writes two descriptors it opened into the integers
    // given; the name is not asked for and the terminal settings are left.
    let made = unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &size as *const _ as *mut _) };
    if made != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: both descriptors were just opened and belong to nobody else.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    for fd in [&master, &slave] {
        // SAFETY: setting a flag on a descriptor this function owns.
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    // No echo: what orchard writes (an answer, the end of input) is not
    // the tool's output.
    // SAFETY: an all-zero termios is a valid value for tcgetattr to fill.
    let mut settings: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: reading and writing the settings of a terminal this owns.
    unsafe {
        if libc::tcgetattr(slave.as_raw_fd(), &mut settings) == 0 {
            settings.c_lflag &= !(libc::ECHO | libc::ECHONL);
            libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &settings);
        }
    }
    Ok((master, slave))
}

/// Copies what the tool writes into `log` until the terminal ends: on
/// Linux reading it then fails (EIO), on macOS it reads nothing.
fn copy(mut from: File, mut to: File) {
    let mut buf = [0u8; 8192];
    loop {
        match from.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => {
                if to.write_all(&buf[..n]).is_err() {
                    return;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// A tool running in its pseudo-terminal. Dropped, it is stopped.
pub(crate) struct Tool {
    child: Child,
    pid: i32,
    input: Option<File>,
    done: std::sync::mpsc::Receiver<()>,
    ended: Option<ExitStatus>,
}

impl Tool {
    /// Its end, when it has ended: everything it started is then stopped
    /// too, and its output is in the log.
    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        if self.ended.is_some() {
            return Ok(self.ended);
        }
        if !exited(self.pid)? {
            return Ok(None);
        }
        // Not reaped yet, so the group's number is still its own.
        kill_group(self.pid);
        let status = self.child.wait()?;
        self.finished(status);
        Ok(Some(status))
    }

    /// Stops it and everything it started, and waits for that.
    pub(crate) fn stop(&mut self) {
        if self.ended.is_some() {
            return;
        }
        kill_group(self.pid);
        if let Ok(status) = self.child.wait() {
            self.finished(status);
        }
    }

    /// Writes `line` to its input, as typed with Return.
    pub(crate) fn answer(&mut self, line: &str) -> std::io::Result<()> {
        let input = self.input.as_mut().ok_or_else(|| std::io::Error::other("the tool takes no input"))?;
        input.write_all(format!("{line}\n").as_bytes())?;
        input.flush()
    }

    fn finished(&mut self, status: ExitStatus) {
        self.ended = Some(status);
        RUNNING.lock().expect("running tools").retain(|p| *p != self.pid);
        self.input = None;
        // Its last output into the log; a program that left the group and
        // still holds the terminal is not waited for.
        let _ = self.done.recv_timeout(Duration::from_secs(2));
    }
}

impl Drop for Tool {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Stops every tool running now, with all they started: for orchard's quit.
pub fn stop_all() {
    for pid in RUNNING.lock().expect("running tools").drain(..) {
        kill_group(pid);
    }
}

/// Whether the child `pid` has ended, without reaping it.
fn exited(pid: i32) -> std::io::Result<bool> {
    // SAFETY: an all-zero siginfo_t is a valid value for waitid to fill.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: waitid on our own child, writing into `info`.
    let r = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
    if r < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: waitid filled `info`; si_pid stays 0 while it runs.
    Ok(unsafe { info.si_pid() } != 0)
}

fn kill_group(pid: i32) {
    // SAFETY: a signal to the process group the tool leads.
    unsafe { libc::killpg(pid, libc::SIGKILL) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn sh(script: &str) -> Terminal {
        command(Path::new("/bin/sh"), &["-c", script])
    }

    fn log() -> (tempfile::NamedTempFile, File) {
        let file = tempfile::NamedTempFile::new().unwrap();
        let handle = file.reopen().unwrap();
        (file, handle)
    }

    fn wait(tool: &mut Tool) -> ExitStatus {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = tool.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < until, "the tool did not end");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    fn gone_soon(pid: i32) -> bool {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            if !alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn the_output_goes_to_the_log_from_a_terminal() {
        let (file, handle) = log();
        let mut tool = sh("[ -t 1 ] && echo on a terminal; echo to stderr >&2").spawn(handle, Input::None).unwrap();
        assert!(wait(&mut tool).success());
        let text = std::fs::read_to_string(file.path()).unwrap();
        assert!(text.contains("on a terminal"), "{text:?}");
        assert!(text.contains("to stderr"), "{text:?}");
    }

    #[test]
    fn without_input_a_question_reads_the_end_of_input() {
        let (file, handle) = log();
        let mut tool = sh("if read answer; then echo answered; else echo no input; fi").spawn(handle, Input::None).unwrap();
        wait(&mut tool);
        let text = std::fs::read_to_string(file.path()).unwrap();
        assert!(text.contains("no input"), "{text:?}");
    }

    #[test]
    fn an_answer_reaches_the_question() {
        let (file, handle) = log();
        let mut tool = sh("read answer; echo got $answer").spawn(handle, Input::Answers).unwrap();
        tool.answer("yes").unwrap();
        wait(&mut tool);
        let text = std::fs::read_to_string(file.path()).unwrap();
        assert!(text.contains("got yes"), "{text:?}");
    }

    #[test]
    fn stopping_it_stops_what_it_started() {
        let pidfile = tempfile::NamedTempFile::new().unwrap();
        let (_file, handle) = log();
        let script = format!("sleep 60 & echo $! > {}; wait", pidfile.path().display());
        let mut tool = sh(&script).spawn(handle, Input::None).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        let started = loop {
            if let Ok(pid) = std::fs::read_to_string(pidfile.path()).unwrap_or_default().trim().parse::<i32>() {
                break pid;
            }
            assert!(Instant::now() < until, "the child did not start");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(alive(started));
        tool.stop();
        assert!(gone_soon(started), "what the tool started outlived it");
    }

    #[test]
    fn its_end_stops_what_it_left_behind() {
        let pidfile = tempfile::NamedTempFile::new().unwrap();
        let (_file, handle) = log();
        // Ends at once, leaving a program behind in its group.
        let script = format!("sleep 60 > /dev/null 2>&1 & echo $! > {}", pidfile.path().display());
        let mut tool = sh(&script).spawn(handle, Input::None).unwrap();
        wait(&mut tool);
        let left: i32 = std::fs::read_to_string(pidfile.path()).unwrap().trim().parse().unwrap();
        assert!(gone_soon(left), "what the tool left behind outlived it");
    }

    #[test]
    fn dropping_it_stops_it() {
        let (_file, handle) = log();
        let tool = sh("sleep 60").spawn(handle, Input::None).unwrap();
        let pid = tool.pid;
        drop(tool);
        assert!(!alive(pid));
    }
}
