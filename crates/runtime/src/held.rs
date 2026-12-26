//! The devices a run holds, so that only one piece of work touches a
//! device (`orchard_cache::lock`, shared with the boot commands).
//!
//! A device in DFU mode is taken before the flow hears of it, and one the
//! flow takes up in another mode (running iOS, in recovery mode) before
//! anything is done to it. It is kept for the flow's device at its USB
//! port, through its modes and while it is briefly gone between them, and
//! let go when the flow has dropped it, or waits for the user's board to
//! take it into pwned DFU mode (`Flow::holds`). A window that is only open
//! holds nothing. A device that other work holds is left to it until it is
//! free.
use orchard_cache::lock::{self, Lock};
use orchard_cache::Code;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Default)]
pub struct Held {
    /// Where the lock files are; None: the lock's own place.
    dir: Option<PathBuf>,
    locks: BTreeMap<String, Lock>,
    /// Ports whose lock could not be used, each reported once.
    unusable: BTreeSet<String>,
    /// Ports of devices the flow took up that other work turned out to
    /// hold: left to it, in any mode, until it lets go.
    elsewhere: BTreeSet<String>,
}

/// What one look at USB gave.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Look {
    /// Ports with a device that other work holds, and who holds it where
    /// that is known (`(pid 12: orchard load)`): the flow doesn't hear of
    /// them.
    pub in_use: Vec<(String, String)>,
    /// Locks that could not be used; the run goes on without them.
    pub problems: Vec<String>,
}

/// What taking up a device gave.
#[derive(Debug, PartialEq, Eq)]
pub enum Adopted {
    /// Held, or worked on without a lock where none can be had: why, said
    /// once.
    Held(Option<String>),
    /// Other work holds it: the lock's refusal as it reads, its hint on a
    /// line of its own. Nothing may be done to the device.
    InUse(String),
}

impl Held {
    #[cfg(test)]
    pub(crate) fn in_dir(dir: &std::path::Path) -> Held {
        Held { dir: Some(dir.to_owned()), ..Held::default() }
    }

    fn acquire(&self, port: &str) -> orchard_cache::Result<Lock> {
        match &self.dir {
            Some(dir) => Lock::acquire_in(dir, port),
            None => Lock::acquire(port),
        }
    }

    /// The ports of devices left to other work, to look at again
    /// ([`Held::look`]) while their device is on USB.
    pub fn elsewhere(&self) -> impl Iterator<Item = &str> {
        self.elsewhere.iter().map(String::as_str)
    }

    /// Takes the devices at `ports` (in DFU mode, or left to other work),
    /// keeps the one the flow works on (`working_at`: its port), and lets
    /// go of every other.
    pub fn look(&mut self, ports: &[&str], working_at: Option<&str>) -> Look {
        self.locks.retain(|port, _| ports.contains(&port.as_str()) || working_at == Some(port.as_str()));
        let mut look = Look::default();
        for port in ports {
            if self.locks.contains_key(*port) {
                continue;
            }
            match self.acquire(port) {
                Ok(mut lock) => {
                    // The session that works on the device continues it.
                    let _ = lock.offer(self.dir.as_deref());
                    self.locks.insert((*port).to_owned(), lock);
                    self.elsewhere.remove(*port);
                }
                Err(e) if e.code == Code::Locked => {
                    look.in_use.push(((*port).to_owned(), lock::holder(&e).to_owned()));
                }
                // No lock to be had, such as a directory that is not ours to
                // write: the device is worked on without one.
                Err(e) => {
                    self.elsewhere.remove(*port);
                    if self.unusable.insert((*port).to_owned()) {
                        look.problems.push(format!("device lock: {e}"));
                    }
                }
            }
        }
        look
    }

    /// Takes the device the flow takes up outside DFU mode (running iOS,
    /// in recovery mode, an install system or the companion found running),
    /// before anything is done to it. One that other work holds is refused,
    /// and left to it from then on.
    pub fn adopt(&mut self, port: &str) -> Adopted {
        if self.locks.contains_key(port) || self.unusable.contains(port) {
            return Adopted::Held(None);
        }
        match self.acquire(port) {
            Ok(mut lock) => {
                let _ = lock.offer(self.dir.as_deref());
                self.locks.insert(port.to_owned(), lock);
                self.elsewhere.remove(port);
                Adopted::Held(None)
            }
            Err(e) if e.code == Code::Locked => {
                self.elsewhere.insert(port.to_owned());
                Adopted::InUse(e.to_string())
            }
            Err(e) => {
                self.unusable.insert(port.to_owned());
                Adopted::Held(Some(format!("device lock: {e}")))
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("orchard-held-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Whether other work could take the device: asked as another process
    /// would, since this one continues a lock it holds itself.
    pub(crate) fn free(dir: &std::path::Path, port: &str) -> bool {
        // No lock file yet: nobody has ever held it.
        match std::fs::File::options().read(true).write(true).open(dir.join(format!("{port}.lock"))) {
            Ok(file) => file.try_lock().is_ok(),
            Err(_) => true,
        }
    }

    /// Free within a moment: another test's child holds a copy of a
    /// released lock between its fork and its exec.
    pub(crate) fn freed(dir: &std::path::Path, port: &str) -> bool {
        (0..200).any(|_| {
            free(dir, port) || {
                std::thread::sleep(std::time::Duration::from_millis(20));
                false
            }
        })
    }

    #[test]
    fn a_device_is_held_from_dfu_through_its_modes_and_let_go_after() {
        let dir = scratch("modes");
        let mut held = Held::in_dir(&dir);
        // Connected, running iOS: a window that is only open holds nothing.
        assert_eq!(held.look(&[], None), Look::default());
        assert!(freed(&dir, "0x1"));
        // In DFU mode: taken before the flow hears of it.
        assert_eq!(held.look(&["0x1"], None), Look::default());
        assert!(!free(&dir, "0x1"));
        // The flow works on it: kept in Pongo and m1n1, and while it is
        // gone from USB between two modes.
        for _ in 0..3 {
            assert_eq!(held.look(&[], Some("0x1")), Look::default());
            assert!(!free(&dir, "0x1"));
        }
        // The flow dropped it and it is not in DFU mode: let go.
        held.look(&[], None);
        assert!(freed(&dir, "0x1"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_device_other_work_holds_is_named_with_its_holder_and_taken_when_free() {
        let dir = scratch("in-use");
        let other = Lock::acquire_in(&dir, "0x1").unwrap();
        let note = std::fs::read_to_string(dir.join("0x1.lock")).unwrap();
        let mut held = Held::in_dir(&dir);
        let look = held.look(&["0x1", "0x2"], None);
        assert_eq!(look.in_use, [("0x1".to_owned(), format!("({note})"))]);
        assert!(look.problems.is_empty());
        // The free one was taken all the same.
        assert!(!free(&dir, "0x2"));
        drop(other);
        // Taken as soon as the other's lock is gone.
        let taken = (0..200).any(|_| {
            held.look(&["0x1", "0x2"], None) == Look::default() || {
                std::thread::sleep(std::time::Duration::from_millis(20));
                false
            }
        });
        assert!(taken && !free(&dir, "0x1"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_device_found_running_is_taken_when_the_flow_takes_it_up() {
        let dir = scratch("adopt");
        let mut held = Held::in_dir(&dir);
        assert_eq!(held.adopt("0x1"), Adopted::Held(None));
        assert!(!free(&dir, "0x1"));
        assert_eq!(held.look(&[], Some("0x1")), Look::default());
        assert!(!free(&dir, "0x1"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_device_other_work_holds_is_refused_when_taken_up_and_left_to_it_until_free() {
        let dir = scratch("refused");
        let other = Lock::acquire_in(&dir, "3-3").unwrap();
        let note = std::fs::read_to_string(dir.join("3-3.lock")).unwrap();
        let mut held = Held::in_dir(&dir);
        // The lock's own refusal: who holds it, and its hint.
        let refusal = format!("the device at 3-3 is in use by another orchard ({note})\nwait for it to finish, or stop it");
        assert_eq!(held.adopt("3-3"), Adopted::InUse(refusal.clone()));
        // Refused every time it is taken up again, never taken from the other.
        assert_eq!(held.adopt("3-3"), Adopted::InUse(refusal));
        assert!(!free(&dir, "3-3") && held.elsewhere().eq(["3-3"]));
        // Left to the other work in any mode: listed as in use.
        let ports: Vec<String> = held.elsewhere().map(str::to_owned).collect();
        let ports: Vec<&str> = ports.iter().map(String::as_str).collect();
        assert_eq!(held.look(&ports, None).in_use, [("3-3".to_owned(), format!("({note})"))]);
        drop(other);
        // Free again: taken, and no longer left to anyone.
        let taken = (0..200).any(|_| {
            held.look(&ports, None) == Look::default() || {
                std::thread::sleep(std::time::Duration::from_millis(20));
                false
            }
        });
        assert!(taken && held.elsewhere().next().is_none());
        assert_eq!(held.adopt("3-3"), Adopted::Held(None));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
