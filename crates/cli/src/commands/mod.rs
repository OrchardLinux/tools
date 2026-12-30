pub mod boards;
pub mod build;
pub mod cache;
pub mod data;
pub mod devices;
pub mod disk_launch;
pub mod dfu;
pub mod fw;
pub mod host;
pub mod install;
pub mod kernel;
pub mod m1n1;
pub mod pick;
pub mod pongo;
pub mod ramdisk_shell;
pub mod recovery;
pub mod remote;
pub mod resize;
mod account_step;
mod flow_loop;
mod galaxy_step;
mod flow_view;
mod step_account;
mod step_device;
mod step_dfu;
mod step_end;
mod step_found;
mod step_helper;
mod step_start;
mod step_storage;
mod step_system;
mod prompts;
mod dfu_steps;
mod device_step;
pub mod run;
pub mod samsung;
pub mod session;
pub mod split_bar;
mod storage;
pub mod term;
pub mod update;

use crate::args::{Global, PayloadArgs};
use crate::output::Report;
use orchard_boards::pack::Linux;
use orchard_cache::{Context, Result};
use orchard_device::session::Session;
use orchard_usb::{Host, Mode, Sent};
use serde::Serialize;
use std::path::Path;

/// `orchard dfu enter`: step by step for a person at the terminal, one line
/// or event at a time for a script.
pub fn dfu_enter(global: &Global, wait: u64, demo: Option<crate::args::DemoDfu>) -> std::process::ExitCode {
    if global.json || !term::interactive() {
        return match demo {
            Some(_) => crate::output::finish(global, Err(orchard_cache::Error::new(orchard_cache::Code::InvalidInput, "--demo needs a terminal"))),
            None => install::dfu_enter(global, wait),
        };
    }
    match dfu_steps::enter(global, wait, demo) {
        Ok(None) => install::dfu_enter(global, wait),
        Ok(Some(output)) => crate::output::finish(global, Ok(output)),
        // Left at a question: one exit status for it in every command.
        Err(e) if e.message == prompts::LEFT => std::process::ExitCode::from(install::Exit::Interrupted as u8),
        Err(e) => crate::output::finish(global, Err(e)),
    }
}

/// A session on the one connected device in `mode` that the device flags
/// choose. It holds the device's lock for the command's one action, or
/// continues the session the command was started in.
fn session(global: &Global, mode: Mode) -> Result<Session<Host>> {
    Session::start(Host, &global.selector(Some(mode)), None)
}

fn read_file(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).context(path.display())
}

/// The files of what m1n1 is to start, as read.
pub struct LinuxFiles {
    kernel: Vec<u8>,
    dtbs: Vec<Vec<u8>>,
    initramfs: Option<Vec<u8>>,
    logo: Option<Vec<u8>>,
}

impl LinuxFiles {
    /// The files `payload` names; none without a kernel.
    fn read(payload: &PayloadArgs) -> Result<Option<LinuxFiles>> {
        let Some(kernel) = &payload.kernel else {
            return Ok(None);
        };
        Ok(Some(LinuxFiles {
            kernel: read_file(kernel)?,
            dtbs: payload
                .dtb
                .iter()
                .map(|p| read_file(p))
                .collect::<Result<_>>()?,
            initramfs: payload.initramfs.as_deref().map(read_file).transpose()?,
            logo: payload.logo.as_deref().map(read_file).transpose()?,
        }))
    }

    /// The files as packing takes them, with `dtbs` as slices of them.
    fn linux<'a>(&'a self, payload: &'a PayloadArgs, dtbs: &'a [&'a [u8]]) -> Linux<'a> {
        Linux {
            kernel: &self.kernel,
            dtbs,
            initramfs: self.initramfs.as_deref(),
            bootargs: payload.bootargs.as_deref(),
            logo: self.logo.as_deref(),
        }
    }

    fn dtbs(&self) -> Vec<&[u8]> {
        self.dtbs.iter().map(Vec::as_slice).collect()
    }
}

/// The report of an action that returns no data of its own.
#[derive(Serialize)]
struct Done {
    action: &'static str,
    /// Bytes sent, for actions that send a file.
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    /// Whether the device acknowledged, for commands that may make it leave.
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Sent>,
}

impl Done {
    fn action(action: &'static str) -> Done {
        Done {
            action,
            size: None,
            result: None,
        }
    }

    fn sent(action: &'static str, data: &[u8]) -> Done {
        Done {
            size: Some(data.len() as u64),
            ..Done::action(action)
        }
    }

    fn command(result: Sent) -> Done {
        Done {
            result: Some(result),
            ..Done::action("command")
        }
    }
}

impl Report for Done {
    fn human(&self) -> Vec<u8> {
        let text = match (self.size, self.result) {
            (Some(size), _) => format!("{}: {size} bytes\n", self.action),
            (None, Some(result)) => format!("{}: {}\n", self.action, result.as_str()),
            (None, None) => format!("{}: done\n", self.action),
        };
        text.into_bytes()
    }
}

/// The run log's first line: which orchard, on what.
pub(crate) fn run_title() -> String {
    format!("orchard {}, {} {}", crate::args::version(), std::env::consts::OS, std::env::consts::ARCH)
}
