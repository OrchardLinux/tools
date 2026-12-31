use std::fmt;

/// How an action failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The device did not finish the transfer in the time given.
    Timeout,
    /// The device rejected the request.
    Stall,
    /// The device is gone.
    Disconnected,
    /// The transfer broke off on the bus (Linux: EPROTO), as when the
    /// device leaves in the middle of a request.
    Fault,
    /// The device answered, but not with what the protocol expects.
    Unexpected,
    /// The device is not in the mode this protocol talks to.
    WrongMode,
    /// Another program or driver holds the device.
    Busy,
    /// The host does not let this user open the device.
    Denied,
    /// The caller's argument cannot be sent with this protocol.
    Invalid,
    /// This version does not have the action.
    Unsupported,
    /// Any other failure the host reports.
    Other,
}

/// A failed action: which one, and how.
#[derive(Debug, Clone)]
pub struct Error {
    pub action: &'static str,
    pub kind: Kind,
    pub detail: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.action, self.detail)
    }
}

impl std::error::Error for Error {}

/// A failure before it is tied to an action.
#[derive(Debug, Clone)]
pub(crate) struct Fault {
    pub kind: Kind,
    pub detail: String,
}

impl Fault {
    pub fn new(kind: Kind, detail: impl Into<String>) -> Fault {
        Fault {
            kind,
            detail: detail.into(),
        }
    }

    pub fn unexpected(detail: impl Into<String>) -> Fault {
        Fault::new(Kind::Unexpected, detail)
    }

    pub fn invalid(detail: impl Into<String>) -> Fault {
        Fault::new(Kind::Invalid, detail)
    }

    pub fn during(self, action: &'static str) -> Error {
        Error {
            action,
            kind: self.kind,
            detail: self.detail,
        }
    }
}

/// Names the action a failure happened in.
pub(crate) trait During<T> {
    fn during(self, action: &'static str) -> Result<T, Error>;
}

impl<T> During<T> for Result<T, Fault> {
    fn during(self, action: &'static str) -> Result<T, Error> {
        self.map_err(|fault| fault.during(action))
    }
}

impl From<nusb::Error> for Fault {
    fn from(e: nusb::Error) -> Fault {
        let kind = match e.kind() {
            nusb::ErrorKind::Disconnected | nusb::ErrorKind::NotFound => Kind::Disconnected,
            nusb::ErrorKind::Busy => Kind::Busy,
            nusb::ErrorKind::PermissionDenied => Kind::Denied,
            _ => Kind::Other,
        };
        Fault::new(kind, e.to_string())
    }
}

impl From<nusb::transfer::TransferError> for Fault {
    fn from(e: nusb::transfer::TransferError) -> Fault {
        use nusb::transfer::TransferError as T;
        match e {
            T::Cancelled => Fault::new(Kind::Timeout, "timed out"),
            T::Stall => Fault::new(Kind::Stall, "the device rejected the request"),
            T::Disconnected => Fault::new(Kind::Disconnected, "the device disconnected"),
            T::Fault => Fault::new(
                Kind::Fault,
                "the transfer broke off (hardware fault or protocol violation)",
            ),
            other => Fault::new(Kind::Other, other.to_string()),
        }
    }
}

/// How long an open is tried again while access is denied.
const ACCESS_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Tries `open` again while it is denied, for up to five seconds: on Linux a
/// device (each new stage of a start: DFU, Pongo, m1n1, the install system)
/// appears a moment before udev gives the user's account access to it (the
/// rule's uaccess tag), and the first open is refused.
pub(crate) fn denied_a_while<T>(open: impl FnMut() -> Result<T, Fault>) -> Result<T, Fault> {
    denied_for(open, ACCESS_WAIT)
}

pub(crate) fn denied_for<T>(mut open: impl FnMut() -> Result<T, Fault>, wait: std::time::Duration) -> Result<T, Fault> {
    let until = std::time::Instant::now() + wait;
    loop {
        match open() {
            Err(f) if f.kind == Kind::Denied && std::time::Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            other => return other,
        }
    }
}

/// Opens a USB device, waiting the moment udev may still need (see [`denied_a_while`]).
#[track_caller]
pub(crate) fn open_device(info: &nusb::DeviceInfo) -> Result<nusb::Device, Fault> {
    crate::guard::fault("opening a USB device")?;
    use nusb::MaybeFuture;
    denied_a_while(|| info.open().wait().map_err(Fault::from))
}
