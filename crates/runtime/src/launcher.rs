//! The launcher's device side: starts m1n1 on the device in DFU, lists the
//! boot entries it reads from the device, and starts the chosen one. Holds
//! m1n1's proxy between the two. Everything it learns goes to the flow.
use crate::exec::Executor;
use orchard_flow::{Device, Entry, Event};
use orchard_usb::boot_manager::BootManager;
use std::sync::mpsc::{self, Sender};

pub enum Job {
    /// Start m1n1 and list the entries.
    List(Device),
    /// Start this entry.
    Boot(String),
}

pub fn spawn(executor: Executor, events: Sender<Event>) -> Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    std::thread::spawn(move || {
        let mut manager: Option<BootManager> = None;
        for job in rx {
            let result = match job {
                Job::List(device) => list(&executor, &device).map(|(m, entries)| {
                    manager = Some(m);
                    let _ = events.send(Event::EntriesListed(entries));
                }),
                Job::Boot(id) => match manager.as_mut() {
                    Some(m) => {
                        // Once the command is out, m1n1 loads and starts the entry
                        // by itself, also when Orchard quits (m1n1 keeps going
                        // without the computer): Done right away. m1n1's answer,
                        // after loading, still reports a failure while the
                        // window is open.
                        // Started only once the command is all out (the entry's
                        // name in m1n1's memory, then the call): `orchard
                        // launch` ends on EntryStarted, and quitting mid-command
                        // left m1n1 in its proxy with a black screen.
                        let sent = std::time::Instant::now();
                        let handoff = crate::handoff::begin();
                        let command = m.send_start(&id);
                        drop(handoff);
                        command.map_err(|e| e.to_string()).and_then(|()| {
                            eprintln!("{} launcher: start command sent for {id}", crate::install::stamp());
                            let _ = events.send(Event::EntryStarted);
                            m.started().map_err(|e| e.to_string()).map(|()| {
                                eprintln!("{} launcher: m1n1 answered after {:.1}s", crate::install::stamp(), sent.elapsed().as_secs_f64());
                            })
                        })
                    }
                    None => Err("m1n1 is not running".into()),
                },
            };
            if let Err(e) = result {
                eprintln!("launcher: {e}");
                let _ = events.send(Event::ChainFailed(e));
            }
        }
    });
    tx
}

/// m1n1 up, storage up, the entries that can boot (in BLS order).
fn list(executor: &Executor, device: &Device) -> Result<(BootManager, Vec<Entry>), String> {
    let usb = crate::chain::start_m1n1(executor, device).map_err(|e| e.to_string())?;
    list_connected(&usb)
}

/// Read boot entries from a device already running m1n1.
pub fn list_connected(usb: &orchard_usb::Device) -> Result<(BootManager, Vec<Entry>), String> {
    let proxy = orchard_usb::m1n1::Proxy::open(usb).map_err(|e| e.to_string())?;
    let mut manager = BootManager::new(proxy).map_err(|e| e.to_string())?;
    let mut entries = bootable(&mut manager)?;
    // An installed system has been reported as "nothing to start" right
    // after m1n1 came up, while the same calls a minute later listed it
    // (tools#117): look once more before saying nothing is installed.
    if entries.is_empty() {
        eprintln!("{} launcher: no entry to start on the first look; reading the storage again", crate::install::stamp());
        std::thread::sleep(std::time::Duration::from_secs(2));
        entries = bootable(&mut manager)?;
    }
    Ok((manager, entries))
}

/// The storage brought up and the entries that can boot, with what m1n1
/// answered in the run log.
fn bootable(manager: &mut BootManager) -> Result<Vec<Entry>, String> {
    manager.storage_init().map_err(|e| e.to_string())?;
    // A device with no boot partition has nothing installed: m1n1 says so
    // as an error ("Expected exactly one XBOOTLDR boot partition, found 0"),
    // which is no failed start.
    let listed = match manager.entries() {
        Err(e) if nothing_installed(&e.to_string()) => {
            eprintln!("{} launcher: m1n1 found no boot partition: {e}", crate::install::stamp());
            Vec::new()
        }
        other => other.map_err(|e| e.to_string())?,
    };
    for entry in listed.iter().filter(|e| !e.problems.is_empty()) {
        eprintln!("{} launcher: entry {} left out: {}", crate::install::stamp(), entry.id, entry.problems.join("; "));
    }
    let entries: Vec<Entry> = listed
        .into_iter()
        .filter(|e| e.problems.is_empty())
        .map(|e| Entry {
            title: e.title().to_owned(),
            kernel: e.get("version").unwrap_or_default().to_owned(),
            default: e.default(),
            id: e.id,
        })
        .collect();
    eprintln!("{} launcher: {} entries to start: {}", crate::install::stamp(), entries.len(), entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>().join(", "));
    Ok(entries)
}

/// Whether m1n1's answer to listing the entries means the device has no
/// boot partition at all.
fn nothing_installed(answer: &str) -> bool {
    answer.contains("boot partition, found 0")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_boot_partition_is_nothing_installed_and_other_answers_are_failures() {
        assert!(nothing_installed("m1n1 boot manager: Expected exactly one XBOOTLDR boot partition, found 0"));
        assert!(!nothing_installed("m1n1 boot manager: Expected exactly one XBOOTLDR boot partition, found 2"));
        assert!(!nothing_installed("m1n1 could not list the boot entries"));
    }
}
