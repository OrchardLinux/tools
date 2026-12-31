//! What a workflow needs from the USB host besides the list of devices:
//! opening a device for a protocol.
//!
//! Workflows are written against these traits, so their tests can stand in
//! for the device in the test file and check the order of what is sent.
//! The real host opens the protocol modules of the usb crate.
use crate::gaster::{self, Executable};
use orchard_cache::store::Store;
use orchard_usb::dfu::{Dfu, Pwned, Status};
use orchard_usb::m1n1::Proxy;
use orchard_usb::pongo::{Output, Pongo};
use orchard_usb::recovery::Recovery;
use orchard_usb::{Device, Discovery, Error, Sent};
use std::time::Duration;

#[cfg(unix)]
mod tool;

/// Ends the outside tool that runs now (gaster's worker), if one does: its
/// caller gets "tool stopped". For a run a person watches and stops, and
/// for a start the flow gave up. Whether one ran.
pub fn stop_tool() -> bool {
    #[cfg(unix)]
    return tool::stop();
    #[cfg(not(unix))]
    false
}

/// [`stop_tool`], then waits, for `limit` at most, until the tool and what
/// it started are gone: for a program that quits right after.
pub fn stop_tool_and_wait(limit: Duration) -> bool {
    #[cfg(unix)]
    return tool::stop_and_wait(limit);
    #[cfg(not(unix))]
    {
        let _ = limit;
        false
    }
}

/// One argument of a tool: text passed as it is, or the path of one of the
/// tool's input files, by its place in [`Tool::files`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolArg<'a> {
    Text(&'a str),
    File(usize),
}

/// The worker ends with exit status 3 once the device takes no request any
/// more during an entry: it has left DFU mode.
fn left_dfu(message: &str) -> bool {
    message.ends_with("tool exited with exit status: 3")
}

/// Whether the worker ended because the boot ROM did not run its patch
/// (exit status 4, worker 0.1.6, A7): a new round would crash it, so the
/// worker left the device in DFU mode, where only a new entry starts over.
fn patch_not_run(message: &str) -> bool {
    message.ends_with("tool exited with exit status: 4")
}

/// The step a key operation stopped at (exit statuses 10 to 16, worker
/// 0.1.7): the worker prints nothing there, since its output could hold keys.
fn unwrap_step(message: &str) -> Option<&'static str> {
    Some(match message.rsplit_once("tool exited with exit status: ")?.1 {
        "10" => "it could not be opened over USB",
        "11" => "it is no longer in the state gaster left it in",
        "12" => "it did not take the command",
        "13" => "it did not answer",
        "14" => "its answer was not gaster's",
        "15" => "its AES engine reported an error",
        "16" => "the keys could not be handed over on this computer",
        _ => return None,
    })
}

const ABORT_MAX: &str = "ORCHARD_GASTER_ABORT_MAX";

/// The longest wait before the worker aborts a setup transfer, unless the
/// caller set one. On Linux the default waits of up to 5 ms let most
/// transfers go out whole, and the device leaves DFU mode within seconds;
/// with no wait every transfer stays short and the setup wins.
/// macOS keeps the worker's own round.
///
/// On some Linux computers no byte goes out at all with no wait, and the
/// setup can never win (orchard#236, #412): there the worker raises the
/// wait by itself, a millisecond for every 500 such attempts
/// (`ORCHARD_GASTER_ABORT_RAISE`, worker 0.1.5 and later).
///
/// A timing set by hand is left as set: with any of the worker's four
/// variables in the environment, none of this applies.
fn abort_default(set: bool) -> &'static [(&'static str, &'static str)] {
    match cfg!(target_os = "linux") && !set {
        true => &[(ABORT_MAX, "0"), (ABORT_RAISE, "1")],
        false => &[],
    }
}

const ABORT_RAISE: &str = "ORCHARD_GASTER_ABORT_RAISE";

/// Whether the caller set any of the worker's timing by hand.
fn timing_set() -> bool {
    ["ORCHARD_GASTER_USB_TIMEOUT", "ORCHARD_GASTER_ABORT_MIN", ABORT_MAX, ABORT_RAISE].iter().any(|name| std::env::var_os(name).is_some())
}

/// Refuses to start a program of a start while a demo is on
/// (`orchard_usb::guard`): the tools go against a device on USB.
pub fn refused_in_demo(name: &str) -> orchard_cache::Result<()> {
    match orchard_usb::guard::sealed() {
        true => Err(orchard_cache::Error::new(orchard_cache::Code::Refused, format!("a demo is running: {name} is not started on this computer"))),
        false => Ok(()),
    }
}

/// An outside tool and what it is run with. The entry that uses the tool
/// decides all of it; the host writes the files out and runs the tool.
pub struct Tool<'a> {
    /// The name errors call the tool by.
    pub name: &'a str,
    pub executable: &'a [u8],
    pub args: &'a [ToolArg<'a>],
    pub files: &'a [&'a [u8]],
    /// A directory files can be run from. The tool is staged in a private
    /// directory inside it.
    pub dir: &'a std::path::Path,
}

/// DFU's actions, as the boot ROM and an iBSS in DFU mode take them; see
/// [`Dfu`].
pub trait DfuMode {
    fn status(&mut self, timeout: Duration) -> Result<Status, Error>;
    fn clear_status(&mut self, timeout: Duration) -> Result<(), Error>;
    fn abort(&mut self, timeout: Duration) -> Result<(), Error>;
    fn reset(&mut self) -> Result<(), Error>;
    fn send(&mut self, image: &[u8], timeout: Duration) -> Result<(), Error>;
    /// Starts `image` on a boot ROM an exploit has run on. Such a boot ROM
    /// takes an image in its own way, which differs from [`DfuMode::send`].
    fn start_pwned(
        &mut self,
        payload: Pwned,
        image: &[u8],
        timeout: Duration,
    ) -> Result<Sent, Error>;
}

impl DfuMode for Dfu {
    fn status(&mut self, timeout: Duration) -> Result<Status, Error> {
        Dfu::status(self, timeout)
    }
    fn clear_status(&mut self, timeout: Duration) -> Result<(), Error> {
        Dfu::clear_status(self, timeout)
    }
    fn abort(&mut self, timeout: Duration) -> Result<(), Error> {
        Dfu::abort(self, timeout)
    }
    fn reset(&mut self) -> Result<(), Error> {
        Dfu::reset(self)
    }
    fn send(&mut self, image: &[u8], timeout: Duration) -> Result<(), Error> {
        Dfu::send(self, image, timeout)
    }
    fn start_pwned(
        &mut self,
        payload: Pwned,
        image: &[u8],
        timeout: Duration,
    ) -> Result<Sent, Error> {
        Dfu::start_pwned(self, payload, image, timeout)
    }
}

/// iBoot's actions in recovery mode; see [`Recovery`].
pub trait RecoveryMode {
    fn send(&mut self, image: &[u8], timeout: Duration) -> Result<(), Error>;
    fn command(&mut self, command: &str, timeout: Duration) -> Result<Sent, Error>;
    fn getenv(&mut self, name: &str, timeout: Duration) -> Result<String, Error>;
}

impl RecoveryMode for Recovery {
    fn send(&mut self, image: &[u8], timeout: Duration) -> Result<(), Error> {
        Recovery::send(self, image, timeout)
    }
    fn command(&mut self, command: &str, timeout: Duration) -> Result<Sent, Error> {
        Recovery::command(self, command, timeout)
    }
    fn getenv(&mut self, name: &str, timeout: Duration) -> Result<String, Error> {
        Recovery::getenv(self, name, timeout)
    }
}

/// The Pongo shell's actions; see [`Pongo`].
pub trait PongoShell {
    fn output(&mut self, timeout: Duration) -> Result<Output, Error>;
    fn send(&mut self, image: &[u8], timeout: Duration) -> Result<(), Error>;
    fn command(&mut self, command: &str, timeout: Duration) -> Result<Sent, Error>;
}

impl PongoShell for Pongo {
    fn output(&mut self, timeout: Duration) -> Result<Output, Error> {
        Pongo::output(self, timeout)
    }
    fn send(&mut self, image: &[u8], timeout: Duration) -> Result<(), Error> {
        Pongo::send(self, image, timeout)
    }
    fn command(&mut self, command: &str, timeout: Duration) -> Result<Sent, Error> {
        Pongo::command(self, command, timeout)
    }
}

/// The m1n1 proxy's actions; see [`Proxy`].
pub trait M1n1Proxy {
    fn ping(&mut self, timeout: Duration) -> Result<(), Error>;
    fn call(&mut self, operation: u64, args: &[u64], timeout: Duration) -> Result<u64, Error>;
    fn read(&mut self, address: u64, size: usize, timeout: Duration) -> Result<Vec<u8>, Error>;
    fn write(&mut self, address: u64, data: &[u8], timeout: Duration) -> Result<(), Error>;
    fn take_console(&mut self) -> Vec<u8>;
}

impl M1n1Proxy for Proxy {
    fn ping(&mut self, timeout: Duration) -> Result<(), Error> {
        Proxy::ping(self, timeout)
    }
    fn call(&mut self, operation: u64, args: &[u64], timeout: Duration) -> Result<u64, Error> {
        Proxy::call(self, operation, args, timeout)
    }
    fn read(&mut self, address: u64, size: usize, timeout: Duration) -> Result<Vec<u8>, Error> {
        Proxy::read(self, address, size, timeout)
    }
    fn write(&mut self, address: u64, data: &[u8], timeout: Duration) -> Result<(), Error> {
        Proxy::write(self, address, data, timeout)
    }
    fn take_console(&mut self) -> Vec<u8> {
        Proxy::take_console(self)
    }
}

/// A USB host that lists devices and opens them.
pub trait Connect: Discovery {
    /// Resolve the worker before dispatching any device operations that need it.
    fn gaster_worker(&self, _store: &Store) -> orchard_cache::Result<Executable> {
        Err(orchard_cache::Error::new(
            orchard_cache::Code::Unsupported,
            "this host has no gaster worker",
        ))
    }

    /// The pinned, isolated gaster worker: entry with no bags, otherwise
    /// unwrap-only. `inherit` hands the session lock to the child.
    fn gaster(
        &mut self,
        _device: &Device,
        _bags: Option<&[[u8; 48]]>,
        _worker: &Executable,
        _timeout: Duration,
        _inherit: &dyn Fn(&mut std::process::Command) -> orchard_cache::Result<()>,
    ) -> orchard_cache::Result<Vec<[u8; 48]>> {
        Err(orchard_cache::Error::new(
            orchard_cache::Code::Unsupported,
            "this host has no gaster worker",
        ))
    }

    fn dfu(&mut self, device: &Device) -> Result<Box<dyn DfuMode>, Error>;
    fn recovery(&mut self, device: &Device) -> Result<Box<dyn RecoveryMode>, Error>;
    fn pongo(&mut self, device: &Device) -> Result<Box<dyn PongoShell>, Error>;
    fn m1n1(&mut self, device: &Device) -> Result<Box<dyn M1n1Proxy>, Error>;
}

impl Connect for orchard_usb::Host {
    fn gaster_worker(&self, store: &Store) -> orchard_cache::Result<Executable> {
        gaster::worker(store)
    }

    #[cfg(unix)]
    fn gaster(
        &mut self,
        device: &Device,
        bags: Option<&[[u8; 48]]>,
        worker: &Executable,
        timeout: Duration,
        inherit: &dyn Fn(&mut std::process::Command) -> orchard_cache::Result<()>,
    ) -> orchard_cache::Result<Vec<[u8; 48]>> {
        let identity = &device.identity;
        let (Some(ecid), Some(chip), Some(board)) =
            (&identity.ecid, &identity.chip, &identity.board_id)
        else {
            return Err(orchard_cache::Error::new(
                orchard_cache::Code::InvalidInput,
                "gaster needs ECID, chip and board identity",
            ));
        };
        if bags.is_some_and(|b| b.is_empty() || b.len() > 3) {
            return Err(orchard_cache::Error::new(
                orchard_cache::Code::InvalidInput,
                "expected one to three keybags",
            ));
        }
        let data: Vec<u8> = bags.unwrap_or_default().iter().flatten().copied().collect();
        let seconds = format!("{:x}", timeout.as_secs().saturating_add(1).min(3600));
        let args = [
            ToolArg::Text(if bags.is_some() { "unwrap" } else { "pwn" }),
            ToolArg::Text(ecid),
            ToolArg::Text(chip),
            ToolArg::Text(board),
            ToolArg::Text(&seconds),
            if bags.is_some() {
                ToolArg::File(0)
            } else {
                ToolArg::Text("-")
            },
        ];
        let tool = Tool {
            name: "gaster",
            executable: &worker.bytes,
            args: &args,
            files: &[&data],
            dir: &worker.dir,
        };
        orchard_cache::runlog::hide(ecid);
        let inherit = |command: &mut std::process::Command| {
            for (name, value) in abort_default(timing_set()) {
                command.env(name, value);
            }
            inherit(command)
        };
        let reply = tool::reply(&tool, timeout, data.len(), bags.is_none(), &inherit).map_err(|e| {
            if left_dfu(&e.message) {
                orchard_cache::Error::new(orchard_cache::Code::Io, "the device left DFU mode while gaster was entering the boot ROM")
                    .hint("it starts normally now; DFU mode again, entered from recovery mode, starts over")
            } else if patch_not_run(&e.message) {
                orchard_cache::Error::new(orchard_cache::Code::Io, "the boot ROM did not run gaster's patch after the USB reset")
                    .hint("the device is still in DFU mode, but the exploit can't start over on it: enter DFU mode again; if it happens again, plug the cable straight into the computer, without a hub")
            } else if let Some(step) = unwrap_step(&e.message) {
                orchard_cache::Error::new(orchard_cache::Code::Io, format!("the device did not unwrap the firmware keys: {step}"))
                    .hint("enter DFU mode again to start over")
            } else {
                e
            }
        })
        .map_err(|mut e| {
            // Another program with the device open takes it from gaster:
            // named in the failure, whatever gaster made of it.
            let held: Vec<String> = orchard_usb::holders(&device.location).into_iter().map(|(pid, name)| format!("{name} (pid {pid})")).collect();
            if !held.is_empty() {
                e.message = format!("{}; the device was open in {} at the time", e.message, held.join(", "));
            }
            e
        })?;
        Ok(reply.as_chunks::<48>().0.to_vec())
    }
    fn dfu(&mut self, device: &Device) -> Result<Box<dyn DfuMode>, Error> {
        Ok(Box::new(Dfu::open(device)?))
    }
    fn recovery(&mut self, device: &Device) -> Result<Box<dyn RecoveryMode>, Error> {
        Ok(Box::new(Recovery::open(device)?))
    }
    fn pongo(&mut self, device: &Device) -> Result<Box<dyn PongoShell>, Error> {
        Ok(Box::new(Pongo::open(device)?))
    }
    fn m1n1(&mut self, device: &Device) -> Result<Box<dyn M1n1Proxy>, Error> {
        Ok(Box::new(Proxy::open(device)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gaster_abort_default_on_linux_only_and_never_over_a_set_value() {
        assert!(abort_default(true).is_empty());
        let linux = abort_default(false);
        match cfg!(target_os = "linux") {
            true => assert_eq!(linux, [("ORCHARD_GASTER_ABORT_MAX", "0"), ("ORCHARD_GASTER_ABORT_RAISE", "1")]),
            false => assert!(linux.is_empty()),
        }
        assert!(left_dfu("gaster: tool exited with exit status: 3"));
        assert!(patch_not_run("gaster: tool exited with exit status: 4"));
        assert_eq!(unwrap_step("gaster: tool exited with exit status: 13"), Some("it did not answer"));
        for other in ["1", "3", "4", "130"] {
            assert_eq!(unwrap_step(&format!("gaster: tool exited with exit status: {other}")), None);
        }
        assert!(!left_dfu("gaster: tool exited with exit status: 4") && !patch_not_run("gaster: tool exited with exit status: 3"));
    }
}
