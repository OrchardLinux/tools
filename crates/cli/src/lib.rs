//! The command line: read arguments, call the core, print the result.
//!
//! A library, so that two programs carry it: `orchard`, the command line on
//! its own (src/main.rs), and Orchard, the app (crates/app), which is the
//! command line too and opens its window for `orchard app`.
mod args;
mod commands;
mod output;
mod table;

use clap::Parser;
use std::ffi::OsString;
use std::process::ExitCode;

/// Which program carries the command line: what `update` replaces, and
/// whether `app` has a window to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    /// `orchard`, the command line on its own (orchard-macos, orchard-linux-<arch>).
    Cli,
    /// Orchard, the app: Orchard.app on macOS, the app's binary on Linux.
    App,
}

static PROGRAM: std::sync::OnceLock<Program> = std::sync::OnceLock::new();

/// The program this command line runs in (the command line on its own until
/// [`main`] says otherwise).
pub(crate) fn program() -> Program {
    PROGRAM.get().copied().unwrap_or(Program::Cli)
}

/// The window's look for a newer release of `program` at its start: in the
/// background, put in place for the next start; [`update_state`] says where
/// it is (`update` replaces it the same way).
pub fn update_in_background(program: Program) {
    let _ = PROGRAM.set(program);
    commands::update::in_background();
}

/// What the window's look for a newer release found (the title bar shows it).
pub use commands::update::State as UpdateState;

/// Where the window's look for a newer release is now.
pub fn update_state() -> UpdateState {
    commands::update::state()
}

/// Starts the newer release that was put in place as soon as this program
/// has exited: the window quits right after.
pub fn restart_into_update() -> orchard_cache::Result<()> {
    commands::update::restart()
}

/// Runs the command line on `args` (the program's name first, as
/// `std::env::args_os` gives them) and returns its exit status.
pub fn main(args: impl IntoIterator<Item = OsString>, program: Program) -> ExitCode {
    let _ = PROGRAM.set(program);
    let cli = args::Cli::parse_from(args);
    // A session ends with its command's exit status and prints nothing of
    // its own.
    if let args::Command::Session { timeout, command } = &cli.command {
        return match commands::session::run(&cli.global, *timeout, command) {
            Ok(status) => status,
            Err(e) => output::finish(&cli.global, Err(e)),
        };
    }
    // A shell and a command on the device end with their own status.
    let on_device = match &cli.command {
        args::Command::Shell { reach } => Some(commands::remote::shell(&cli.global, reach)),
        args::Command::Exec { reach, command } => Some(commands::remote::exec(&cli.global, reach, command)),
        _ => None,
    };
    if let Some(ended) = on_device {
        return match ended {
            Ok(status) => status,
            Err(e) => output::finish(&cli.global, Err(e)),
        };
    }
    // Install and launch stream their own output and exit codes.
    match &cli.command {
        args::Command::Install(a) => return commands::install::install(&cli.global, a),
        args::Command::Launch(a) => return commands::install::launch(&cli.global, a),
        args::Command::Dfu { command: args::DfuCommand::Enter { wait, demo }, .. } => return commands::dfu_enter(&cli.global, *wait, *demo),
        _ => {}
    }
    let result = match cli.command {
        args::Command::Install(_) | args::Command::Launch(_) => unreachable!("handled above"),
        args::Command::Build(args) => args
            .locate(&cli.global, &output::stderr_line)
            .and_then(|args| commands::build::build(&cli.global, &args)),
        args::Command::Inputs(args) => commands::build::inputs(&cli.global, &args),
        args::Command::ComponentKeys { output, platform } => {
            commands::build::component_keys(&cli.global, &output, &platform)
        }
        args::Command::Run(args) => args.locate(&cli.global).and_then(|args| commands::run::run(&cli.global, &args)),
        args::Command::Resize(args) => commands::resize::run(&cli.global, &args),
        args::Command::Usbmuxd => commands::resize::usbmuxd(),
        args::Command::UsbmuxProxy { port, udid } => commands::resize::usbmux_proxy(port, &udid),
        args::Command::RamdiskShell { line } => commands::ramdisk_shell::run(&cli.global, &line),
        args::Command::NetProxy { interface, unit, host, port } => commands::remote::net_proxy(&cli.global, interface, unit, &host, port),
        args::Command::Session { .. } | args::Command::Shell { .. } | args::Command::Exec { .. } => {
            unreachable!("handled above")
        }
        args::Command::CaptureAdt { output } => commands::remote::capture_adt(&cli.global, &output),
        args::Command::SshAccess { user } => commands::remote::ssh_access(&cli.global, user.as_deref()),
        args::Command::Push { local, remote, reach, serial } => {
            commands::remote::push(&cli.global, &reach, &local, &remote, serial)
        }
        args::Command::Pull { remote, local, reach, serial } => {
            commands::remote::pull(&cli.global, &reach, &remote, &local, serial)
        }
        args::Command::Devices(a) => commands::devices::run(&cli.global, &a),
        args::Command::Wait { mode, timeout } => {
            commands::devices::wait(&cli.global, mode.into(), timeout.timeout)
        }
        args::Command::Kernel { command, reach, password_file } => match password_file.as_deref().map(commands::kernel::password).transpose() {
            Err(e) => Err(e),
            Ok(password) => match command {
                args::KernelCommand::Add { kernel, modules, initrd, dtb, options } => commands::kernel::add(
                    &cli.global,
                    &reach,
                    &commands::kernel::Add { kernel: &kernel, modules: &modules, initrd: initrd.as_deref(), dtb: dtb.as_deref(), options: options.as_deref() },
                    password,
                ),
                args::KernelCommand::Update { kernel } => commands::kernel::update(&cli.global, &reach, &kernel, password),
                args::KernelCommand::Remove { release } => commands::kernel::remove(&cli.global, &reach, &release, password),
                args::KernelCommand::List => commands::kernel::list(&cli.global, &reach, password),
            },
        },
        args::Command::Fw(a) => commands::fw::run(&cli.global, &a.command),
        args::Command::Boards => commands::boards::list(&cli.global),
        args::Command::Board { name } => commands::boards::show(&cli.global, &name),
        args::Command::Data { command } => commands::data::run(&cli.global, command.as_ref()),
        args::Command::Update { dev } => commands::update::update(&cli.global, dev),
        args::Command::App { .. } => commands::update::no_window(),
        args::Command::Doctor => commands::host::doctor(&cli.global),
        args::Command::Setup { names, ask } => commands::host::setup(&cli.global, &names, ask),
        args::Command::Cache { command } => {
            let command = command.unwrap_or(args::CacheCommand::Ls);
            commands::cache::run(&cli.global, &command)
        }
        args::Command::Dfu { timeout, command } => {
            commands::dfu::run(&cli.global, timeout.timeout, &command)
        }
        args::Command::Recovery { timeout, command } => {
            commands::recovery::run(&cli.global, timeout.timeout, &command)
        }
        args::Command::Pongo { timeout, command } => {
            commands::pongo::run(&cli.global, timeout.timeout, &command)
        }
        args::Command::M1n1 { timeout, command } => {
            commands::m1n1::run(&cli.global, timeout.timeout, &command)
        }
    };
    output::finish(&cli.global, result)
}
