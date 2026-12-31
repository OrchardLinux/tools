//! The USB operations the protocols are written against.
//!
//! [`Usb`] carries control transfers, bulk OUT and a reset; [`Serial`] is a
//! byte stream to a CDC serial function. The host implementations are
//! [`Port`] (nusb) and [`crate::serial_port::Tty`]. Tests put a fake that
//! records transfers and replays answers behind the same traits.
use crate::discovery::location;
use crate::error::{Fault, Kind};
use crate::{Device, Mode};
use nusb::transfer::{Bulk, ControlIn, ControlOut, ControlType, Out, Recipient};
use nusb::MaybeFuture;
use std::time::{Duration, Instant};

/// How long a device gets to set a function up again after the reset that
/// starts a session (SET_INTERFACE) before the first message: on MediaTek's
/// MUSB a message sent within 20 ms of it was lost every time, one 50 ms
/// later never (Fire TV Stick, 2026-12-21). Five times that.
pub(crate) const AFTER_RESET: Duration = Duration::from_millis(250);

/// Who a control request is addressed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Target {
    /// `bmRequestType` 0x21 out, 0xa1 in.
    ClassInterface,
    /// 0x40 out, 0xc0 in.
    VendorDevice,
    /// 0x41 out.
    VendorInterface,
    /// 0x80 in: GET_DESCRIPTOR and its kin.
    StandardDevice,
}

/// A control request. `wIndex` is zero in every protocol here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Request {
    pub target: Target,
    pub request: u8,
    pub value: u16,
}

pub(crate) trait Usb {
    fn control_out(
        &mut self,
        request: Request,
        data: &[u8],
        timeout: Duration,
    ) -> Result<(), Fault>;
    fn control_in(
        &mut self,
        request: Request,
        length: u16,
        timeout: Duration,
    ) -> Result<Vec<u8>, Fault>;
    /// Sends all of `data` on the protocol's bulk OUT endpoint.
    fn bulk_out(&mut self, data: &[u8], timeout: Duration) -> Result<(), Fault>;
    /// Resets the device's port. The device enumerates again afterwards, so
    /// this handle is of no further use.
    fn reset(&mut self) -> Result<(), Fault>;
}

pub(crate) trait Serial {
    /// Reads at least one byte.
    fn read(&mut self, data: &mut [u8], timeout: Duration) -> Result<usize, Fault>;
    /// Writes all of `data`.
    fn write(&mut self, data: &[u8], timeout: Duration) -> Result<(), Fault>;
}

/// The time one action may take, shared by the transfers it is made of.
pub(crate) struct Deadline(Instant);

impl Deadline {
    pub fn after(timeout: Duration) -> Deadline {
        Deadline(Instant::now() + timeout)
    }

    /// The time left for the next transfer.
    pub fn left(&self) -> Result<Duration, Fault> {
        let left = self.0.saturating_duration_since(Instant::now());
        // USB timeouts count milliseconds, and zero would mean no timeout.
        if left < Duration::from_millis(1) {
            return Err(Fault::new(Kind::Timeout, "timed out"));
        }
        Ok(left)
    }
}

/// Fails when the device is in another mode than the protocol talks to.
pub(crate) fn expect_mode(device: &Device, mode: Mode) -> Result<(), Fault> {
    if device.mode == mode {
        return Ok(());
    }
    Err(Fault::new(
        Kind::WrongMode,
        format!(
            "the device is in {} mode, not {}",
            device.mode.as_str(),
            mode.as_str()
        ),
    ))
}

/// An opened device on the real USB host.
pub(crate) struct Port {
    device: nusb::Device,
    bulk: Option<nusb::Endpoint<Bulk, Out>>,
    /// Interface 0, held while the port is open. Linux wants the interface
    /// claimed before requests addressed to it ("did not claim interface 0
    /// before use"); the bulk endpoint comes from it.
    _interface: Option<nusb::Interface>,
}

/// A refused open with the programs that have the device open named in it,
/// where the system says who they are (macOS): "Google Chrome (pid 812)"
/// tells the user what to close.
fn held(mut refused: Fault, location: &str) -> Fault {
    if refused.kind == Kind::Busy {
        let holders: Vec<String> = crate::holders(location).into_iter().map(|(pid, name)| format!("{name} (pid {pid})")).collect();
        if !holders.is_empty() {
            refused.detail = format!("{}; open in {}", refused.detail, holders.join(", "));
        }
    }
    refused
}

impl Port {
    /// Opens the device at `device.location`, with the bulk OUT endpoint the
    /// protocol uses, if any.
    #[track_caller]
    pub fn open(device: &Device, mode: Mode, bulk_out: Option<u8>) -> Result<Port, Fault> {
        crate::guard::fault("opening a USB device")?;
        expect_mode(device, mode)?;
        let info = nusb::list_devices()
            .wait()?
            .find(|info| {
                Mode::from_ids(info.vendor_id(), info.product_id()) == Some(mode)
                    && location(info) == device.location
            })
            .ok_or_else(|| {
                Fault::new(
                    Kind::Disconnected,
                    format!("no {} device at {}", mode.as_str(), device.location),
                )
            })?;
        let opened = crate::error::open_device(&info).map_err(|refused| held(refused, &device.location))?;
        opened.set_configuration(1).wait()?;
        let interface = match bulk_out.is_some() || cfg!(target_os = "linux") {
            true => Some(opened.detach_and_claim_interface(0).wait()?),
            false => None,
        };
        let bulk = match (bulk_out, &interface) {
            (Some(address), Some(interface)) => Some(interface.endpoint::<Bulk, Out>(address)?),
            _ => None,
        };
        Ok(Port {
            device: opened,
            bulk,
            _interface: interface,
        })
    }
}

impl Port {
    /// Opens the device for control requests alone, with no configuration
    /// set and no interface claimed: the host's own CDC driver keeps the
    /// serial function the stream goes through. macOS sends a class
    /// request to an interface it has not handed over; Linux does not.
    #[cfg(not(target_os = "linux"))]
    #[track_caller]
    pub fn open_unclaimed(device: &Device, mode: Mode) -> Result<Port, Fault> {
        crate::guard::fault("opening a USB device")?;
        expect_mode(device, mode)?;
        let info = nusb::list_devices()
            .wait()?
            .find(|info| Mode::from_ids(info.vendor_id(), info.product_id()) == Some(mode) && location(info) == device.location)
            .ok_or_else(|| Fault::new(Kind::Disconnected, format!("no {} device at {}", mode.as_str(), device.location)))?;
        let opened = crate::error::open_device(&info).map_err(|refused| held(refused, &device.location))?;
        Ok(Port { device: opened, bulk: None, _interface: None })
    }

    /// A device opened and its interface claimed by the caller.
    #[cfg(target_os = "linux")]
    pub fn claimed(device: nusb::Device, interface: nusb::Interface) -> Port {
        Port { device, bulk: None, _interface: Some(interface) }
    }
}

/// A USB reset of the device at `device.location`, in whatever mode it is:
/// only the reset, with no configuration set and no interface claimed first.
/// The device enumerates again afterwards.
#[track_caller]
pub fn reset_device(device: &Device) -> Result<(), crate::Error> {
    crate::guard::refuse("resetting a USB device")?;
    use crate::error::During;
    let reset = || -> Result<(), Fault> {
        let info = nusb::list_devices()
            .wait()?
            .find(|info| location(info) == device.location)
            .ok_or_else(|| Fault::new(Kind::Disconnected, format!("no device at {}", device.location)))?;
        let opened = crate::error::open_device(&info)?;
        match opened.reset().wait() {
            Ok(()) => Ok(()),
            // A device that already left has done what the reset asks for.
            Err(e) if e.kind() == nusb::ErrorKind::Disconnected => Ok(()),
            Err(e) => Err(e.into()),
        }
    };
    reset().during("USB reset")
}

fn split(target: Target) -> (ControlType, Recipient) {
    match target {
        Target::ClassInterface => (ControlType::Class, Recipient::Interface),
        Target::VendorDevice => (ControlType::Vendor, Recipient::Device),
        Target::VendorInterface => (ControlType::Vendor, Recipient::Interface),
        Target::StandardDevice => (ControlType::Standard, Recipient::Device),
    }
}

impl Usb for Port {
    fn control_out(
        &mut self,
        request: Request,
        data: &[u8],
        timeout: Duration,
    ) -> Result<(), Fault> {
        let (control_type, recipient) = split(request.target);
        let transfer = ControlOut {
            control_type,
            recipient,
            request: request.request,
            value: request.value,
            index: 0,
            data,
        };
        Ok(self.device.control_out(transfer, timeout).wait()?)
    }

    fn control_in(
        &mut self,
        request: Request,
        length: u16,
        timeout: Duration,
    ) -> Result<Vec<u8>, Fault> {
        let (control_type, recipient) = split(request.target);
        let transfer = ControlIn {
            control_type,
            recipient,
            request: request.request,
            value: request.value,
            index: 0,
            length,
        };
        Ok(self.device.control_in(transfer, timeout).wait()?)
    }

    fn bulk_out(&mut self, data: &[u8], timeout: Duration) -> Result<(), Fault> {
        let endpoint = self
            .bulk
            .as_mut()
            .ok_or_else(|| Fault::new(Kind::Other, "this mode has no bulk endpoint"))?;
        let done = endpoint.transfer_blocking(data.to_vec().into(), timeout);
        done.status?;
        if done.actual_len != data.len() {
            return Err(Fault::unexpected(format!(
                "the device took {} of {} bytes",
                done.actual_len,
                data.len()
            )));
        }
        Ok(())
    }

    fn reset(&mut self) -> Result<(), Fault> {
        self.bulk = None;
        match self.device.reset().wait() {
            Ok(()) => Ok(()),
            // A device that already left has done what the reset asks for.
            Err(e) if e.kind() == nusb::ErrorKind::Disconnected => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

/// Fakes for the protocol tests: they record what was sent and replay
/// scripted answers.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Op {
        Out(Request, Vec<u8>),
        In(Request, u16),
        Bulk(Vec<u8>),
        Reset,
    }

    /// What a test keeps to look at after the handle took the fake.
    pub type Log<T> = Rc<RefCell<Vec<T>>>;

    #[derive(Default)]
    pub struct FakeUsb {
        pub log: Log<Op>,
        /// Answers to control IN requests, in order.
        pub replies: VecDeque<Vec<u8>>,
        /// A control OUT request number that fails as a disconnect.
        pub fail_out: Option<u8>,
        /// A control transfer's zero-based place in the log, and its failure.
        pub fail_at: Option<(usize, Kind)>,
    }

    impl FakeUsb {
        fn transfer(&self) -> Result<(), Fault> {
            if let Some((at, kind)) = self.fail_at {
                if self.log.borrow().len() == at + 1 {
                    return Err(Fault::new(kind, "scripted transfer failure"));
                }
            }
            Ok(())
        }

        pub fn replying(replies: &[&[u8]]) -> FakeUsb {
            FakeUsb {
                replies: replies.iter().map(|r| r.to_vec()).collect(),
                ..FakeUsb::default()
            }
        }
    }

    impl Usb for FakeUsb {
        fn control_out(&mut self, request: Request, data: &[u8], _: Duration) -> Result<(), Fault> {
            self.log.borrow_mut().push(Op::Out(request, data.to_vec()));
            self.transfer()?;
            if self.fail_out == Some(request.request) {
                return Err(Fault::new(Kind::Disconnected, "the device disconnected"));
            }
            Ok(())
        }

        fn control_in(
            &mut self,
            request: Request,
            length: u16,
            _: Duration,
        ) -> Result<Vec<u8>, Fault> {
            self.log.borrow_mut().push(Op::In(request, length));
            self.transfer()?;
            self.replies
                .pop_front()
                .ok_or_else(|| Fault::new(Kind::Timeout, "timed out"))
        }

        fn bulk_out(&mut self, data: &[u8], _: Duration) -> Result<(), Fault> {
            self.log.borrow_mut().push(Op::Bulk(data.to_vec()));
            Ok(())
        }

        fn reset(&mut self) -> Result<(), Fault> {
            self.log.borrow_mut().push(Op::Reset);
            Ok(())
        }
    }

    #[derive(Default)]
    pub struct FakeSerial {
        /// Everything written to the device.
        pub written: Log<u8>,
        /// The bytes the device sends, in order.
        pub incoming: VecDeque<u8>,
    }

    impl Serial for FakeSerial {
        fn read(&mut self, data: &mut [u8], _: Duration) -> Result<usize, Fault> {
            let n = data.len().min(self.incoming.len());
            if n == 0 {
                return Err(Fault::new(Kind::Timeout, "timed out"));
            }
            for (slot, byte) in data.iter_mut().zip(self.incoming.drain(..n)) {
                *slot = byte;
            }
            Ok(n)
        }

        fn write(&mut self, data: &[u8], _: Duration) -> Result<(), Fault> {
            self.written.borrow_mut().extend_from_slice(data);
            Ok(())
        }
    }
}
