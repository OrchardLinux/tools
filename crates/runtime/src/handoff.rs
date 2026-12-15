//! Whether a start is being handed to the device right now: from the first
//! byte sent (the exploit tool, iBSS, Pongo) until the boot command is all
//! out (Pongo's `bootm`, m1n1's start of an entry). Quitting then leaves the
//! device stuck halfway, so the window refuses to quit (and "Restart to
//! update" waits) while [`busy`] says so.
use std::sync::atomic::{AtomicUsize, Ordering};

static UNDER_WAY: AtomicUsize = AtomicUsize::new(0);

/// Held for as long as a hand-off runs; dropped, also on an error or a
/// panic, it ends.
#[must_use = "the hand-off ends when the guard is dropped"]
pub struct Guard(());

/// A hand-off starts now.
pub fn begin() -> Guard {
    UNDER_WAY.fetch_add(1, Ordering::SeqCst);
    Guard(())
}

impl Drop for Guard {
    fn drop(&mut self) {
        UNDER_WAY.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Whether any hand-off is under way.
pub fn busy() -> bool {
    UNDER_WAY.load(Ordering::SeqCst) > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hand_off_is_busy_until_its_guard_is_dropped_also_on_an_error() {
        let before = UNDER_WAY.load(Ordering::SeqCst);
        let outer = begin();
        assert!(busy());
        let failing = || -> Result<(), &'static str> {
            let _inner = begin();
            Err("palera1n failed")
        };
        assert!(failing().is_err());
        assert_eq!(UNDER_WAY.load(Ordering::SeqCst), before + 1, "the failed one ended");
        drop(outer);
        assert_eq!(UNDER_WAY.load(Ordering::SeqCst), before);
    }
}
