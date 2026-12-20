//! Orchard, the app: the installer and the launcher in one window, and the
//! command line, in one program (published as `orchard`).
//!
//! - `orchard app [--system ID] [--channel stable|dev]`: the window.
//! - No arguments with ORCHARD_WINDOW=1 (the macOS app's Info.plist sets it,
//!   so a start from Finder or the Dock opens the window): the window too.
//! - `orchard usbmux-proxy PORT UDID`: ssh's ProxyCommand into this program
//!   (the checkra1n helper's session): the cable's connection on its input
//!   and output, and nothing else.
//! - `orchard usbmuxd`: orchard's own usbmux server (Linux without
//!   usbmuxd), which orchard starts detached itself.
//! - `orchard boot-test`: the Boot Test window, a boot chain started by hand,
//!   a step at a time, with one log of everything.
//! - Anything else: the command line, as `orchard` on its own.
use std::ffi::OsString;
use std::process::ExitCode;

fn main() -> ExitCode {
    // A panic aborts (release builds): its message and stack into the log first.
    orchard_cache::panic_log::install();
    let args: Vec<OsString> = std::env::args_os().collect();
    let first = args.get(1).and_then(|a| a.to_str());
    // orchard's own usbmux server, started detached where usbmuxd isn't
    // installed (Linux).
    if first == Some(orchard_runtime::usbmux::OWN_COMMAND) && args.len() == 2 {
        return match orchard_runtime::usbmux::serve_own() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("usbmuxd: {e}");
                ExitCode::FAILURE
            }
        };
    }
    if first == Some("usbmux-proxy") {
        if let [_, _, port, udid] = args.as_slice() {
            if let (Some(port), Some(udid)) = (port.to_str().and_then(|p| p.parse().ok()), udid.to_str()) {
                // ssh shows the proxy's stderr: the real cause of a refused
                // connection (usbmuxd down, the device gone, the port shut).
                if let Err(e) = orchard_runtime::usbmux::proxy(port, udid) {
                    eprintln!("usbmux-proxy: {e}");
                    return ExitCode::FAILURE;
                }
            }
        }
        return ExitCode::SUCCESS;
    }
    // Read once and gone: what this program starts (helpers, a terminal)
    // never opens a window by inheriting it.
    let from_app_menu = std::env::var_os("ORCHARD_WINDOW").is_some_and(|v| v == "1");
    std::env::remove_var("ORCHARD_WINDOW");
    // Old macOS passes a process serial number to a program LaunchServices starts.
    let no_arguments = args.iter().skip(1).all(|a| a.to_str().is_some_and(|a| a.starts_with("-psn_")));
    if first == Some("boot-test") {
        orchard_installer_app::boot_test::run();
        return ExitCode::SUCCESS;
    }
    if first == Some("app") || (no_arguments && from_app_menu) {
        orchard_cli::update_in_background(orchard_cli::Program::App);
        orchard_installer_app::run(orchard_installer_app::Kind::Installer);
        return ExitCode::SUCCESS;
    }
    orchard_cli::main(args, orchard_cli::Program::App)
}
