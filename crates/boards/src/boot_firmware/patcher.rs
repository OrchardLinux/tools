//! Runs a bundled upstream iBoot patcher on one image.
//!
//! The patchers are third-party C programs (see `vendor/`). They are compiled
//! and embedded at build time, then run as a child process per image: writing
//! the binary to a private temp directory, feeding it the image, and reading
//! the result back.
use orchard_cache::{Code, Context, Error, Result};
use std::{
    fs,
    io::Read,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub enum Patcher {
    /// hBootPatcher, for 64-bit iBoot, which comes as IMG4.
    Arm64,
    /// iBoot32Patcher, for 32-bit iBoot, which comes as IMG3.
    Arm32,
}

const KERNEL_LOAD_MARKER: &[u8] = b"__PAGEZERO";

fn arm32_has_kernel_load(data: &[u8]) -> bool {
    data.windows(KERNEL_LOAD_MARKER.len())
        .any(|window| window == KERNEL_LOAD_MARKER)
}

impl Patcher {
    fn executable(&self) -> &'static [u8] {
        match self {
            Self::Arm64 => include_bytes!(concat!(env!("OUT_DIR"), "/hbootpatcher")),
            Self::Arm32 => include_bytes!(concat!(env!("OUT_DIR"), "/iboot32patcher")),
        }
    }

    /// The SHA-256 of the bundled program: what it makes of an image can
    /// change whenever the program does.
    pub fn sha256(&self) -> String {
        orchard_cache::store::sha256(self.executable())
    }

    pub fn patch(&self, data: &[u8], bootargs: &str) -> Result<Vec<u8>> {
        if data.len() < 0x4000 {
            return Err(Error::new(Code::Format, "iBoot image is too small"));
        }
        let executable = self.executable();
        // The APTicket (`--ticket`) bypass is an extra patch on top of the
        // essential signature (RSA) patch that lets a stage load the unsigned
        // m1n1. Its finder is a generic heuristic that does not fit every
        // iBoot build: on the iPad 4's iBEC (iBoot-3406.60.10, shared by all
        // three models) it cannot locate/bound the ticket-check path. The RSA
        // patch is applied regardless, so when the ticket patch is the only
        // thing that fails, fall back to patching without it instead of
        // failing the whole stage; the stage still boots where it does not
        // need the extra bypass (the iPad 4, booted on the identical iBEC).
        let wants_ticket = matches!(self, Self::Arm32) && arm32_has_kernel_load(data);

        let run_once = |ticket: bool| -> Result<Outcome> {
            let dir = tempfile::tempdir()?;
            let tool = dir.path().join("patcher");
            let input = dir.path().join("input");
            let output = dir.path().join("output");
            fs::write(&tool, executable)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&tool, fs::Permissions::from_mode(0o700))?;
            }
            // Written by a quarantined Orchard app, it would carry the flag and
            // Gatekeeper would refuse it: it is our own program.
            orchard_cache::quarantine::clear(&tool)?;
            fs::write(&input, data)?;
            let log = fs::File::create(dir.path().join("log"))?;
            let mut command = Command::new(&tool);
            match self {
                Self::Arm64 => {
                    command.arg("-airs").arg(&input).arg(&output);
                }
                Self::Arm32 => {
                    command.arg(&input).arg(&output);
                    if ticket {
                        command.arg("--ticket");
                    }
                    command.arg("-b").arg(bootargs);
                }
            }
            let mut child = command
                .stdin(Stdio::null())
                .stdout(log.try_clone()?)
                .stderr(log)
                .spawn()?;
            let deadline = Instant::now() + Duration::from_secs(30);
            let status = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(10))
                    }
                    result => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(match result {
                            Err(e) => e.into(),
                            _ => Error::new(Code::Timeout, "iBoot patcher exceeded 30 seconds"),
                        });
                    }
                }
            };
            let mut log_text = String::new();
            fs::File::open(dir.path().join("log"))?
                .take(4096)
                .read_to_string(&mut log_text)?;
            let log_text = log_text.split_whitespace().collect::<Vec<_>>().join(" ");
            if !status.success() {
                let mut message = format!("iBoot patcher exited with {status}");
                if !log_text.is_empty() {
                    message.push_str(": ");
                    message.push_str(&log_text);
                }
                return Ok(Err(message));
            }
            let mut bytes = Vec::new();
            fs::File::open(&output)
                .context("iBoot patcher output")?
                .take(data.len() as u64 + 1)
                .read_to_end(&mut bytes)?;
            Ok(Ok(bytes))
        };

        let bytes = match with_ticket_fallback(wants_ticket, run_once)? {
            Ok(bytes) => bytes,
            Err(message) => {
                return Err(Error::new(Code::Format, message)
                    .hint("the image may be from a different iBoot build than the data expects"));
            }
        };
        if bytes.len() != data.len() {
            return Err(Error::new(Code::Format, "iBoot patcher changed image size"));
        }
        Ok(bytes)
    }
}

/// What the patcher made of an image, or why it refused (its log).
type Outcome = std::result::Result<Vec<u8>, String>;

/// Runs the patcher with the APTicket bypass where the stage `wants_ticket`,
/// and once more without it when only the ticket-check could not be patched.
/// The fallback goes into the run log, which the installer's and launcher's
/// Details show, as the other library steps' notes do.
fn with_ticket_fallback(
    wants_ticket: bool,
    mut run: impl FnMut(bool) -> Result<Outcome>,
) -> Result<Outcome> {
    let outcome = run(wants_ticket)?;
    if !(wants_ticket && matches!(&outcome, Err(message) if message.contains("patch_ticket_check")))
    {
        return Ok(outcome);
    }
    orchard_cache::runlog::line(
        "iboot32patcher",
        "this iBoot build's ticket-check could not be patched; \
         sending the iBEC with the signature patch but without the APTicket bypass",
    );
    run(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A patcher that refuses the ticket bypass as iBoot32Patcher does on the
    /// iPad 4's iBEC, and patches without it.
    fn refuses_ticket(calls: &mut Vec<bool>) -> impl FnMut(bool) -> Result<Outcome> + '_ {
        move |ticket| {
            calls.push(ticket);
            Ok(match ticket {
                true => Err("iBoot patcher exited with exit status: 255: patch_ticket_check: unable to find".into()),
                false => Ok(b"patched".to_vec()),
            })
        }
    }

    #[test]
    fn a_refused_ticket_patch_is_retried_without_it_and_logged() {
        let dir = tempfile::tempdir().unwrap();
        let log = orchard_cache::runlog::start_at(&dir.path().join("run.log"), "test").unwrap();
        let mut calls = Vec::new();
        let outcome = with_ticket_fallback(true, refuses_ticket(&mut calls)).unwrap();
        assert_eq!(outcome, Ok(b"patched".to_vec()));
        assert_eq!(calls, [true, false]);
        let text = fs::read_to_string(log).unwrap();
        assert!(
            text.contains("[iboot32patcher] this iBoot build's ticket-check could not be patched"),
            "{text}"
        );
    }

    #[test]
    fn other_refusals_and_stages_without_the_ticket_are_not_retried() {
        let mut calls = Vec::new();
        let other = |ticket: bool| -> Result<Outcome> {
            calls.push(ticket);
            Ok(Err(
                "iBoot patcher exited with exit status: 255: patch_rsa_check: unable to find"
                    .into(),
            ))
        };
        assert!(with_ticket_fallback(true, other).unwrap().is_err());
        assert_eq!(calls, [true]);

        let mut calls = Vec::new();
        assert!(with_ticket_fallback(false, refuses_ticket(&mut calls))
            .unwrap()
            .is_ok());
        assert_eq!(calls, [false]);
    }

    #[test]
    fn ticket_patch_is_only_selected_for_a_kernel_loading_stage() {
        assert!(!arm32_has_kernel_load(b"iBSS without a kernel loader"));
        assert!(arm32_has_kernel_load(b"prefix__PAGEZEROsuffix"));
    }
}
