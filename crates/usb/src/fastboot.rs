//! Android's fastboot protocol, as a phone's bootloader speaks it (lk2nd on
//! Qualcomm phones, `18d1:d00d`): enough to read variables, send an image and
//! start it from RAM (AOSP `fastboot/README.md`).
//!
//! Every command is one ASCII bulk OUT transfer of at most 64 bytes. The
//! device answers with packets of at most 256 bytes that start with `INFO`
//! (a message, more follows), `OKAY` or `FAIL` (done, with a message), or
//! `DATA` (eight hex digits: the bytes the host sends next).
use crate::error::{During, Fault, Kind};
use crate::wire::Deadline;
use crate::{Device, Error, Mode, Sent};
use std::time::Duration;

/// The fastboot interface: vendor class 0xff, subclass 0x42, protocol 3.
const CLASS: (u8, u8, u8) = (0xff, 0x42, 0x03);
const COMMAND: usize = 64;
const REPLY: usize = 256;
/// How much one bulk write of a download carries.
const CHUNK: usize = 1 << 20;

/// The bulk link to the bootloader's fastboot interface.
pub(crate) trait Link {
    fn write(&mut self, data: &[u8], timeout: Duration) -> Result<(), Fault>;
    fn read(&mut self, timeout: Duration) -> Result<Vec<u8>, Fault>;
}

/// A device in [`Mode::Fastboot`].
pub struct Fastboot {
    link: Box<dyn Link>,
    /// The `INFO` lines of the last command.
    pub info: Vec<String>,
}

impl Fastboot {
    /// Opens the fastboot interface of a device in [`Mode::Fastboot`].
    pub fn open(device: &Device) -> Result<Fastboot, Error> {
        let open = || -> Result<Fastboot, Fault> {
            if device.mode != Mode::Fastboot {
                return Err(Fault::new(
                    Kind::WrongMode,
                    format!(
                        "the device is in {} mode, not fastboot",
                        device.mode.as_str()
                    ),
                ));
            }
            let fastboot =
                |i: &nusb::InterfaceInfo| (i.class(), i.subclass(), i.protocol()) == CLASS;
            Ok(Fastboot::over(Box::new(bulk::open(
                device, "fastboot", fastboot,
            )?)))
        };
        crate::error::denied_a_while(open).during("open fastboot")
    }

    pub(crate) fn over(link: Box<dyn Link>) -> Fastboot {
        Fastboot {
            link,
            info: Vec::new(),
        }
    }

    /// A bootloader variable (`getvar:NAME`), such as `product`, `serialno`
    /// or lk2nd's `lk2nd:compatible`.
    pub fn getvar(&mut self, name: &str, timeout: Duration) -> Result<String, Error> {
        let deadline = Deadline::after(timeout);
        self.command(&format!("getvar:{name}"), &deadline)
            .and_then(|reply| match reply {
                Reply::Okay(value) => Ok(value),
                Reply::Data(_) => Err(Fault::unexpected("getvar answered with DATA")),
            })
            .during("read a fastboot variable")
    }

    /// Sends `data` into the bootloader's download buffer (`download:`).
    pub fn download(&mut self, data: &[u8], timeout: Duration) -> Result<(), Error> {
        let deadline = Deadline::after(timeout);
        let mut send = || -> Result<(), Fault> {
            let size = u32::try_from(data.len())
                .map_err(|_| Fault::invalid("a fastboot download is at most 4 GiB"))?;
            match self.command(&format!("download:{size:08x}"), &deadline)? {
                Reply::Data(taken) if taken == size => {}
                Reply::Data(taken) => {
                    return Err(Fault::unexpected(format!(
                        "the bootloader takes {taken} of {size} bytes"
                    )))
                }
                Reply::Okay(_) => {
                    return Err(Fault::unexpected(
                        "download answered with OKAY before the data",
                    ))
                }
            }
            for chunk in data.chunks(CHUNK) {
                self.link.write(chunk, deadline.left()?)?;
            }
            match self.reply(&deadline)? {
                Reply::Okay(_) => Ok(()),
                Reply::Data(_) => Err(Fault::unexpected("DATA after a download")),
            }
        };
        send().during("send an image over fastboot")
    }

    /// Starts the downloaded boot image from RAM (`boot`). The bootloader may
    /// leave the bus before its OKAY arrives: then only what enumerates next
    /// tells whether it started.
    pub fn boot(&mut self, timeout: Duration) -> Result<Sent, Error> {
        let deadline = Deadline::after(timeout);
        match self.command("boot", &deadline) {
            Ok(Reply::Okay(_)) => Ok(Sent::Acknowledged),
            Ok(Reply::Data(_)) => Err(Fault::unexpected("boot answered with DATA"))
                .during("start a boot image over fastboot"),
            Err(fault)
                if matches!(fault.kind, Kind::Disconnected | Kind::Fault | Kind::Timeout) =>
            {
                Ok(Sent::Unconfirmed)
            }
            Err(fault) => Err(fault).during("start a boot image over fastboot"),
        }
    }

    /// Restarts into what the bootloader calls its own mode
    /// (`reboot-bootloader`): orchard's U-Boot on a Galaxy, into Samsung's
    /// download mode. As with [`Fastboot::boot`], it may leave first.
    pub fn reboot_bootloader(&mut self, timeout: Duration) -> Result<Sent, Error> {
        let deadline = Deadline::after(timeout);
        match self.command("reboot-bootloader", &deadline) {
            Ok(_) => Ok(Sent::Acknowledged),
            Err(fault)
                if matches!(fault.kind, Kind::Disconnected | Kind::Fault | Kind::Timeout) =>
            {
                Ok(Sent::Unconfirmed)
            }
            Err(fault) => Err(fault).during("restart the phone from fastboot"),
        }
    }

    fn command(&mut self, command: &str, deadline: &Deadline) -> Result<Reply, Fault> {
        if command.len() > COMMAND || !command.is_ascii() {
            return Err(Fault::invalid(format!(
                "the fastboot command {command:?} is not ASCII of at most 64 bytes"
            )));
        }
        self.info.clear();
        self.link.write(command.as_bytes(), deadline.left()?)?;
        self.reply(deadline)
    }

    fn reply(&mut self, deadline: &Deadline) -> Result<Reply, Fault> {
        loop {
            let packet = self.link.read(deadline.left()?)?;
            if packet.len() < 4 || packet.len() > REPLY {
                return Err(Fault::unexpected(format!(
                    "a fastboot reply of {} bytes",
                    packet.len()
                )));
            }
            let text = String::from_utf8_lossy(&packet[4..])
                .trim_end_matches('\0')
                .to_string();
            match &packet[..4] {
                b"INFO" | b"TEXT" => self.info.push(text),
                b"OKAY" => return Ok(Reply::Okay(text)),
                b"DATA" => {
                    let size = u32::from_str_radix(&text, 16)
                        .map_err(|_| Fault::unexpected(format!("DATA with size {text:?}")))?;
                    return Ok(Reply::Data(size));
                }
                b"FAIL" => {
                    return Err(Fault::new(
                        Kind::Stall,
                        format!("the bootloader refused: {text}"),
                    ))
                }
                other => {
                    return Err(Fault::unexpected(format!(
                        "a fastboot reply starting {:?}",
                        String::from_utf8_lossy(other)
                    )))
                }
            }
        }
    }
}

enum Reply {
    Okay(String),
    Data(u32),
}

/// A bulk interface's pair of endpoints, for the protocols that talk over
/// one (fastboot, Samsung's download mode).
pub(crate) mod bulk {
    use super::Link;
    use crate::discovery::location;
    use crate::error::{Fault, Kind};
    use crate::Device;
    use nusb::descriptors::TransferType;
    use nusb::transfer::{Buffer, Bulk, In, Out};
    use nusb::MaybeFuture;
    use std::time::Duration;

    pub(crate) struct Stream {
        _interface: nusb::Interface,
        input: nusb::Endpoint<Bulk, In>,
        output: nusb::Endpoint<Bulk, Out>,
    }

    /// The first interface of `device` that `wanted` takes, claimed, with
    /// its bulk IN and OUT endpoints; `what` names the mode in errors.
    pub(crate) fn open(
        device: &Device,
        what: &str,
        wanted: impl Fn(&nusb::InterfaceInfo) -> bool,
    ) -> Result<Stream, Fault> {
        crate::guard::fault("opening a USB device")?;
        let info = nusb::list_devices()
            .wait()?
            .find(|info| {
                crate::Mode::from_ids(info.vendor_id(), info.product_id()) == Some(device.mode)
                    && location(info) == device.location
            })
            .ok_or_else(|| {
                Fault::new(
                    Kind::Disconnected,
                    format!("nothing in {what} mode at {}", device.location),
                )
            })?;
        let number = info
            .interfaces()
            .find(|i| wanted(i))
            .map(|i| i.interface_number())
            .ok_or_else(|| Fault::unexpected(format!("the device has no {what} interface")))?;
        let opened = crate::error::open_device(&info)?;
        let interface = opened.detach_and_claim_interface(number).wait()?;
        let endpoint = |input: bool| {
            interface
                .descriptor()
                .and_then(|d| {
                    d.endpoints()
                        .find(|e| {
                            e.transfer_type() == TransferType::Bulk
                                && (e.address() & 0x80 != 0) == input
                        })
                        .map(|e| e.address())
                })
                .ok_or_else(|| {
                    Fault::unexpected(format!("the {what} interface has no bulk endpoints"))
                })
        };
        let input = interface.endpoint::<Bulk, In>(endpoint(true)?)?;
        let output = interface.endpoint::<Bulk, Out>(endpoint(false)?)?;
        Ok(Stream {
            _interface: interface,
            input,
            output,
        })
    }

    impl Link for Stream {
        fn write(&mut self, data: &[u8], timeout: Duration) -> Result<(), Fault> {
            let done = self.output.transfer_blocking(data.to_vec().into(), timeout);
            done.status?;
            if done.actual_len != data.len() {
                return Err(Fault::unexpected(format!(
                    "the bootloader took {} of {} bytes",
                    done.actual_len,
                    data.len()
                )));
            }
            Ok(())
        }

        fn read(&mut self, timeout: Duration) -> Result<Vec<u8>, Fault> {
            let done = self.input.transfer_blocking(Buffer::new(512), timeout);
            done.status?;
            Ok(done.buffer[..done.actual_len].to_vec())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    /// A bootloader that answers each read from a script and records writes.
    struct Scripted {
        replies: VecDeque<Result<Vec<u8>, Fault>>,
        written: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    impl Link for Scripted {
        fn write(&mut self, data: &[u8], _: Duration) -> Result<(), Fault> {
            self.written.lock().unwrap().push(data.to_vec());
            Ok(())
        }
        fn read(&mut self, _: Duration) -> Result<Vec<u8>, Fault> {
            self.replies
                .pop_front()
                .unwrap_or_else(|| Err(Fault::new(Kind::Timeout, "no more replies")))
        }
    }

    fn fastboot(replies: Vec<Result<&[u8], Fault>>) -> (Fastboot, Arc<Mutex<Vec<Vec<u8>>>>) {
        let written = Arc::new(Mutex::new(Vec::new()));
        let link = Scripted {
            replies: replies.into_iter().map(|r| r.map(<[u8]>::to_vec)).collect(),
            written: written.clone(),
        };
        (Fastboot::over(Box::new(link)), written)
    }

    const T: Duration = Duration::from_secs(5);

    #[test]
    fn getvar_returns_the_okay_text_and_keeps_info_lines() {
        let (mut fb, written) = fastboot(vec![Ok(b"INFOreading"), Ok(b"OKAYsamsung,klte")]);
        assert_eq!(fb.getvar("lk2nd:compatible", T).unwrap(), "samsung,klte");
        assert_eq!(fb.info, vec!["reading".to_string()]);
        assert_eq!(written.lock().unwrap()[0], b"getvar:lk2nd:compatible");
    }

    #[test]
    fn download_sends_the_size_then_the_data_in_chunks() {
        let data = vec![7u8; CHUNK + 10];
        let (mut fb, written) = fastboot(vec![Ok(b"DATA0010000a"), Ok(b"OKAY")]);
        fb.download(&data, T).unwrap();
        let written = written.lock().unwrap();
        assert_eq!(written[0], b"download:0010000a");
        assert_eq!((written[1].len(), written[2].len()), (CHUNK, 10));
    }

    #[test]
    fn a_short_data_answer_is_unexpected() {
        let (mut fb, _) = fastboot(vec![Ok(b"DATA00000004")]);
        assert_eq!(fb.download(&[0; 8], T).unwrap_err().kind, Kind::Unexpected);
    }

    #[test]
    fn fail_is_a_refusal_with_the_bootloaders_text() {
        let (mut fb, _) = fastboot(vec![Ok(b"FAILunknown command")]);
        let error = fb.getvar("nope", T).unwrap_err();
        assert_eq!(error.kind, Kind::Stall);
        assert!(error.detail.contains("unknown command"));
    }

    #[test]
    fn boot_is_unconfirmed_when_the_bootloader_leaves_first() {
        let (mut fb, _) = fastboot(vec![Ok(b"OKAY")]);
        assert_eq!(fb.boot(T).unwrap(), Sent::Acknowledged);
        let (mut fb, _) = fastboot(vec![Err(Fault::new(Kind::Disconnected, "gone"))]);
        assert_eq!(fb.boot(T).unwrap(), Sent::Unconfirmed);
    }

    #[test]
    fn a_restart_that_is_refused_is_an_error() {
        let (mut fb, written) = fastboot(vec![Ok(b"OKAY")]);
        assert_eq!(fb.reboot_bootloader(T).unwrap(), Sent::Acknowledged);
        assert_eq!(written.lock().unwrap()[0], b"reboot-bootloader");
        let (mut fb, _) = fastboot(vec![Ok(b"FAILCannot set reboot flag")]);
        assert!(fb.reboot_bootloader(T).is_err());
    }

    #[test]
    fn long_commands_are_refused_before_sending() {
        let (mut fb, written) = fastboot(vec![]);
        assert_eq!(
            fb.getvar(&"x".repeat(60), T).unwrap_err().kind,
            Kind::Invalid
        );
        assert!(written.lock().unwrap().is_empty());
    }
}
