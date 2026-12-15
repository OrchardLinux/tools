//! Who else has a USB device open (macOS): what turns "another program is
//! using the device" into the program's name.
/// The programs that have the device at `location` open, other than this
/// one, each with its process number: what macOS keeps in its registry for
/// every open of a USB device (`IOUserClientCreator`). Looking sends
/// nothing to the device. Empty on other systems, where `drivers` has what
/// can be seen.
pub fn holders(location: &str) -> Vec<(u32, String)> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    let Some(wanted) = location.strip_prefix("0x").and_then(|l| u64::from_str_radix(l, 16).ok()) else { return Vec::new() };
    let Ok(output) = std::process::Command::new("/usr/sbin/ioreg").args(["-r", "-c", "IOUSBHostDevice", "-l", "-w0"]).output() else { return Vec::new() };
    holders_in(&String::from_utf8_lossy(&output.stdout), wanted, std::process::id())
}

/// From `ioreg -r -c IOUSBHostDevice -l`: who has the device with location
/// id `wanted` open, leaving out process `own`.
fn holders_in(registry: &str, wanted: u64, own: u32) -> Vec<(u32, String)> {
    let mut found = Vec::new();
    // Each device starts at the left edge; what has it open is below it.
    let mut here = false;
    let mut located = false;
    for line in registry.lines() {
        if line.starts_with("+-o ") {
            here = false;
            located = false;
            continue;
        }
        let value = |key: &str| line.split_once(key).map(|(_, v)| v.trim().trim_start_matches('=').trim().trim_matches('"').to_owned());
        if !located {
            if let Some(id) = value("\"locationID\"") {
                located = true;
                here = id.parse() == Ok(wanted);
            }
        }
        if let Some(creator) = value("\"IOUserClientCreator\"").filter(|_| here) {
            // "pid 4683, Brave Browser"
            if let Some((pid, name)) = creator.strip_prefix("pid ").and_then(|c| c.split_once(", ")) {
                if let Ok(pid) = pid.parse::<u32>() {
                    if pid != own && !found.iter().any(|(p, _)| *p == pid) {
                        found.push((pid, name.to_owned()));
                    }
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_names_who_has_the_device_open() {
        let registry = "+-o m1n1 uartproxy@02100000  <class IOUSBHostDevice, id 0x1>\n  | {\n  |   \"locationID\" = 34603008\n  | }\n  +-o Brave Browser  <class AppleUSBHostDeviceUserClient, id 0x2>\n  |   {\n  |     \"IOUserClientCreator\" = \"pid 4683, Brave Browser\"\n  |   }\n  +-o IOUSBHostInterface@0  <class IOUSBHostInterface, id 0x3>\n  | |   \"locationID\" = 34603008\n  |   +-o x  <class AppleUSBHostInterfaceUserClient>\n  |       \"IOUserClientCreator\" = \"pid 77, orchard-app\"\n+-o Keyboard@01100000  <class IOUSBHostDevice, id 0x9>\n  |   \"locationID\" = 17825792\n  +-o y  <class AppleUSBHostDeviceUserClient>\n  |     \"IOUserClientCreator\" = \"pid 5, Other\"\n";
        // The device at 0x2100000: the browser, and not this program itself.
        assert_eq!(holders_in(registry, 0x2100000, 77), vec![(4683, "Brave Browser".to_owned())]);
        assert_eq!(holders_in(registry, 0x1100000, 77), vec![(5, "Other".to_owned())]);
        assert!(holders_in(registry, 0x3300000, 77).is_empty());
    }
}
