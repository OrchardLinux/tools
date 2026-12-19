//! Which chip and board a device waiting in m1n1's proxy is. m1n1's USB
//! serial names the unit and its ECID only, not the CPID and BDID the boot
//! ROM, iBoot and Pongo name; they are in Apple's device tree, which m1n1
//! keeps where iBoot left it. It is read once per time the device shows up
//! in m1n1 (no state kept beyond this program run), through the proxy's
//! stable calls, so any 64-bit m1n1 answers.
use orchard_formats::adt;
use orchard_usb::{Device, Mode};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// m1n1's P_GET_BOOTARGS (src/proxy.h): where iBoot's boot arguments are.
const P_GET_BOOTARGS: u64 = 0x003;
/// The 64-bit `struct boot_args` (src/xnuboot.h) up to `devtree_size`.
const BOOT_ARGS: usize = 108;
/// How long one look may take, the tree read included.
const LIMIT: Duration = Duration::from_secs(20);
/// A look that failed (the proxy busy, or not yet allowed by macOS) is
/// tried again after this.
const AGAIN: Duration = Duration::from_secs(5);

enum Looked {
    Found(String, String),
    Failed(Instant),
}

static LOOKED: Mutex<Option<HashMap<String, Looked>>> = Mutex::new(None);

/// `device` with its chip and board numbers where it waits in m1n1's proxy
/// without naming them (`identity.chip`, `identity.board_id`, as hex the way
/// the boot ROM writes them); else as it is.
pub fn with_board(device: &Device) -> Device {
    let mut device = device.clone();
    // One macOS holds back until Allow is clicked can't be opened yet.
    if device.mode != Mode::M1n1 || device.identity.chip.is_some() || device.identity.ecid.is_none() || device.approval_pending {
        return device;
    }
    // One look per appearance: the port and the serial, which names the unit.
    let key = format!("{} {:?} {:?}", device.location, device.identity.unit, device.identity.ecid);
    let mut looked = LOOKED.lock().unwrap_or_else(|e| e.into_inner());
    let looked = looked.get_or_insert_with(HashMap::new);
    let known = match looked.get(&key) {
        Some(Looked::Found(chip, board)) => Some((chip.clone(), board.clone())),
        Some(Looked::Failed(at)) if at.elapsed() < AGAIN => None,
        _ => match read(&device) {
            Ok((chip, board)) => {
                let ids = (format!("{chip:04x}"), format!("{board:02x}"));
                looked.insert(key, Looked::Found(ids.0.clone(), ids.1.clone()));
                Some(ids)
            }
            Err(why) => {
                eprintln!("m1n1 at {}: its board isn't known: {why}", device.location);
                looked.insert(key, Looked::Failed(Instant::now()));
                None
            }
        },
    };
    if let Some((chip, board)) = known {
        device.identity.chip = Some(chip);
        device.identity.board_id = Some(board);
    }
    device
}

fn read(device: &Device) -> Result<(u32, u32), String> {
    let started = Instant::now();
    let left = || LIMIT.checked_sub(started.elapsed()).filter(|d| !d.is_zero()).ok_or("the proxy took too long".to_owned());
    let mut proxy = orchard_usb::m1n1::Proxy::open(device).map_err(|e| e.to_string())?;
    proxy.ping(left()?.min(Duration::from_secs(3))).map_err(|e| e.to_string())?;
    let at = proxy.call(P_GET_BOOTARGS, &[], left()?).map_err(|e| e.to_string())?;
    let args = proxy.read(at, BOOT_ARGS, left()?).map_err(|e| e.to_string())?;
    let (start, size) = tree_at(&args).ok_or("the boot arguments are not iBoot's 64-bit ones")?;
    let tree = proxy.read(start, size, left()?).map_err(|e| e.to_string())?;
    let unit = adt::unit(&tree).map_err(|e| e.to_string())?;
    // The tree must be this device's: the ECID its serial names.
    let ecid = device.identity.ecid.as_deref().and_then(|e| u64::from_str_radix(e, 16).ok());
    if ecid != Some(unit.ecid) {
        return Err("the device tree names another device".into());
    }
    match (unit.chip_id, unit.board_id) {
        (Some(chip), Some(board)) => Ok((chip, board)),
        _ => Err("the device tree names no chip or board".into()),
    }
}

/// Where the device tree is in memory and how large, from the 64-bit
/// `struct boot_args`; None where the numbers can't be iBoot's (a 32-bit
/// m1n1's, or no boot arguments), so nothing outside memory is read.
fn tree_at(args: &[u8]) -> Option<(u64, usize)> {
    let u16_at = |at: usize| Some(u16::from_le_bytes(args.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(args.get(at..at + 4)?.try_into().ok()?));
    let u64_at = |at: usize| Some(u64::from_le_bytes(args.get(at..at + 8)?.try_into().ok()?));
    let revision = u16_at(0)?;
    let (virt_base, phys_base, mem_size) = (u64_at(8)?, u64_at(16)?, u64_at(24)?);
    let (devtree, size) = (u64_at(96)?, u32_at(104)? as usize);
    if !(1..=3).contains(&revision) || !(8..=adt::LIMIT).contains(&size) || devtree < virt_base {
        return None;
    }
    let start = (devtree - virt_base).checked_add(phys_base)?;
    let end = start.checked_add(size as u64)?;
    (start >= phys_base && end <= phys_base.checked_add(mem_size)?).then_some((start, size))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(revision: u16, virt: u64, phys: u64, mem: u64, devtree: u64, size: u32) -> Vec<u8> {
        let mut out = vec![0u8; BOOT_ARGS];
        out[0..2].copy_from_slice(&revision.to_le_bytes());
        out[8..16].copy_from_slice(&virt.to_le_bytes());
        out[16..24].copy_from_slice(&phys.to_le_bytes());
        out[24..32].copy_from_slice(&mem.to_le_bytes());
        out[96..104].copy_from_slice(&devtree.to_le_bytes());
        out[104..108].copy_from_slice(&size.to_le_bytes());
        out
    }

    /// The tree is found where iBoot's numbers put it, and nowhere outside
    /// the device's memory: a 32-bit m1n1's layout reads as none.
    #[test]
    fn the_tree_is_where_the_boot_arguments_say_and_inside_memory() {
        let (virt, phys) = (0xffff_fff0_0000_0000, 0x8_0000_0000);
        assert_eq!(tree_at(&args(2, virt, phys, 2 << 30, virt + 0x100_0000, 0x40000)), Some((phys + 0x100_0000, 0x40000)));
        // Outside memory, too large, below the base, another revision.
        assert_eq!(tree_at(&args(2, virt, phys, 0x100_0000, virt + 0x100_0000, 0x40000)), None);
        assert_eq!(tree_at(&args(2, virt, phys, 2 << 30, virt + 0x100_0000, 64 << 20)), None);
        assert_eq!(tree_at(&args(2, virt, phys, 2 << 30, virt - 1, 0x40000)), None);
        assert_eq!(tree_at(&args(0, virt, phys, 2 << 30, virt + 0x100_0000, 0x40000)), None);
        assert_eq!(tree_at(&[0; 20]), None);
    }

    fn usb(mode: Mode) -> Device {
        let mut identity = orchard_usb::Identity::default();
        identity.ecid = Some("1".into());
        Device { mode, system: None, location: "0x1100000".into(), address: 1, product: None, identity, approval_pending: false }
    }

    /// Only a device in m1n1 that names no chip, and can be opened, is
    /// looked at.
    #[test]
    fn devices_that_say_their_board_are_left_as_they_are() {
        assert_eq!(with_board(&usb(Mode::Dfu)).identity.chip, None);
        let held = Device { approval_pending: true, ..usb(Mode::M1n1) };
        assert_eq!(with_board(&held).identity.chip, None);
        let mut named = usb(Mode::M1n1);
        named.identity.chip = Some("8010".into());
        assert_eq!(with_board(&named).identity.chip.as_deref(), Some("8010"));
    }
}
