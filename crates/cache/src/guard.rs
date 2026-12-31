//! One switch below everything that reads from the network: once a demo is
//! on, nothing in this crate opens a connection (every download and
//! every remote read of orchard's goes through [`crate::http::agent`] or
//! asks here). A demo plays its downloads from a script; whatever asks for
//! a real one then is a mistake, and hears so with the place that asked.
//! Files on this computer, the cache included, are read as ever.
use crate::{Code, Error, Result};
use std::sync::atomic::{AtomicBool, Ordering};

static DEMO: AtomicBool = AtomicBool::new(false);

/// A demo is on from here: for the rest of the process, the network is
/// refused. Set before anything else runs; there is no way back.
pub fn seal_for_demo() {
    DEMO.store(true, Ordering::SeqCst);
}

/// Whether a demo sealed the network.
pub fn sealed() -> bool {
    DEMO.load(Ordering::SeqCst)
}

/// Refuses while a demo is on, naming what was asked for and the caller.
#[track_caller]
pub fn refuse(what: &str) -> Result<()> {
    if !sealed() {
        return Ok(());
    }
    let at = std::panic::Location::caller();
    Err(Error::new(Code::Refused, format!("a demo is running: {what} is not done (asked at {}:{})", at.file(), at.line())))
}

#[cfg(test)]
mod tests {
    /// Unsealed, nothing is refused (sealing is for the whole process, so
    /// it is tried in a process of its own: crates/runtime/tests/sealed.rs).
    #[test]
    fn nothing_is_refused_before_a_demo() {
        assert!(!super::sealed() && super::refuse("a download").is_ok());
    }
}
