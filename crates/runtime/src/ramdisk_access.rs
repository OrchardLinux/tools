//! The ramdisk access route: Apple's restore ramdisk of the installed iOS,
//! started from DFU mode with our program in it, which answers the
//! companion's protocol there. iOS itself never starts.
//!
//! Experimental and taken only when named. Its two programs come with the
//! iPad companion (companion/Ramdisk), fetched like it; a folder given
//! instead (`--ramdisk-files`, as `--companion DIR` for the companion) holds
//! them as companion/Ramdisk/build.sh builds them, and may hold `kpf.bin`,
//! the kernel patcher of orchard's Pongo build, which the chips that go
//! through Pongo need. Pongo itself is the run's own, or `--pongo`'s.
use crate::chain::{self, Ramdisk};
use crate::companion::Client;
use crate::exec::Executor;
use crate::{lockdown, restore_firmware, usbmux};
use orchard_boards::catalog::Catalog;
use orchard_cache::{Code, Error, Result};
use orchard_flow::Device;
use serde_json::json;
use std::path::Path;
use std::time::{Duration, Instant};

/// The chips whose Secure Enclave refuses a start from DFU mode: their
/// ramdisk boot goes through Pongo, which brings the Secure Enclave up first.
const THROUGH_PONGO: [&str; 2] = ["t8010", "t8011"];

/// Where the starter looks for the full program (companion/Ramdisk/orchard-ramdisk.c).
const FULL: &str = "/mnt10/bin/orchard-ramdisk";

/// What the device said of its iOS while it ran: the restore firmware is
/// that version's.
#[derive(Debug, Clone, Default)]
pub struct Installed {
    pub product: Option<String>,
    pub build: Option<String>,
    pub version: Option<String>,
}

impl From<&lockdown::Answers> for Installed {
    fn from(a: &lockdown::Answers) -> Installed {
        Installed { product: a.product.clone(), build: a.build.clone(), version: a.version.clone() }
    }
}

/// The running ramdisk: its UDID on usbmux and the token its program takes.
pub struct Started {
    pub udid: String,
    pub token: String,
}

/// Whether the board's chip can take the route at all.
pub fn fits(chip: &str) -> bool {
    // A7 to A10. From the A11 on the Secure Enclave refuses a start from DFU
    // mode and nothing brings it up for us.
    ["s5l8960x", "t7000", "t7001", "s8000", "s8001", "s8003", "t8010", "t8011"].contains(&chip)
}

/// The restore firmware of the device's installed iOS.
pub fn firmware(catalog: &Catalog, device: &Device, installed: &Installed) -> Result<restore_firmware::Restore> {
    if installed.build.is_none() && installed.version.is_none() {
        return Err(Error::new(Code::NeedsInput, "which iOS the device has is read while iOS runs").hint("connect it running iOS first, then enter DFU mode"));
    }
    let board = catalog.board(&device.board)?;
    let product = installed.product.clone().or_else(|| board.products.first().cloned()).ok_or_else(|| Error::new(Code::NotFound, "the board's model identifier is not known"))?;
    restore_firmware::find(&product, installed.build.as_deref(), installed.version.as_deref())
}

/// Starts the ramdisk on the device in DFU mode, waits for it on USB and
/// puts the full program there. `say` gets each step.
pub fn start(executor: &Executor, device: &Device, installed: &Installed, files: Option<&Path>, most: Duration, say: &dyn Fn(&str)) -> Result<Started> {
    let read = |dir: &Path, name: &str| std::fs::read(dir.join(name)).map_err(|e| Error::new(Code::NotFound, format!("{}: {e}", dir.join(name).display())));
    let (starter, full) = match files {
        Some(dir) => (read(dir, crate::overlay::RAMDISK_PROGRAMS.1)?, read(dir, crate::overlay::RAMDISK_PROGRAMS.2)?),
        None => executor.companion()?.ramdisk.ok_or_else(|| Error::new(Code::NotFound, "this companion has no programs for the ramdisk route"))?,
    };
    let catalog = Catalog::open(&executor.data()?)?;
    let board = catalog.board(&device.board)?;
    let chip = catalog.board_chip(&board)?;
    if !fits(&chip.soc) {
        return Err(Error::new(Code::Unsupported, format!("the ramdisk route does not work on the {} chip", chip.name)));
    }
    let restore = firmware(&catalog, device, installed)?;
    say(&format!("Apple's restore firmware for iOS {} ({})", restore.version, restore.build));
    let token = crate::overlay::Identity::random().token_hex();
    let trusted = [full.clone()];
    let program = orchard_boards::ramdisk::Program { binary: &starter, token: &token, trusted: &trusted };
    let mut session = chain::session(device)?;
    say("Starting Apple's restore ramdisk");
    if THROUGH_PONGO.contains(&chip.soc.as_str()) {
        let kpf = match files.map(|dir| dir.join("kpf.bin")).filter(|path| path.exists()) {
            Some(path) => std::fs::read(&path).map_err(|e| Error::new(Code::NotFound, format!("{}: {e}", path.display())))?,
            None => executor.pongo_kernel_patcher()?,
        };
        // Pongo is the run's own: the release's, or the one given (--pongo).
        chain::start_ramdisk(executor, &mut session, &board.name, &kpf, Ramdisk::Apple(Some(&program), Some(&restore.url)))?;
    } else {
        crate::ibss::start_ramdisk(executor, &mut session, &board.name, None, Some(&program), None, Some(&restore.url))?;
    }
    drop(session);

    // The ramdisk shows up on usbmux within a minute; the starter answers
    // on its first connection.
    say("Waiting for the ramdisk on USB");
    let socket = Path::new(usbmux::SOCKET);
    let until = Instant::now() + most;
    let (udid, mut client) = loop {
        let restored = usbmux::devices(socket)
            .unwrap_or_default()
            .into_iter()
            .filter(|d| d.usb)
            .find(|d| is_ramdisk(socket, &d.udid));
        let tried = restored.map(|d| (Client::connect_port(socket, &d.udid, orchard_boards::ramdisk::PROBE_PORT, &token), d.udid));
        match tried {
            Some((Ok((client, hello)), udid)) => {
                if hello.ecid.as_deref() != Some(device.id.0.as_str()) {
                    return Err(Error::new(Code::DeviceChanged, "the device in the ramdisk is not the one that was in DFU mode"));
                }
                break (udid, client);
            }
            _ if Instant::now() > until => {
                return Err(Error::new(Code::Timeout, "the ramdisk did not answer on USB").hint("restart the device by holding its buttons; nothing was written"));
            }
            _ => std::thread::sleep(Duration::from_secs(2)),
        }
    };
    say("Sending the split's program");
    client.answer_within(Duration::from_secs(120))?;
    client.put(&full, FULL, 0o755)?;
    Ok(Started { udid, token })
}

/// Whether the device with this UDID runs Apple's restore ramdisk, not iOS.
pub fn is_ramdisk(socket: &Path, udid: &str) -> bool {
    lockdown::query_type(socket, udid).is_ok_and(|kind| kind == "com.apple.mobile.restored")
}

impl Client {
    /// Writes a file into the ramdisk program's folders, in pieces.
    pub fn put(&mut self, bytes: &[u8], remote: &str, mode: u32) -> Result<()> {
        const CHUNK: usize = 512 << 10;
        for (i, piece) in bytes.chunks(CHUNK).enumerate() {
            self.call(json!({"put": {"path": remote, "data": base64(piece), "append": i > 0, "mode": mode}}))?;
        }
        if bytes.is_empty() {
            self.call(json!({"put": {"path": remote, "data": "", "mode": mode}}))?;
        }
        Ok(())
    }
}

fn base64(data: &[u8]) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let v = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= chunk.len() { B64[(v >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64_pads() {
        assert_eq!(super::base64(b"a"), "YQ==");
        assert_eq!(super::base64(b"ab"), "YWI=");
        assert_eq!(super::base64(b"abc"), "YWJj");
    }
}
