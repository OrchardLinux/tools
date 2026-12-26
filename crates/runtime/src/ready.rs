//! After an install: the started system says on its USB serial console when
//! it is ready (orchard's install step, for a release that names a ready
//! file: `ORCHARD READY <boot id>`), and the installer then shows "is
//! ready". The console is the cable, so it is trusted, as `orchard shell`
//! trusts it for a payload's host key. Nothing waits on this: the end screen
//! is there already and only its title changes.
use orchard_flow::Event;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// What the system writes once it is ready.
pub const LINE: &[u8] = b"ORCHARD READY";

/// How long the installer listens after the install: ORCHARD_READY_SECONDS,
/// else 180 (as long as the installer before it waited); 0: not at all.
pub fn listen() -> Duration {
    let seconds = std::env::var("ORCHARD_READY_SECONDS").ok().and_then(|s| s.trim().parse::<u64>().ok());
    Duration::from_secs(seconds.unwrap_or(180).min(3600))
}

/// Whether `bytes` from the console hold the ready line.
pub fn said(bytes: &[u8]) -> bool {
    bytes.windows(LINE.len()).any(|w| w == LINE)
}

/// The started system on USB: an Orchard Linux system for `board`, the unit
/// `unit` where it is known.
/// `names` are the board's: its own and its device tree's compatible strings.
fn system(names: &[String], unit: Option<&str>) -> Option<orchard_usb::Device> {
    orchard_usb::list().ok()?.into_iter().find(|d| {
        d.mode == orchard_usb::Mode::Linux
            && d.system != Some(orchard_usb::System::Install)
            // The device tree's name can carry "ap" (`n42ap`); the catalog's doesn't.
            && d.identity.board.as_deref().is_some_and(|b| names.iter().any(|n| b == n || b.strip_suffix("ap") == Some(n.as_str())))
            && unit.is_none_or(|u| d.identity.unit.as_deref() == Some(u))
    })
}

/// Listens on the started system's serial console, in the background, and
/// sends `SystemReady` once it says it is ready. Gives up quietly after
/// [`listen`]: then the end screen just stays as it is.
pub fn watch(names: Vec<String>, unit: Option<String>, events: Sender<Event>) {
    let listen = listen();
    if listen.is_zero() {
        return;
    }
    std::thread::spawn(move || {
        let until = Instant::now() + listen;
        while Instant::now() < until {
            let Some(device) = system(&names, unit.as_deref()) else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            let Some(Some(port)) = orchard_usb::serial_ports(std::slice::from_ref(&device)).into_iter().next() else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            let mut tty = match orchard_remote::serial::Tty::open(&port) {
                Ok(tty) => tty,
                Err(_) => {
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
            };
            let mut seen: Vec<u8> = Vec::new();
            while Instant::now() < until {
                use orchard_remote::serial::Wire;
                let step = (Instant::now() + Duration::from_secs(2)).min(until);
                match tty.receive(step) {
                    Ok(bytes) => {
                        seen.extend_from_slice(&bytes);
                        if said(&seen) {
                            orchard_cache::note!("{} timing: the system says it is ready", crate::install::stamp());
                            let _ = events.send(Event::SystemReady);
                            return;
                        }
                        // Only the tail can still begin the line.
                        let keep = seen.len().saturating_sub(LINE.len());
                        seen.drain(..keep);
                    }
                    // Nothing in time is not an error; a port that went away is reopened.
                    Err(_) if Instant::now() >= step => {}
                    Err(_) => break,
                }
            }
        }
        orchard_cache::note!("ready: the system didn't say it is ready within {} s", listen.as_secs());
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_line_is_found_among_the_consoles_other_output() {
        assert!(super::said(b"\r\nomarchy login: ORCHARD READY 1a2b\r\n"));
        assert!(!super::said(b"ORCHARD READ"));
    }
}
