//! The launcher's device side: starts m1n1 on the device in DFU, lists the
//! boot entries it reads from the device, and starts the chosen one. Holds
//! m1n1's proxy between the two. Everything it learns goes to the flow.
use crate::exec::Executor;
use orchard_flow::{Device, Entry, Event};
use orchard_usb::boot_manager::BootManager;
use std::sync::mpsc::{self, Sender};

pub enum Job {
    /// Start m1n1 and have it start the installed system by itself; where
    /// it can't, list the entries.
    Start(Device),
    /// Start m1n1 and list the entries.
    List(Device),
    /// The device waits in m1n1's proxy already (an earlier start ended
    /// there): list the entries through the m1n1 that runs. The port of
    /// the device the flow took up, where it is known: no other device in
    /// a proxy is opened or restarted in its place.
    Parked(Option<String>),
    /// Start this entry.
    Boot(String),
    /// Nothing is started after all: the device, if m1n1 holds it listed,
    /// restarts into its own system; the sender hears when that is out.
    Leave(Sender<()>),
}

pub fn spawn(executor: Executor, events: Sender<Event>) -> Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    std::thread::spawn(move || {
        let mut manager: Option<BootManager> = None;
        for job in rx {
            let result = match job {
                Job::Start(device) => start(&executor, &device).map(|started| match started {
                    Started::ByItself { picker } => {
                        let _ = events.send(Event::StartsByItself { picker });
                    }
                    Started::Listed(m, entries) => manager = listed(m, entries, &events),
                }),
                Job::List(device) => list(&executor, &device).map(|(m, entries)| manager = listed(m, entries, &events)),
                Job::Parked(port) => parked(orchard_usb::list().map_err(|e| e.to_string()), port.as_deref()).map(|(m, entries)| manager = listed(m, entries, &events)),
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
                        let result = command.map_err(|e| e.to_string()).and_then(|()| {
                            orchard_cache::note!("{} launcher: start command sent for {id}", crate::install::stamp());
                            let _ = events.send(Event::EntryStarted);
                            m.started().map_err(|e| e.to_string()).map(|()| {
                                orchard_cache::note!("{} launcher: m1n1 answered after {:.1}s", crate::install::stamp(), sent.elapsed().as_secs_f64());
                            })
                        });
                        // m1n1 stayed in its proxy: the device goes back to its own system.
                        if result.is_err() {
                            restart(m);
                            manager = None;
                        }
                        result.map_err(|e| format!("{e}; the device restarts into its own system"))
                    }
                    None => Err("m1n1 is not running".into()),
                },
                Job::Leave(done) => {
                    if let Some(mut m) = manager.take() {
                        restart(&mut m);
                    }
                    let _ = done.send(());
                    Ok(())
                }
            };
            if let Err(e) = result {
                orchard_cache::note!("launcher: {e}");
                let _ = events.send(Event::ChainFailed(e));
            }
        }
    });
    tx
}

/// The entries go to the flow. With nothing to start the device goes back to
/// its own system rather than waiting in m1n1's proxy.
fn listed(mut manager: BootManager, entries: Vec<Entry>, events: &Sender<Event>) -> Option<BootManager> {
    let kept = match entries.is_empty() {
        true => {
            restart(&mut manager);
            None
        }
        false => Some(manager),
    };
    let _ = events.send(Event::EntriesListed(entries));
    kept
}

/// What became of a start left to m1n1.
enum Started {
    /// m1n1 goes on without the computer: it starts the system, or its boot
    /// picker (`picker`) waits for a choice on the device.
    ByItself { picker: bool },
    /// m1n1 waits for the computer instead.
    Listed(BootManager, Vec<Entry>),
}

/// m1n1 started and left alone, as at power-on. Only where it comes back to
/// its proxy without a picker (nothing is installed, or it is a build that
/// doesn't start by itself) are the entries read, for the computer to go on.
fn start(executor: &Executor, device: &Device) -> Result<Started, String> {
    let Some(usb) = crate::chain::start_by_itself(executor, device).map_err(|e| e.to_string())? else {
        eprintln!("{} launcher: m1n1 starts the system by itself", crate::install::stamp());
        return Ok(Started::ByItself { picker: false });
    };
    if orchard_usb::m1n1::Proxy::open(&usb).is_ok_and(|mut proxy| orchard_usb::boot_manager::picking(&mut proxy)) {
        eprintln!("{} launcher: m1n1's boot picker is open on the device", crate::install::stamp());
        return Ok(Started::ByItself { picker: true });
    }
    eprintln!("{} launcher: m1n1 waits for the computer; reading the entries", crate::install::stamp());
    from_proxy(&usb).map(|(manager, entries)| Started::Listed(manager, entries))
}

/// m1n1 up, storage up, the entries that can boot (in BLS order). Where
/// m1n1 came up but the entries can't be read or none can start, the device
/// is restarted into its own system and the reason says which m1n1 it was.
fn list(executor: &Executor, device: &Device) -> Result<(BootManager, Vec<Entry>), String> {
    let usb = crate::chain::start_m1n1(executor, device).map_err(|e| e.to_string())?;
    from_proxy(&usb)
}

/// The entries of the one device that waits in m1n1's proxy, read through
/// the m1n1 that runs there (m1n1 tells no ECID: with two of them there
/// is no saying which one the run is for). Where they can't be read or
/// none can start, the device restarts into its own system, and the
/// launch goes on from there with an m1n1 of its own.
fn parked(listed: Result<Vec<orchard_usb::Device>, String>, port: Option<&str>) -> Result<(BootManager, Vec<Entry>), String> {
    let usb = the_parked(&listed?, port)?;
    orchard_cache::note!("{} launcher: the device waits in m1n1's proxy; reading the entries", crate::install::stamp());
    list_connected(&usb, Some("the m1n1 already running")).map_err(|e| {
        restart_at(&usb);
        format!("{e}; the device restarts into its own system")
    })
}

/// The device in m1n1's proxy among `listed`: the one at `port` (the
/// flow's device, which this run holds), or where no port is known the
/// only one there is.
fn the_parked(listed: &[orchard_usb::Device], port: Option<&str>) -> Result<orchard_usb::Device, String> {
    let mut there = listed.iter().filter(|d| d.mode == orchard_usb::Mode::M1n1 && port.is_none_or(|port| d.location == port));
    match (there.next(), there.next()) {
        (Some(one), None) => Ok(one.clone()),
        (None, _) => Err("the device is no longer in m1n1's proxy".into()),
        (Some(_), Some(_)) => Err("more than one device waits in m1n1's proxy: unplug the others".into()),
    }
}

/// The entries of a device this run brought to m1n1's proxy.
fn from_proxy(usb: &orchard_usb::Device) -> Result<(BootManager, Vec<Entry>), String> {
    list_connected(usb, crate::ibss::chosen_m1n1().as_deref()).map_err(|e| {
        restart_at(usb);
        format!("{e}; the device restarts into its own system")
    })
}

/// Restarts a device in m1n1's proxy into its own system, as far as it
/// answers (the restart sends no answer).
pub fn restart(manager: &mut BootManager) {
    match manager.reboot() {
        Ok(()) => orchard_cache::note!("{} launcher: restarting the device from m1n1", crate::install::stamp()),
        Err(e) => orchard_cache::note!("{} launcher: m1n1 did not take the restart: {e}", crate::install::stamp()),
    }
}

/// [`restart`] on a device running m1n1, through a proxy of its own.
pub fn restart_at(usb: &orchard_usb::Device) {
    match orchard_usb::m1n1::Proxy::open(usb).and_then(|mut proxy| proxy.reboot()) {
        Ok(()) => orchard_cache::note!("{} launcher: restarting the device from m1n1", crate::install::stamp()),
        Err(e) => orchard_cache::note!("{} launcher: m1n1 did not take the restart: {e}", crate::install::stamp()),
    }
}

/// Read boot entries from a device already running m1n1. `m1n1`: where the
/// m1n1 this run sent came from, for the reason when none can start.
pub fn list_connected(usb: &orchard_usb::Device, m1n1: Option<&str>) -> Result<(BootManager, Vec<Entry>), String> {
    let proxy = orchard_usb::m1n1::Proxy::open(usb).map_err(|e| e.to_string())?;
    let mut manager = BootManager::new(proxy).map_err(|e| e.to_string())?;
    let mut entries = bootable(&mut manager, m1n1)?;
    // An installed system has been reported as "nothing to start" right
    // after m1n1 came up, while the same calls a minute later listed it
    // (tools#117): look once more before saying nothing is installed.
    if entries.is_empty() {
        orchard_cache::note!("{} launcher: no entry to start on the first look; reading the storage again", crate::install::stamp());
        std::thread::sleep(std::time::Duration::from_secs(2));
        entries = bootable(&mut manager, m1n1)?;
    }
    Ok((manager, entries))
}

/// The storage brought up and the entries that can boot, with what m1n1
/// answered in the run log. `m1n1`: where the m1n1 that read them came from.
fn bootable(manager: &mut BootManager, m1n1: Option<&str>) -> Result<Vec<Entry>, String> {
    manager.storage_init().map_err(|e| e.to_string())?;
    // A device with no boot partition has nothing installed: m1n1 says so
    // as an error ("Expected exactly one XBOOTLDR boot partition, found 0"),
    // which is no failed start.
    let listed = match manager.entries() {
        Err(e) if nothing_installed(&e.to_string()) => {
            orchard_cache::note!("{} launcher: m1n1 found no boot partition: {e}", crate::install::stamp());
            Vec::new()
        }
        other => other.map_err(|e| e.to_string())?,
    };
    for entry in &listed {
        orchard_cache::note!("{} launcher: entry {} {}", crate::install::stamp(), entry.id, if entry.problems.is_empty() { "ok".to_owned() } else { entry.problems.join("; ") });
    }
    startable(&listed, m1n1)
}

/// The entries that can start. Entries that are there but none can start is
/// no "nothing installed": the reason names each one's problems, and the m1n1
/// that read them.
fn startable(listed: &[orchard_usb::boot_manager::Entry], m1n1: Option<&str>) -> Result<Vec<Entry>, String> {
    let entries: Vec<Entry> = listed
        .iter()
        .filter(|e| e.problems.is_empty())
        .map(|e| Entry { title: e.title().to_owned(), kernel: e.get("version").unwrap_or_default().to_owned(), default: e.default(), id: e.id.clone() })
        .collect();
    if entries.is_empty() && !listed.is_empty() {
        let each: Vec<String> = listed.iter().map(|e| format!("{}: {}", e.id, e.problems.join(", "))).collect();
        let which = m1n1.map_or_else(|| "the m1n1 running on the device".to_owned(), |from| format!("m1n1 ({from})"));
        let old = listed.iter().any(|e| e.problems.iter().any(|p| p == "architecture is not aa64"));
        return Err(format!(
            "{which} found {} boot entr{} and can start none: {}{}",
            listed.len(),
            if listed.len() == 1 { "y" } else { "ies" },
            each.join("; "),
            if old { ". That m1n1 predates 32-bit entries" } else { "" }
        ));
    }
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

    /// A launch from the proxy goes to the one device m1n1 holds there:
    /// none, or two of them, is said and nothing is opened.
    #[test]
    fn the_parked_device_is_the_only_one_in_the_proxy() {
        use orchard_usb::Mode;
        let device = |mode, location: &str| orchard_usb::Device { mode, system: None, location: location.into(), address: 1, product: None, identity: Default::default(), approval_pending: false };
        let one = [device(Mode::Normal, "0x1"), device(Mode::M1n1, "0x2"), device(Mode::Dfu, "0x3")];
        assert_eq!(the_parked(&one, None).unwrap().location, "0x2");
        assert!(the_parked(&one[..1], None).unwrap_err().contains("no longer in m1n1's proxy"));
        let two = [device(Mode::M1n1, "0x2"), device(Mode::M1n1, "0x4")];
        assert!(the_parked(&two, None).unwrap_err().contains("more than one"));
        assert!(parked(Err("USB can't be listed".into()), None).is_err_and(|e| e == "USB can't be listed"));
        // The flow's device by its port: never the other one in a proxy,
        // and none where it has left.
        assert_eq!(the_parked(&two, Some("0x4")).unwrap().location, "0x4");
        assert!(the_parked(&two, Some("0x9")).unwrap_err().contains("no longer in m1n1's proxy"));
        assert!(the_parked(&one, Some("0x1")).is_err(), "at its port, but not in the proxy");
    }

    #[test]
    fn entries_none_can_start_say_why_and_which_m1n1() {
        let listed = orchard_usb::boot_manager::parse(
            "contract 1\nentry omarchy-a-1-6.12.0\ntitle Omarchy A\nproblem architecture is not aa64\nentry dev-omarchy-a-1-6.12.0-x\ntitle Dev\nproblem architecture is not aa64\n",
        )
        .unwrap();
        let e = startable(&listed, Some("Orchard's published build")).unwrap_err();
        assert!(e.starts_with("m1n1 (Orchard's published build) found 2 boot entries and can start none: omarchy-a-1-6.12.0: architecture is not aa64; dev-"), "{e}");
        assert!(e.ends_with("That m1n1 predates 32-bit entries"), "{e}");
        assert_eq!(startable(&[], None).unwrap(), Vec::new(), "nothing installed is no failure");
        let ok = orchard_usb::boot_manager::parse("contract 1\nentry a\ntitle A\nentry b\nproblem kernel missing\n").unwrap();
        assert_eq!(startable(&ok, None).unwrap().len(), 1, "one that starts is enough");
    }

    #[test]
    fn no_boot_partition_is_nothing_installed_and_other_answers_are_failures() {
        assert!(nothing_installed("m1n1 boot manager: Expected exactly one XBOOTLDR boot partition, found 0"));
        assert!(!nothing_installed("m1n1 boot manager: Expected exactly one XBOOTLDR boot partition, found 2"));
        assert!(!nothing_installed("m1n1 could not list the boot entries"));
    }
}
