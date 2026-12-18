//! Starting usbmuxd, or installing it first, when it doesn't answer while a
//! device running iOS is on USB: the button on the installers' notice. It
//! asks for the administrator password (usb_access::as_root).
use crate::usbmux;
use orchard_cache::{Code, Error, Result};

/// The shell script, run as root, that fixes `problem`: its command without
/// sudo, and once installed, usbmuxd started (it finds the device that is
/// already on USB by itself).
pub fn script(problem: &usbmux::Problem) -> Option<String> {
    // Without a terminal (the window's password prompt) nothing may ask.
    let command = problem.command.as_deref()?.strip_prefix("sudo ")?.replace("pacman -S --needed", "pacman -S --needed --noconfirm").replace("zypper install", "zypper --non-interactive install");
    if problem.installed {
        return Some(command);
    }
    Some(format!("{command} && (systemctl restart usbmuxd 2>/dev/null || usbmuxd)"))
}

/// Starts (or installs and starts) usbmuxd; Ok once it answers.
pub fn fix() -> Result<()> {
    let Some(problem) = usbmux::problem() else { return Ok(()) };
    let script = script(&problem).ok_or_else(|| Error::new(Code::NotFound, "no package manager or systemd found to install or start usbmuxd here"))?;
    eprintln!("usbmuxd: {} as root: {script}", if problem.installed { "starting it" } else { "installing and starting it" });
    crate::usb_access::as_root(&script, if problem.installed { "starting usbmuxd" } else { "installing usbmuxd" }, "usbmuxd")?;
    // It needs a moment to open its socket.
    for _ in 0..30 {
        if usbmux::problem().is_none() {
            eprintln!("usbmuxd: answers");
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    Err(Error::new(Code::Usb, "usbmuxd was started but doesn't answer"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_is_the_command_as_root() {
        let start = usbmux::Problem { installed: true, command: Some("sudo systemctl restart usbmuxd".into()) };
        assert_eq!(script(&start).as_deref(), Some("systemctl restart usbmuxd"));
        let install = usbmux::Problem { installed: false, command: Some("sudo pacman -S --needed usbmuxd".into()) };
        assert_eq!(script(&install).as_deref(), Some("pacman -S --needed --noconfirm usbmuxd && (systemctl restart usbmuxd 2>/dev/null || usbmuxd)"));
        assert_eq!(script(&usbmux::Problem { installed: false, command: None }), None);
    }
}
