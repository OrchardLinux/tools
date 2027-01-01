//! The one place that prints results and errors and picks the exit status.
//!
//! Every command returns a [`Report`]: a struct whose JSON form comes from
//! its type and whose text form is a method on the same value, so both show
//! the same data. JSON conventions: snake_case field names, sizes as byte
//! counts named `size`, lists wrapped in an object under a plural name.
use crate::args::Global;
use orchard_cache::Error;
use serde::Serialize;
use std::io::Write;
use std::process::ExitCode;

pub trait Report: Serialize {
    /// What people see: text, or raw bytes for commands like `fw cat`.
    fn human(&self) -> Vec<u8>;
}

/// A finished report, in both forms.
pub struct Output {
    json: serde_json::Value,
    human: Vec<u8>,
}

impl<R: Report> From<R> for Output {
    fn from(report: R) -> Output {
        // Serializing plain data structs cannot fail.
        Output {
            json: serde_json::to_value(&report).expect("report serializes"),
            human: report.human(),
        }
    }
}

/// Writes a diagnostic even when the reader may have gone away.
pub(crate) fn stderr_line(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

/// Tells people what a long command is doing now. The result still comes
/// once, at the end; with `--json` it is all there is.
pub fn progress(global: &Global, text: &str) {
    if !global.json {
        stderr_line(text);
    }
}

/// The exit status of a command whose end a person has read already, in the
/// steps it went through on the terminal; None: nothing was said yet.
static SAID: std::sync::Mutex<Option<u8>> = std::sync::Mutex::new(None);

/// The error the command returns next is on the terminal already: [`finish`]
/// says nothing of it and exits with `status`.
pub fn already_said(status: u8) {
    *SAID.lock().unwrap_or_else(|e| e.into_inner()) = Some(status);
}

pub fn finish(global: &Global, result: Result<Output, Error>) -> ExitCode {
    match result {
        Ok(out) if global.json => {
            // The result goes to stdout, which the run log does not see.
            orchard_cache::runlog::line("orchard", &format!("Result: {}", out.json));
            orchard_cache::runlog::release_stderr();
            println!("{}", out.json);
            ExitCode::SUCCESS
        }
        Ok(out) => {
            orchard_cache::runlog::line("orchard", &format!("Result: {}", String::from_utf8_lossy(&out.human)));
            orchard_cache::runlog::release_stderr();
            let mut stdout = std::io::stdout().lock();
            match stdout.write_all(&out.human).and_then(|_| stdout.flush()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            }
        }
        Err(e) => {
            if let Some(status) = SAID.lock().unwrap_or_else(|e| e.into_inner()).take().filter(|_| !global.json) {
                orchard_cache::runlog::line("orchard", &format!("error: {e}"));
                return ExitCode::from(status);
            }
            if global.json {
                let _ = writeln!(std::io::stdout(), "{}", serde_json::json!({ "error": e }));
            } else {
                // A closed stderr must not turn the error into a panic: as
                // `ssh`'s ProxyCommand (`orchard net-proxy`), ssh has often
                // closed it by now (tools#194). The exit status still tells.
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(stderr, "error: {e}");
                if let Some(log) = orchard_cache::runlog::path() {
                    let _ = writeln!(stderr, "log: {}", log.display());
                }
            }
            orchard_cache::runlog::release_stderr();
            // Ctrl-C ended it: the status a shell gives an interrupted command.
            match orchard_build::was_interrupted() {
                true => ExitCode::from(130),
                false => ExitCode::from(e.code.exit_status()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_cache::Code;
    use std::io::ErrorKind;
    use std::process::Command;

    #[test]
    fn timeout_with_broken_stderr() {
        const CHILD: &str = "ORCHARD_TEST_BROKEN_STDERR";
        if std::env::var_os(CHILD).is_some() {
            let err = std::io::stderr().write_all(b"probe\n").unwrap_err();
            assert_eq!(err.kind(), ErrorKind::BrokenPipe);
            let global = Global { json: false, data: None, cache: None, device: Default::default() };
            progress(&global, "Connecting to the device");
            let timeout = Error::new(Code::Io, "172.16.42.1:22 through lo: timed out");
            assert_eq!(finish(&global, Err(timeout)), ExitCode::from(Code::Io.exit_status()));
            return;
        }

        // Redirect only the child and bypass the test harness's output capture.
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "output::tests::timeout_with_broken_stderr", "--nocapture"])
            .env(CHILD, "1")
            .stderr(writer)
            .output()
            .unwrap();
        let report = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success() && report.contains("1 passed"), "{}: {report}", child.status);
    }
}
