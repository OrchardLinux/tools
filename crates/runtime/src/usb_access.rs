//! Linux: lets the user's own account reach the device on USB, once per
//! computer: a udev rule for every stage orchard and the windows talk to
//! (DFU, recovery, Pongo, m1n1, Orchard's own systems with their serial
//! consoles, and iOS itself for orchard's own usbmux), plus write access to the port's `disable` control of a device
//! in DFU, for the USB port reset after checkm8 (replug.rs). ModemManager
//! and libmtp's mtp-probe are told to leave all of them alone.
//!
//! checkra1n 0.12.4 opens the device again the moment it comes back after
//! the DFU abort (a new device number), and doesn't try again when it is
//! refused (EACCES). The new node is root's until udev has run every rule
//! for it, and libmtp's rule (69-libmtp.rules, on Arch and Fedora) first
//! runs mtp-probe, which opens the device and reads its descriptors: on a
//! slow computer checkra1n is refused every time (orchard#450). The rule
//! therefore comes before libmtp's and turns that probe off.
//!
//! Installed with pkexec (a graphical password prompt) when there is a
//! desktop session, else sudo. macOS needs none of this.
//!
//! UNTESTED on Linux hardware so far (written on macOS); the rule covers
//! what orchard's Python CLI's does.
use orchard_cache::{Code, Error, Result};
use std::path::Path;
use std::process::Command;

pub const RULES: &str = "/etc/udev/rules.d/60-orchard-installer.rules";
/// Where the rule was before it had to come before libmtp's: removed when
/// the rule is installed.
const OLD_RULES: &str = "/etc/udev/rules.d/70-orchard-installer.rules";
const APPLE: u16 = 0x05ac;
/// DFU, recovery, Pongo, and Orchard's systems: recovery, RAM, installed,
/// install.
const PRODUCTS: [u16; 7] = [0x1227, 0x1281, 0x4141, 0x4142, 0x4144, 0x4145, 0x4146];
/// Orchard's systems, which have a serial console.
const WITH_CONSOLE: [u16; 4] = [0x4142, 0x4144, 0x4145, 0x4146];
/// Orchard's installed systems now present 0x1014, which real Apple hardware
/// uses too: matched only with an Orchard serial (`BOARD:<profile> ID:<hex>`,
/// orchard_usb::identity::orchard_serial), with its serial console. Without it
/// `launch --disk` can't claim the disk interface and the system waits for its
/// disk.
const INSTALLED: u16 = 0x1014;
/// Devices running iOS (0x1290 to 0x12bf, as usbmuxd's rule matches them):
/// without usbmuxd orchard opens their usbmux interface itself
/// (orchard_usbmux_direct), and sets their configuration.
const IOS: &str = "129[0-9a-f]|12[ab][0-9a-f]";
/// m1n1's proxy, which is a serial port too.
const M1N1: (u16, u16) = (0x1209, 0x316d);
const DFU: u16 = 0x1227;
const RECOVERY: u16 = 0x1281;
/// The kernel's driver that sets an Apple device's charge current
/// (drivers/usb/misc/apple-mfi-fastcharge.c), by its name in sysfs.
const FASTCHARGE: &str = "apple-mfi-fastcharge";
/// `ORCHARD_FASTCHARGE_OFF=1`: the rule also takes that driver off a device
/// in DFU or recovery mode.
const FASTCHARGE_OFF: &str = "ORCHARD_FASTCHARGE_OFF";
/// The rule's match for an Apple device arriving in recovery or DFU mode.
const OLD_SCHEME_MATCH: &str = "ACTION==\"add\", SUBSYSTEM==\"usb\", ENV{DEVTYPE}==\"usb_device\", ATTR{idVendor}==\"05ac\", ATTR{idProduct}==\"1227|1281\"";
/// What it runs: bit 0 of its port's quirks on, the other bits kept. udev
/// reads `$$` as `$` and `%%` as `%`; `%p` is the device's path.
const OLD_SCHEME_RUN: &str = "/bin/sh -c 'q=/sys%p/port/quirks; [ -w $$q ] && printf %%x $$(( 0x$$(cat $$q) | 1 )) > $$q'";
/// What tells ModemManager to leave a device alone.
const MM_IGNORE: &str = "ENV{ID_MM_DEVICE_IGNORE}=\"1\"";
/// What tells libmtp's rule not to probe a device (mtp-probe).
const MTP_NO_PROBE: &str = "ENV{MTP_NO_PROBE}=\"1\"";

/// The installed rule, where it is now or where an older orchard put it.
fn installed() -> Option<String> {
    std::fs::read_to_string(RULES).or_else(|_| std::fs::read_to_string(OLD_RULES)).ok()
}

/// Whether the installed rule keeps ModemManager away from the device.
pub fn keeps_modemmanager_away() -> bool {
    installed().is_some_and(|rule| rule.contains(MM_IGNORE))
}

/// Whether the rule takes the fast-charge driver off: asked for now, or in
/// the installed rule already (it stays until the rule is installed with
/// `ORCHARD_FASTCHARGE_OFF=0`).
fn fastcharge_off() -> bool {
    match std::env::var(FASTCHARGE_OFF).ok().as_deref() {
        Some("1") => true,
        Some(_) => false,
        None => installed().is_some_and(|rule| rule.contains(FASTCHARGE)),
    }
}

/// The rule file for this group: the device nodes' and the port switch's.
pub fn rules(group: &str) -> Result<String> {
    rules_for(Some(group), group, fastcharge_off())
}

/// The rule file for this user's groups (see [`groups`]).
fn rules_here() -> Result<String> {
    let (node, port) = groups()?;
    rules_for(node.as_deref(), &port, fastcharge_off())
}

/// The rule file for this group, with or without the fast-charge line.
#[cfg(test)]
fn rules_with(group: &str, fastcharge_off: bool) -> Result<String> {
    rules_for(Some(group), group, fastcharge_off)
}

/// The rule file: the device nodes owned by `node` (a system group; none:
/// the logged-in user's access alone, uaccess), the port's switch by `port`
/// (a shell command's chgrp, where any group works).
fn rules_for(node: Option<&str>, port: &str, fastcharge_off: bool) -> Result<String> {
    let valid = |g: &str| !g.is_empty() && g.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    for g in node.into_iter().chain([port]) {
        if !valid(g) {
            return Err(Error::new(Code::InvalidInput, format!("unsupported group name: {g}")));
        }
    }
    let group = port;
    // ModemManager probes every new serial port as a modem: on Orchard's
    // consoles and m1n1's proxy that garbles logins and proxy commands.
    // mtp-probe holds up the access to a new node (see above), and talks to
    // a boot ROM in the middle of the exploit.
    // udev (systemd 256 and later) deprecates GROUP= with a group that
    // isn't a system group: "Support for device node ownership by
    // non-system accounts is deprecated and will be removed".
    let owner = node.map_or_else(String::new, |g| format!("GROUP=\"{g}\", "));
    let access = format!("MODE=\"0660\", {owner}TAG+=\"uaccess\", {MM_IGNORE}, {MTP_NO_PROBE}");
    let mut lines = vec!["# Orchard: the device's USB stages and m1n1, with their serial consoles, for the logged-in user.".to_owned()];
    let devices = PRODUCTS.iter().map(|product| (APPLE, *product, WITH_CONSOLE.contains(product))).chain([(M1N1.0, M1N1.1, true)]);
    for (vendor, product, console) in devices {
        lines.push(format!("SUBSYSTEM==\"usb\", ATTR{{idVendor}}==\"{vendor:04x}\", ATTR{{idProduct}}==\"{product:04x}\", {access}"));
        if console {
            lines.push(format!("SUBSYSTEM==\"tty\", ATTRS{{idVendor}}==\"{vendor:04x}\", ATTRS{{idProduct}}==\"{product:04x}\", {access}"));
        }
    }
    lines.push(format!("SUBSYSTEM==\"usb\", ATTR{{idVendor}}==\"{APPLE:04x}\", ATTR{{idProduct}}==\"{IOS}\", {access}"));
    lines.push(format!(
        "SUBSYSTEM==\"usb\", ATTR{{idVendor}}==\"{APPLE:04x}\", ATTR{{idProduct}}==\"{INSTALLED:04x}\", ATTR{{serial}}==\"*BOARD:*\", {access}"
    ));
    lines.push(format!(
        "SUBSYSTEM==\"tty\", ATTRS{{idVendor}}==\"{APPLE:04x}\", ATTRS{{idProduct}}==\"{INSTALLED:04x}\", ATTRS{{serial}}==\"*BOARD:*\", {access}"
    ));
    lines.push("# Lets orchard reset the port of a device in DFU that doesn't come back after checkm8.".to_owned());
    lines.push(format!(
        "ACTION==\"add\", SUBSYSTEM==\"usb\", ENV{{DEVTYPE}}==\"usb_device\", ATTR{{idVendor}}==\"{APPLE:04x}\", \
         ATTR{{idProduct}}==\"{DFU:04x}\", RUN+=\"/bin/sh -c 'chgrp {group} /sys%p/port/disable && chmod g+w /sys%p/port/disable'\""
    ));
    // A7 boot ROMs and Pongo come back from the exploit with a garbled
    // descriptor (-71) or not at all (-110) under the kernel's new
    // enumeration scheme on some computers; the old scheme on their port
    // fixes it (orchard#934: 2 of 2 with it, every run without it failed;
    // docs/bring-up/j85m.md). Bit 0 of the port's quirks
    // (USB_PORT_QUIRK_OLD_SCHEME) is that port only, set as the device
    // shows up in recovery or DFU mode, so its next stages enumerate so.
    lines.push("# Enumerates the device's next stages (pwned DFU, Pongo, m1n1) with the old scheme on its port.".to_owned());
    lines.push(format!("{OLD_SCHEME_MATCH}, RUN+=\"{OLD_SCHEME_RUN}\""));
    // Not by default: taking the driver off makes the kernel unconfigure
    // the device (SET_CONFIGURATION 0), and what that does to a boot ROM
    // mid-exploit is not known. For a computer where starts fail with the
    // driver on the device, to try.
    if fastcharge_off {
        lines.push("# Takes the kernel's fast-charge driver off a device in DFU or recovery mode (ORCHARD_FASTCHARGE_OFF=1).".to_owned());
        lines.push(format!(
            "ACTION==\"bind\", SUBSYSTEM==\"usb\", DRIVER==\"{FASTCHARGE}\", ATTR{{idVendor}}==\"{APPLE:04x}\", \
             ATTR{{idProduct}}==\"{DFU:04x}|{RECOVERY:04x}\", RUN+=\"/bin/sh -c 'echo %k > /sys/bus/usb/drivers/{FASTCHARGE}/unbind'\""
        ));
    }
    Ok(lines.join("\n") + "\n")
}

/// The user's primary group.
fn group() -> Result<String> {
    let out = Command::new("id").arg("-gn").output()?;
    if !out.status.success() {
        return Err(Error::new(Code::NotFound, "cannot tell the user's group"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The groups the rule names: a system group of the user's for the device
/// nodes (where there is one), and the primary group for the port switch.
fn groups() -> Result<(Option<String>, String)> {
    let port = group()?;
    let ask = |flag: &str| Command::new("id").arg(flag).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().map(str::to_owned).collect::<Vec<_>>());
    let (names, ids) = (ask("-Gn").unwrap_or_default(), ask("-G").unwrap_or_default());
    let mine: Vec<(String, u32)> = names.into_iter().zip(ids).filter_map(|(n, id)| Some((n, id.parse().ok()?))).collect();
    let defs = std::fs::read_to_string("/etc/login.defs").unwrap_or_default();
    Ok((node_group(&mine, sys_gid_max(&defs)), port))
}

/// The highest system group number: SYS_GID_MAX, else below GID_MIN, else 999.
fn sys_gid_max(login_defs: &str) -> u32 {
    let value = |key: &str| {
        login_defs.lines().find_map(|l| {
            let mut words = l.split_whitespace();
            (words.next() == Some(key)).then(|| words.next()?.parse::<u32>().ok()).flatten()
        })
    };
    value("SYS_GID_MAX").or_else(|| value("GID_MIN").map(|m| m.saturating_sub(1))).unwrap_or(999)
}

/// Of the user's groups (`mine`: name and number), the one the device nodes
/// go to: plugdev (Debian, Ubuntu: for removable devices), else users, else
/// the first other system group but root; none without one.
fn node_group(mine: &[(String, u32)], sys_max: u32) -> Option<String> {
    let system = |&&(_, id): &&(String, u32)| id > 0 && id <= sys_max;
    ["plugdev", "users"]
        .iter()
        .find_map(|want| mine.iter().filter(system).find(|(n, _)| n == want))
        .or_else(|| mine.iter().filter(system).next())
        .map(|(n, _)| n.clone())
}

#[cfg(target_os = "linux")]
fn uses_usb_rule(euid: libc::uid_t) -> bool {
    // An elevated run must leave the regular user's rule alone, regardless
    // of how the process was started.
    euid != 0
}

/// Whether per-user udev rules apply to this process.
pub fn current_user_uses_usb_rule() -> bool {
    #[cfg(target_os = "linux")]
    {
        uses_usb_rule(unsafe { libc::geteuid() })
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Whether this user needs the rule installed: only for non-root users on
/// Linux, and only when the file differs from what this installer writes.
pub fn needed() -> bool {
    if !current_user_uses_usb_rule() {
        return false;
    }
    match (rules_here(), std::fs::read_to_string(RULES)) {
        (Ok(want), Ok(have)) => want != have || Path::new(OLD_RULES).exists(),
        _ => true,
    }
}

/// TEXT as one single-quoted shell word.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The command that writes `text` to `target`, readable by everyone. The
/// text travels in the command itself: no file of the user's for root's
/// helper to read, which pkexec could not see in the user's temporary
/// directory (orchard#510).
fn write_command(text: &str, target: &Path) -> String {
    let (new, target) = (quoted(&format!("{}.new", target.display())), quoted(&target.display().to_string()));
    format!("umask 022 && printf '%s' {} > {new} && chmod 0644 {new} && mv -f {new} {target}", quoted(text))
}

/// The command that installs `text` as the rule, removes an older orchard's
/// in its old place, and makes udev apply it to devices already plugged in.
fn script(text: &str) -> String {
    format!(
        "{} && rm -f {} && udevadm control --reload-rules && \
         udevadm trigger --action=add --subsystem-match=usb --attr-match=idVendor={APPLE:04x}",
        write_command(text, Path::new(RULES)),
        quoted(OLD_RULES)
    )
}

/// Installs the rule, asking for the administrator password: pkexec in a
/// desktop session, else sudo in the terminal.
pub fn request() -> Result<()> {
    if cfg!(target_os = "linux") && !current_user_uses_usb_rule() {
        return Ok(());
    }
    let text = rules_here()?;
    as_root(&script(&text), "installing the USB rule", "usb access")
}

/// Runs the shell `script` as root, asking for the administrator password:
/// pkexec in a desktop session, else sudo in the terminal; as root already,
/// directly. `what` names it in the error, `tag` in the run log.
pub fn as_root(script: &str, what: &str, tag: &str) -> Result<()> {
    let desktop = std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
    let has = |tool: &str| Command::new("sh").args(["-c", &format!("command -v {tool}")]).output().is_ok_and(|o| o.status.success());
    // WSL sets DISPLAY (WSLg), but polkit has no session to authorise there:
    // pkexec refuses even the right password. sudo in the terminal works.
    let wsl = std::fs::read_to_string("/proc/version").is_ok_and(|v| is_wsl(&v));
    #[cfg(unix)]
    let root = unsafe { libc::geteuid() } == 0;
    #[cfg(not(unix))]
    let root = false;
    let mut tools: Vec<&str> = Vec::new();
    if root {
        tools.push("");
    } else {
        if desktop && !wsl && has("pkexec") {
            tools.push("pkexec");
        }
        if has("sudo") {
            tools.push("sudo");
        }
    }
    if tools.is_empty() {
        return Err(Error::new(Code::NotFound, format!("{what} needs pkexec or sudo")));
    }
    // pkexec first in a desktop session; when it fails (no polkit agent,
    // authentication refused), sudo in the terminal gets its turn.
    // What they say goes into the run log (stderr), and the last of it
    // into the error; the password prompt stays on the terminal or in the
    // desktop's own dialog.
    let mut status = None;
    for tool in tools {
        let mut command = if tool.is_empty() { Command::new("/bin/sh") } else { let mut c = Command::new(tool); c.arg("/bin/sh"); c };
        let s = command.args(["-c", script]).stdin(std::process::Stdio::inherit()).output();
        let shown = if tool.is_empty() { "root" } else { tool };
        if let Ok(out) = &s {
            for line in String::from_utf8_lossy(&out.stdout).lines().chain(String::from_utf8_lossy(&out.stderr).lines()) {
                orchard_cache::note!("{tag}: {shown}: {line}");
            }
        }
        let ok = s.as_ref().is_ok_and(|s| s.status.success());
        status = Some(s);
        if ok {
            break;
        }
    }
    let status = status.expect("one tool was tried");
    match status {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let said = String::from_utf8_lossy(&out.stderr).lines().rev().find(|l| !l.trim().is_empty()).map(|l| format!(": {}", l.trim())).unwrap_or_default();
            Err(Error::new(Code::Usb, format!("{what} failed or was cancelled ({}){said}", out.status)))
        }
        Err(e) => Err(e.into()),
    }
}

/// Whether `/proc/version` is a WSL kernel's.
fn is_wsl(version: &str) -> bool {
    let v = version.to_ascii_lowercase();
    v.contains("microsoft") || v.contains("wsl")
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_nodes_go_to_a_system_group_of_the_users() {
        let g = |list: &[(&str, u32)]| list.iter().map(|(n, i)| ((*n).to_owned(), *i)).collect::<Vec<_>>();
        // Ubuntu: henrik (1000) adm (4) sudo (27) plugdev (46).
        assert_eq!(node_group(&g(&[("henrik", 1000), ("adm", 4), ("sudo", 27), ("plugdev", 46)]), 999).as_deref(), Some("plugdev"));
        // openSUSE: users (100) as the primary group.
        assert_eq!(node_group(&g(&[("users", 100)]), 499).as_deref(), Some("users"));
        // Fedora: henrik (1000) wheel (10): wheel, a system group.
        assert_eq!(node_group(&g(&[("henrik", 1000), ("wheel", 10)]), 999).as_deref(), Some("wheel"));
        // Only a personal group, or root: none (uaccess alone).
        assert_eq!(node_group(&g(&[("henrik", 1000)]), 999), None);
        assert_eq!(node_group(&g(&[("root", 0)]), 999), None);
        assert_eq!(sys_gid_max("GID_MIN 1000\nSYS_GID_MAX 499\n"), 499);
        assert_eq!(sys_gid_max("# x\nGID_MIN 1000\n"), 999);
        assert_eq!(sys_gid_max(""), 999);
    }

    #[test]
    fn without_a_system_group_the_rule_names_none() {
        let rule = rules_for(None, "henrik", false).unwrap();
        assert!(!rule.contains("GROUP="), "{rule}");
        assert!(rule.contains("TAG+=\"uaccess\""));
        // The port switch still goes to the primary group, by chgrp.
        assert!(rule.contains("chgrp henrik /sys%p/port/disable"), "{rule}");
        let rule = rules_for(Some("plugdev"), "henrik", false).unwrap();
        assert!(rule.contains("GROUP=\"plugdev\"") && rule.contains("chgrp henrik"), "{rule}");
        assert!(rules_for(Some("bad\"g"), "henrik", false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn the_rule_turns_on_the_old_scheme_on_the_port_only() {
        let rule = rules_with("staff", false).unwrap();
        assert!(rule.contains(&format!("{OLD_SCHEME_MATCH}, RUN+=\"{OLD_SCHEME_RUN}\"")), "{rule}");
        // What udev runs, with its substitutions, on a port that has the
        // fast-enumeration quirk (bit 1) already: bit 0 joins it.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("3-5/port")).unwrap();
        std::fs::write(dir.path().join("3-5/port/quirks"), "00000002\n").unwrap();
        let command = OLD_SCHEME_RUN.replace("$$", "$").replace("%%", "%").replace("/sys%p", &dir.path().join("3-5").display().to_string());
        let script = command.strip_prefix("/bin/sh -c '").and_then(|c| c.strip_suffix('\'')).unwrap();
        let ran = std::process::Command::new("/bin/sh").arg("-c").arg(script).status().unwrap();
        assert!(ran.success());
        assert_eq!(std::fs::read_to_string(dir.path().join("3-5/port/quirks")).unwrap(), "3");
    }

    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn root_leaves_the_usb_rule_alone() {
        assert!(!uses_usb_rule(0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_unprivileged_user_uses_the_usb_rule() {
        assert!(uses_usb_rule(1000));
    }

    #[test]
    fn wsl_is_told_apart_from_linux() {
        assert!(is_wsl("Linux version 6.6.87.2-microsoft-standard-WSL2"));
        assert!(!is_wsl("Linux version 6.12.0-arch1-1 (linux@archlinux)"));
    }

    #[test]
    fn the_rule_covers_every_stage_and_the_port_reset() {
        let r = rules("staff").unwrap();
        for product in ["1227", "1281", "4141", "4142", "4144", "4145", "4146"] {
            assert!(r.contains(&format!("ATTR{{idProduct}}==\"{product}\", MODE=\"0660\", GROUP=\"staff\", TAG+=\"uaccess\"")), "{product}");
        }
        assert!(r.contains("chgrp staff /sys%p/port/disable && chmod g+w /sys%p/port/disable"));
        // iOS itself, for orchard's own usbmux: 0x1290 to 0x12bf.
        assert!(r.contains("SUBSYSTEM==\"usb\", ATTR{idVendor}==\"05ac\", ATTR{idProduct}==\"129[0-9a-f]|12[ab][0-9a-f]\", MODE=\"0660\", GROUP=\"staff\", TAG+=\"uaccess\""));
        // m1n1's proxy and the systems' consoles are serial ports as well.
        assert!(r.contains("SUBSYSTEM==\"usb\", ATTR{idVendor}==\"1209\", ATTR{idProduct}==\"316d\""));
        assert_eq!(r.matches("SUBSYSTEM==\"tty\"").count(), 6);
        // ModemManager and mtp-probe leave every one of them alone.
        assert_eq!(r.matches("ENV{ID_MM_DEVICE_IGNORE}=\"1\"").count(), r.matches("TAG+=\"uaccess\"").count());
        assert_eq!(r.matches("ENV{MTP_NO_PROBE}=\"1\"").count(), r.matches("TAG+=\"uaccess\"").count());
        // An installed system's 0x1014 only with an Orchard serial: real Apple
        // hardware presents it too.
        assert!(r.contains("SUBSYSTEM==\"usb\", ATTR{idVendor}==\"05ac\", ATTR{idProduct}==\"1014\", ATTR{serial}==\"*BOARD:*\", MODE=\"0660\""));
        assert!(r.contains("SUBSYSTEM==\"tty\", ATTRS{idVendor}==\"05ac\", ATTRS{idProduct}==\"1014\", ATTRS{serial}==\"*BOARD:*\", MODE=\"0660\""));
        assert!(!r.contains("ATTR{idProduct}==\"1014\", MODE"));
        assert!(!r.contains("SUBSYSTEM==\"tty\", ATTRS{idVendor}==\"05ac\", ATTRS{idProduct}==\"1227\""));
        assert!(rules("evil\"; rm").is_err());
        assert!(!cfg!(target_os = "macos") || !needed(), "never needed on macOS");
        assert!(script(&r).contains("> '/etc/udev/rules.d/60-orchard-installer.rules.new' && chmod 0644 '/etc/udev/rules.d/60-orchard-installer.rules.new' && mv -f '/etc/udev/rules.d/60-orchard-installer.rules.new' '/etc/udev/rules.d/60-orchard-installer.rules' && rm -f '/etc/udev/rules.d/70-orchard-installer.rules' && udevadm control --reload-rules"));
    }

    /// checkra1n 0.12.4 opens the DFU device again the moment it is back
    /// after the DFU abort (orchard#450). udev gives this account the new
    /// node only after every rule ran, and libmtp's 69-libmtp.rules first
    /// runs mtp-probe on it unless MTP_NO_PROBE is set by then: the rule
    /// sorts before it, and before the seat rules that apply "uaccess".
    #[test]
    fn the_rule_comes_before_libmtp_and_turns_its_probe_off() {
        let name = |path: &str| Path::new(path).file_name().unwrap().to_str().unwrap().to_owned();
        let ours = name(RULES);
        assert!(ours.as_str() < "69-libmtp.rules", "{ours}");
        assert!(ours.as_str() < "73-seat-late.rules", "{ours}");
        assert!(ours.as_str() > "50-udev-default.rules", "after udev's defaults, which set the node's mode");
        assert_eq!(Path::new(RULES).parent(), Path::new(OLD_RULES).parent());
        let r = rules("staff").unwrap();
        // The DFU device itself, whatever device number it comes back with.
        assert!(r.contains("SUBSYSTEM==\"usb\", ATTR{idVendor}==\"05ac\", ATTR{idProduct}==\"1227\", MODE=\"0660\", GROUP=\"staff\", TAG+=\"uaccess\", ENV{ID_MM_DEVICE_IGNORE}=\"1\", ENV{MTP_NO_PROBE}=\"1\""), "{r}");
    }

    /// The rule reaches its place through the command alone, quotes and
    /// all, readable by everyone: nothing for root's helper to read from the
    /// user's files (orchard#510).
    #[cfg(unix)]
    #[test]
    fn the_rule_is_written_from_the_command_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("orchard-usb-rule-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("70-orchard's.rules");
        let text = rules("staff").unwrap();
        assert!(text.contains('\''), "the rule has single quotes to carry");
        let out = Command::new("/bin/sh").args(["-c", &write_command(&text, &target)]).env("TMPDIR", "/nonexistent").output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), text);
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o644);
        assert!(!dir.join("70-orchard's.rules.new").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_fast_charge_driver_comes_off_only_when_asked() {
        let line = "ACTION==\"bind\", SUBSYSTEM==\"usb\", DRIVER==\"apple-mfi-fastcharge\", ATTR{idVendor}==\"05ac\", ATTR{idProduct}==\"1227|1281\", RUN+=\"/bin/sh -c 'echo %k > /sys/bus/usb/drivers/apple-mfi-fastcharge/unbind'\"";
        assert!(!rules_with("staff", false).unwrap().contains("fastcharge"));
        let with = rules_with("staff", true).unwrap();
        assert!(with.contains(line), "{with}");
        // The rest of the rule is the same.
        assert!(with.starts_with(&rules_with("staff", false).unwrap()));
    }
}
