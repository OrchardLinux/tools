//! One switch below everything that talks to USB: once a demo is on,
//! nothing in this crate lists, opens, resets or switches a device. A demo
//! plays its devices from a script; whatever asks for a real one then is a
//! mistake, and hears so with the place that asked.
use crate::error::{Error, Fault, Kind};
use std::sync::atomic::{AtomicBool, Ordering};

static DEMO: AtomicBool = AtomicBool::new(false);

/// A demo is on from here: for the rest of the process, USB is refused.
/// Set before anything else runs; there is no way back.
pub fn seal_for_demo() {
    DEMO.store(true, Ordering::SeqCst);
}

/// Whether a demo sealed USB.
pub fn sealed() -> bool {
    DEMO.load(Ordering::SeqCst)
}

/// What a refusal says: what was asked, and from where.
pub fn refusal(what: &str, asked_at: &std::panic::Location<'_>) -> String {
    format!("a demo is running: {what} is not done (asked at {}:{})", asked_at.file(), asked_at.line())
}

/// Refuses while a demo is on, naming the caller.
#[track_caller]
pub(crate) fn fault(what: &str) -> Result<(), Fault> {
    match sealed() {
        true => Err(Fault::new(Kind::Unsupported, refusal(what, std::panic::Location::caller()))),
        false => Ok(()),
    }
}

/// [`fault`], for an action of its own.
#[track_caller]
pub fn refuse(action: &'static str) -> Result<(), Error> {
    match sealed() {
        true => Err(Error { action, kind: Kind::Unsupported, detail: refusal(action, std::panic::Location::caller()) }),
        false => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    /// Unsealed, nothing is refused (sealing is for the whole process, so
    /// it is tried in a process of its own: crates/runtime/tests/sealed.rs).
    #[test]
    fn nothing_is_refused_before_a_demo() {
        assert!(!super::sealed());
        assert!(super::refuse("listing USB devices").is_ok() && super::fault("opening a device").is_ok());
        let text = super::refusal("opening a device", std::panic::Location::caller());
        assert!(text.starts_with("a demo is running: opening a device is not done (asked at crates/usb/src/guard.rs:"), "{text}");
    }
}
