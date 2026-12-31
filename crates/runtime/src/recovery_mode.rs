//! The two things the installer asks of a device in recovery mode during the
//! guided run into DFU mode (orchard_flow::recovery): to start normally
//! (auto-boot, set as soon as the device is seen in recovery mode and again
//! at Start), and to restart while the user holds the buttons.
//! The same commands the recovery-dfu session used with irecovery.
//! `orchard recovery auto-boot` sets auto-boot with the same code
//! ([`set_auto_boot`]).
use orchard_flow::{DeviceId, Event};
use orchard_usb::recovery::Recovery;
use orchard_usb::{Kind, Sent};
use std::sync::mpsc::Sender;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(5);

/// The device `id` in recovery mode on USB.
fn open(id: &DeviceId) -> Result<Recovery, String> {
    let listed = orchard_usb::list().map_err(|e| e.to_string())?;
    let device = listed
        .iter()
        .find(|d| d.mode == orchard_usb::Mode::Recovery && d.identity.ecid.as_deref().is_some_and(|e| crate::ecid_key(e) == id.0))
        .ok_or_else(|| "the device is no longer in recovery mode".to_owned())?;
    Recovery::open(device).map_err(|e| e.to_string())
}

/// How long a new auto-boot setting holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    /// Saved: it holds across restarts.
    Saved,
    /// iBoot rejected `saveenv`, as iOS 18's iBoot does: the setting holds
    /// until the device next restarts.
    UntilRestart,
}

/// Sets auto-boot to `on` and saves it, with `run` sending one iBoot
/// command. A rejected `saveenv` is not a failure: the setting is in place
/// for now (Kept::UntilRestart). A failure names the command.
pub fn set_auto_boot(
    mut run: impl FnMut(&str) -> Result<Sent, orchard_usb::Error>,
    on: bool,
) -> Result<Kept, orchard_usb::Error> {
    let named = |command: &str, mut e: orchard_usb::Error| {
        e.detail = format!("{command}: {}", e.detail);
        e
    };
    let set = if on { "setenv auto-boot true" } else { "setenv auto-boot false" };
    run(set).map_err(|e| named(set, e))?;
    match run("saveenv") {
        Ok(_) => Ok(Kept::Saved),
        Err(e) if e.kind == Kind::Stall => Ok(Kept::UntilRestart),
        Err(e) => Err(named("saveenv", e)),
    }
}

/// Entering recovery by software leaves auto-boot off: set it back on and
/// save it, so a run given up starts the system instead of recovery again.
fn prepare(id: &DeviceId) -> Result<(), String> {
    let mut recovery = open(id)?;
    let kept = set_auto_boot(|c| recovery.command(c, TIMEOUT), true).map_err(|e| e.to_string())?;
    if kept == Kept::UntilRestart {
        orchard_cache::note!("{} recovery: saveenv rejected; auto-boot holds until the next restart", crate::install::stamp());
    }
    Ok(())
}

/// The restart. iBoot may be gone before it answers: that is the restart
/// going through, not a failure (Sent::Unconfirmed).
fn restart(id: &DeviceId) -> Result<(), String> {
    open(id)?.command("reboot", TIMEOUT).map(|_| ()).map_err(|e| format!("reboot: {e}"))
}

/// Carries out `prepare` or `restart` on its own thread; a failure comes back
/// as Event::RecoveryFailed.
pub fn spawn(id: DeviceId, restart_it: bool, events: Sender<Event>) {
    std::thread::spawn(move || {
        let done = if restart_it { restart(&id) } else { prepare(&id) };
        let what = if restart_it { "restart" } else { "prepare" };
        match done {
            Ok(()) => orchard_cache::note!("{} recovery: {what} sent", crate::install::stamp()),
            Err(why) => {
                orchard_cache::note!("{} recovery: {what} failed: {why}", crate::install::stamp());
                let _ = events.send(Event::RecoveryFailed(why));
            }
        }
    });
}

/// The restart sent before the program ends (Quit in recovery mode): waited
/// for, at most `most`, so that the run doesn't end before it went out.
pub fn restart_before_quit(id: DeviceId, most: Duration) {
    let (done, sent) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        match restart(&id) {
            Ok(()) => orchard_cache::note!("{} recovery: restart sent", crate::install::stamp()),
            Err(why) => orchard_cache::note!("{} recovery: restart failed: {why}", crate::install::stamp()),
        }
        let _ = done.send(());
    });
    let _ = sent.recv_timeout(most);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failure(kind: Kind) -> orchard_usb::Error {
        orchard_usb::Error { action: "recovery command", kind, detail: "the device rejected the request".into() }
    }

    /// Runs set_auto_boot against a device that answers `saveenv` with
    /// `saveenv`, and returns the outcome and the commands sent.
    fn run(on: bool, saveenv: Result<Sent, orchard_usb::Error>) -> (Result<Kept, orchard_usb::Error>, Vec<String>) {
        let mut sent = Vec::new();
        let kept = set_auto_boot(
            |c| {
                sent.push(c.to_owned());
                if c == "saveenv" { saveenv.clone() } else { Ok(Sent::Acknowledged) }
            },
            on,
        );
        (kept, sent)
    }

    #[test]
    fn sets_and_saves_auto_boot() {
        let (kept, sent) = run(true, Ok(Sent::Acknowledged));
        assert_eq!(kept.unwrap(), Kept::Saved);
        assert_eq!(sent, ["setenv auto-boot true", "saveenv"]);
        assert_eq!(run(false, Ok(Sent::Acknowledged)).1, ["setenv auto-boot false", "saveenv"]);
    }

    #[test]
    fn a_rejected_saveenv_holds_until_the_next_restart() {
        assert_eq!(run(true, Err(failure(Kind::Stall))).0.unwrap(), Kept::UntilRestart);
        let (kept, _) = run(true, Err(failure(Kind::Disconnected)));
        assert!(kept.unwrap_err().detail.starts_with("saveenv: "));
    }
}
