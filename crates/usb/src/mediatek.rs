//! MediaTek's USB download protocol, which the boot ROM (`0e8d:0003`) and
//! the preloader (`0e8d:2000`) both speak on a CDC serial function.
//!
//! After a handshake (`a0 0a 50 05`, each byte answered with its
//! complement) every command byte and every argument word is echoed, and
//! each step ends with a 16-bit status; words are big-endian. A boot ROM
//! already past its handshake echoes `a0` instead of answering it.
//!
//! On a chip that only takes signed code, [`Download::unlock`] turns the boot
//! ROM's register-access command (`da`) into plain memory access: two CDC
//! class requests, a line coding with a pointer behind it and a
//! configuration descriptor request with index 0xff, clear one byte the
//! pointer names; seven of them make the command's base address zero. This
//! is xyzz's "kamakiri" bug in the boot ROM's USB control handling, as
//! chaosmaster/bypass_payloads describes it; the addresses are the ROM's
//! own and come with the chip's data.
use crate::error::{During, Fault, Kind};
use crate::wire::{Deadline, Request, Serial, Target, Usb};
use crate::{Device, Error, Mode, Sent};
use std::time::Duration;

const HANDSHAKE: [u8; 4] = [0xa0, 0x0a, 0x50, 0x05];
const GET_HW_CODE: u8 = 0xfd;
const GET_TARGET_CONFIG: u8 = 0xd8;
const GET_ME_ID: u8 = 0xe1;
const READ32: u8 = 0xd1;
const SEND_DA: u8 = 0xd7;
const JUMP_DA: u8 = 0xd5;
const REGISTER_ACCESS: u8 = 0xda;

/// How much one register access moves; the boot ROM took 0x4000 bytes in
/// one write on an MT8127.
const ACCESS: usize = 0x4000;
/// How much one SEND_DA data write carries.
const SEND: usize = 0x1000;

/// CDC GET_LINE_CODING and SET_LINE_CODING, and GET_DESCRIPTOR.
const GET_LINE_CODING: u8 = 0x21;
const SET_LINE_CODING: u8 = 0x20;
const GET_DESCRIPTOR: u8 = 0x06;
/// A configuration descriptor (2) with index 0xff, which the boot ROM does
/// not have: answering it clears the byte the line coding's tail names.
const BAD_CONFIGURATION: u16 = 0x02ff;

/// What the boot ROM's download mode says about the chip's security
/// (GET_TARGET_CONFIG): secure boot, serial link and DA authentication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetConfig(pub u32);

impl TargetConfig {
    pub fn secure_boot(self) -> bool {
        self.0 & 1 != 0
    }
    pub fn serial_link_authentication(self) -> bool {
        self.0 & 2 != 0
    }
    pub fn da_authentication(self) -> bool {
        self.0 & 4 != 0
    }
}

/// A device in MediaTek's boot ROM or preloader download mode.
pub struct Download {
    serial: Box<dyn Serial>,
    /// For the boot ROM's unlock only.
    usb: Option<Box<dyn Usb>>,
}

impl Download {
    /// Opens the download port of a device in [`Mode::Brom`] or
    /// [`Mode::Preloader`]: the host's serial port for its CDC function,
    /// and on the boot ROM the device itself for the unlock's requests.
    #[cfg(unix)]
    pub fn open(device: &Device) -> Result<Download, Error> {
        let open = || -> Result<Download, Fault> {
            if !matches!(device.mode, Mode::Brom | Mode::Preloader) {
                return Err(Fault::new(Kind::WrongMode, format!("the device is in {} mode, not MediaTek download mode", device.mode.as_str())));
            }
            // macOS keeps its CDC driver on the function and still sends a
            // class request to the interface; Linux refuses that while its
            // driver (cdc_acm) holds it, so there the interfaces are taken.
            #[cfg(target_os = "linux")]
            {
                let (serial, usb) = linux::open(device)?;
                Ok(Download { serial: Box::new(serial), usb: Some(Box::new(usb)) })
            }
            #[cfg(not(target_os = "linux"))]
            {
                let serial = crate::serial_port::open(device, [0, 1])?;
                let usb: Option<Box<dyn Usb>> = match device.mode {
                    Mode::Brom => Some(Box::new(crate::wire::Port::open_unclaimed(device, Mode::Brom)?)),
                    _ => None,
                };
                Ok(Download { serial: Box::new(serial), usb })
            }
        };
        open().during("opening MediaTek download mode")
    }

    #[cfg(not(unix))]
    pub fn open(_device: &Device) -> Result<Download, Error> {
        Err(Fault::new(Kind::Unsupported, "MediaTek download mode is reached through a serial port, which this host does not offer").during("opening MediaTek download mode"))
    }

    /// The handshake, or nothing where the boot ROM is past it already. The
    /// preloader takes a first `a0` itself and may greet with `READY`, so
    /// `a0` is sent until the answer comes.
    pub fn handshake(&mut self, timeout: Duration) -> Result<(), Error> {
        self.shake(&Deadline::after(timeout)).during("MediaTek handshake")
    }

    /// The chip's hardware code, such as 0x8127.
    pub fn hw_code(&mut self, timeout: Duration) -> Result<u16, Error> {
        let deadline = Deadline::after(timeout);
        let read = |this: &mut Self| -> Result<u16, Fault> {
            this.echo(&[GET_HW_CODE], &deadline)?;
            let code = this.word16(&deadline)?;
            this.status(&deadline)?;
            Ok(code)
        };
        read(self).during("MediaTek GET_HW_CODE")
    }

    pub fn target_config(&mut self, timeout: Duration) -> Result<TargetConfig, Error> {
        let deadline = Deadline::after(timeout);
        let read = |this: &mut Self| -> Result<TargetConfig, Fault> {
            this.echo(&[GET_TARGET_CONFIG], &deadline)?;
            let config = this.word(&deadline)?;
            this.status(&deadline)?;
            Ok(TargetConfig(config))
        };
        read(self).during("MediaTek GET_TARGET_CONFIG")
    }

    /// The chip's unique id (ME_ID), 16 bytes on the chips seen so far.
    pub fn me_id(&mut self, timeout: Duration) -> Result<Vec<u8>, Error> {
        let deadline = Deadline::after(timeout);
        let read = |this: &mut Self| -> Result<Vec<u8>, Fault> {
            this.echo(&[GET_ME_ID], &deadline)?;
            let length = this.word(&deadline)? as usize;
            if length == 0 || length > 64 {
                return Err(Fault::unexpected(format!("an ME_ID of {length} bytes")));
            }
            let id = this.bytes(length, &deadline)?;
            this.status(&deadline)?;
            Ok(id)
        };
        read(self).during("MediaTek GET_ME_ID")
    }

    /// Makes the boot ROM's register access reach all of memory.
    /// `register_access` is where the ROM keeps the pointer the command's
    /// base is made from, `watchdog` the chip's watchdog block. Checked by
    /// a read of 0x40 bytes at address 0, which the ROM refuses before.
    pub fn unlock(&mut self, register_access: u32, watchdog: u32, timeout: Duration) -> Result<(), Error> {
        self.open_access(register_access, watchdog, &Deadline::after(timeout)).during("unlocking the MediaTek boot ROM")
    }

    /// Reads memory through the unlocked register access.
    pub fn read(&mut self, address: u32, length: usize, timeout: Duration) -> Result<Vec<u8>, Error> {
        let deadline = Deadline::after(timeout);
        let read = |this: &mut Self| -> Result<Vec<u8>, Fault> {
            let mut out = Vec::with_capacity(length);
            while out.len() < length {
                let part = (length - out.len()).min(ACCESS);
                out.extend(this.access(address + out.len() as u32, Access::Read(part), &deadline)?);
            }
            Ok(out)
        };
        read(self).during("MediaTek memory read")
    }

    /// Writes memory through the unlocked register access.
    pub fn write(&mut self, address: u32, data: &[u8], timeout: Duration) -> Result<(), Error> {
        let deadline = Deadline::after(timeout);
        let write = |this: &mut Self| -> Result<(), Fault> {
            for (n, part) in data.chunks(ACCESS).enumerate() {
                this.access(address + (n * ACCESS) as u32, Access::Write(part), &deadline)?;
            }
            Ok(())
        };
        write(self).during("MediaTek memory write")
    }

    /// Sends code to `address` (SEND_DA). `data` ends in a signature of
    /// `signature` bytes, which a chip without DA authentication, or a
    /// patched preloader, does not check.
    pub fn send_da(&mut self, address: u32, data: &[u8], signature: u32, timeout: Duration) -> Result<(), Error> {
        self.send(address, data, signature, &Deadline::after(timeout)).during("MediaTek SEND_DA")
    }

    /// Starts the code at `address` (JUMP_DA). Its status is the last thing
    /// the device sends before it goes; a lost one leaves the start
    /// [`Sent::Unconfirmed`].
    pub fn jump_da(&mut self, address: u32, timeout: Duration) -> Result<Sent, Error> {
        let deadline = Deadline::after(timeout);
        let jump = |this: &mut Self| -> Result<Sent, Fault> {
            this.echo(&[JUMP_DA], &deadline)?;
            this.echo(&address.to_be_bytes(), &deadline)?;
            match this.status(&deadline) {
                Ok(()) => Ok(Sent::Acknowledged),
                Err(fault) if matches!(fault.kind, Kind::Timeout | Kind::Disconnected) => Ok(Sent::Unconfirmed),
                Err(fault) => Err(fault),
            }
        };
        jump(self).during("MediaTek JUMP_DA")
    }

    fn shake(&mut self, deadline: &Deadline) -> Result<(), Fault> {
        let first = HANDSHAKE[0];
        // The preloader greets (READY, every 20 ms) until an a0, which its
        // listener takes; its handshake routine then wants the whole
        // handshake within 300 ms. So: that a0, what came before read away,
        // and the handshake at once.
        if self.drain(Duration::from_millis(100), deadline)? > 0 {
            self.serial.write(&[first], deadline.left()?)?;
            std::thread::sleep(Duration::from_millis(100));
            self.drain(Duration::from_millis(20), deadline)?;
        }
        self.serial.write(&[first], deadline.left()?)?;
        loop {
            let mut answer = [0u8; 1];
            match self.serial.read(&mut answer, deadline.left()?.min(Duration::from_millis(300))) {
                // Nothing more to come: ask again.
                Err(fault) if fault.kind == Kind::Timeout => self.serial.write(&[first], deadline.left()?)?,
                Err(fault) => return Err(fault),
                // Past the handshake: the command loop echoes every byte.
                Ok(_) if answer[0] == first => return Ok(()),
                Ok(_) if answer[0] == !first => break,
                // A greeting (READY) or a stray byte, read away.
                Ok(_) => {}
            }
        }
        for &byte in &HANDSHAKE[1..] {
            self.serial.write(&[byte], deadline.left()?)?;
            let answer = self.bytes(1, deadline)?[0];
            if answer != !byte {
                return Err(Fault::unexpected(format!("the handshake byte {byte:#04x} was answered with {answer:#04x}")));
            }
        }
        Ok(())
    }

    /// Reads away what comes until nothing has come for `gap`, at most a
    /// second; returns how much that was.
    fn drain(&mut self, gap: Duration, deadline: &Deadline) -> Result<usize, Fault> {
        let until = std::time::Instant::now() + Duration::from_secs(1);
        let mut total = 0;
        while std::time::Instant::now() < until {
            let mut buffer = [0u8; 256];
            match self.serial.read(&mut buffer, deadline.left()?.min(gap)) {
                Ok(n) => total += n,
                Err(fault) if fault.kind == Kind::Timeout => break,
                Err(fault) => return Err(fault),
            }
        }
        Ok(total)
    }

    fn open_access(&mut self, register_access: u32, watchdog: u32, deadline: &Deadline) -> Result<(), Fault> {
        // Unlocked earlier (the ROM keeps it until it resets): the read
        // works already, and the priming below would not be answered.
        match self.access(0, Access::Read(0x40), deadline) {
            Ok(_) => return Ok(()),
            Err(fault) if fault.kind == Kind::Stall => {}
            Err(fault) => return Err(fault),
        }
        // The ROM's state before the requests, as the bug needs it: one
        // register access and one read, answered or refused.
        match self.access(0, Access::Read(1), deadline) {
            Ok(_) => {}
            Err(fault) if fault.kind == Kind::Stall => {}
            Err(fault) => return Err(fault),
        }
        match self.read32(watchdog + 0x50, deadline) {
            Ok(_) => {}
            Err(fault) if fault.kind == Kind::Stall => {}
            Err(fault) => return Err(fault),
        }
        let usb = self.usb.as_mut().ok_or_else(|| Fault::new(Kind::WrongMode, "only the boot ROM is unlocked"))?;
        let coding = usb.control_in(class(GET_LINE_CODING), 7, deadline.left()?)?;
        if coding.len() != 7 {
            return Err(Fault::unexpected(format!("a line coding of {} bytes", coding.len())));
        }
        // The three high bytes of the pointer, then four below it.
        let targets = [5, 6, 7].map(|n| register_access + n).into_iter().chain([2, 3, 4, 5].map(|n| register_access - n));
        for target in targets {
            let mut tail = coding.clone();
            tail.push(0);
            tail.extend(target.to_le_bytes());
            // Both requests may stall: what counts is the byte they clear.
            let _ = usb.control_out(class(SET_LINE_CODING), &tail, deadline.left()?);
            let descriptor = Request { target: Target::StandardDevice, request: GET_DESCRIPTOR, value: BAD_CONFIGURATION };
            let _ = usb.control_in(descriptor, 9, deadline.left()?);
        }
        self.access(0, Access::Read(0x40), deadline).map(|_| ()).map_err(|fault| match fault.kind {
            Kind::Stall => Fault::unexpected("the boot ROM still refuses the read at address 0"),
            _ => fault,
        })
    }

    fn read32(&mut self, address: u32, deadline: &Deadline) -> Result<u32, Fault> {
        self.echo(&[READ32], deadline)?;
        self.echo(&address.to_be_bytes(), deadline)?;
        self.echo(&1u32.to_be_bytes(), deadline)?;
        self.status(deadline)?;
        let value = self.word(deadline)?;
        self.status(deadline)?;
        Ok(value)
    }

    fn access(&mut self, address: u32, access: Access, deadline: &Deadline) -> Result<Vec<u8>, Fault> {
        let (mode, length) = match access {
            Access::Read(length) => (0u32, length),
            Access::Write(data) => (1u32, data.len()),
        };
        self.echo(&[REGISTER_ACCESS], deadline)?;
        self.echo(&mode.to_be_bytes(), deadline)?;
        self.echo(&address.to_be_bytes(), deadline)?;
        self.echo(&(length as u32).to_be_bytes(), deadline)?;
        self.status(deadline)?;
        let read = match access {
            Access::Read(length) => self.bytes(length, deadline)?,
            Access::Write(data) => {
                self.serial.write(data, deadline.left()?)?;
                Vec::new()
            }
        };
        self.status(deadline)?;
        Ok(read)
    }

    fn send(&mut self, address: u32, data: &[u8], signature: u32, deadline: &Deadline) -> Result<(), Fault> {
        if data.is_empty() || data.len() % 2 != 0 {
            return Err(Fault::invalid("SEND_DA takes an even number of bytes"));
        }
        self.echo(&[SEND_DA], deadline)?;
        self.echo(&address.to_be_bytes(), deadline)?;
        self.echo(&(data.len() as u32).to_be_bytes(), deadline)?;
        self.echo(&signature.to_be_bytes(), deadline)?;
        self.status(deadline)?;
        for part in data.chunks(SEND) {
            self.serial.write(part, deadline.left()?)?;
        }
        let sum = self.word16(deadline)?;
        let ours = checksum(data);
        if sum != ours {
            return Err(Fault::unexpected(format!("the device's checksum {sum:#06x} differs from {ours:#06x}")));
        }
        self.status(deadline)
    }

    fn echo(&mut self, data: &[u8], deadline: &Deadline) -> Result<(), Fault> {
        self.serial.write(data, deadline.left()?)?;
        let back = self.bytes(data.len(), deadline)?;
        if back != data {
            return Err(Fault::unexpected(format!("sent {}, echoed {}", hex(data), hex(&back))));
        }
        Ok(())
    }

    /// A status word: zero is success, anything else a refusal.
    fn status(&mut self, deadline: &Deadline) -> Result<(), Fault> {
        match self.word16(deadline)? {
            0 => Ok(()),
            code => Err(Fault::new(Kind::Stall, format!("status {code:#06x}"))),
        }
    }

    fn word16(&mut self, deadline: &Deadline) -> Result<u16, Fault> {
        let b = self.bytes(2, deadline)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn word(&mut self, deadline: &Deadline) -> Result<u32, Fault> {
        let b = self.bytes(4, deadline)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn bytes(&mut self, length: usize, deadline: &Deadline) -> Result<Vec<u8>, Fault> {
        let mut out = vec![0u8; length];
        let mut have = 0;
        while have < length {
            have += self.serial.read(&mut out[have..], deadline.left()?)?;
        }
        Ok(out)
    }
}

/// The download port on Linux: both CDC interfaces taken from cdc_acm, the
/// stream on the data interface's bulk endpoints.
#[cfg(target_os = "linux")]
mod linux {
    use crate::discovery::location;
    use crate::error::{Fault, Kind};
    use crate::wire::{Deadline, Port, Serial};
    use crate::Device;
    use nusb::descriptors::TransferType;
    use nusb::transfer::{Bulk, Buffer, In, Out};
    use nusb::MaybeFuture;
    use std::time::Duration;

    pub(super) struct Stream {
        _data: nusb::Interface,
        input: nusb::Endpoint<Bulk, In>,
        output: nusb::Endpoint<Bulk, Out>,
        pending: Vec<u8>,
        position: usize,
    }

    #[track_caller]
    pub(super) fn open(device: &Device) -> Result<(Stream, Port), Fault> {
        crate::guard::fault("opening a USB device")?;
        let info = nusb::list_devices()
            .wait()?
            .find(|info| crate::Mode::from_ids(info.vendor_id(), info.product_id()) == Some(device.mode) && location(info) == device.location)
            .ok_or_else(|| Fault::new(Kind::Disconnected, format!("nothing in {} mode at {}", device.mode.as_str(), device.location)))?;
        let opened = crate::error::open_device(&info)?;
        // Most MediaTek download ports list the CDC control interface first
        // (interface 0) and the data interface (class 0x0a, the bulk
        // endpoints) second, but the Fire TV Stick (tank) preloader reverses
        // them. Pick each interface by its class, not its position, so either
        // order works.
        const CDC_DATA: u8 = 0x0a;
        let data_number = info
            .interfaces()
            .find(|i| i.class() == CDC_DATA)
            .map(|i| i.interface_number())
            .ok_or_else(|| Fault::unexpected("no CDC data interface"))?;
        let control_number = info
            .interfaces()
            .map(|i| i.interface_number())
            .find(|&n| n != data_number)
            .unwrap_or(if data_number == 0 { 1 } else { 0 });
        let control = opened.detach_and_claim_interface(control_number).wait()?;
        let data = opened.detach_and_claim_interface(data_number).wait()?;
        let endpoint = |input: bool| {
            data.descriptor()
                .and_then(|d| d.endpoints().find(|e| e.transfer_type() == TransferType::Bulk && (e.address() & 0x80 != 0) == input).map(|e| e.address()))
                .ok_or_else(|| Fault::unexpected("the CDC data interface has no bulk endpoints"))
        };
        let input = data.endpoint::<Bulk, In>(endpoint(true)?)?;
        let output = data.endpoint::<Bulk, Out>(endpoint(false)?)?;
        let stream = Stream { _data: data, input, output, pending: Vec::new(), position: 0 };
        Ok((stream, Port::claimed(opened, control)))
    }

    impl Serial for Stream {
        fn read(&mut self, data: &mut [u8], timeout: Duration) -> Result<usize, Fault> {
            let deadline = Deadline::after(timeout);
            while self.position == self.pending.len() {
                let done = self.input.transfer_blocking(Buffer::new(0x4000), deadline.left()?);
                done.status?;
                self.pending = done.buffer[..done.actual_len].to_vec();
                self.position = 0;
            }
            let n = data.len().min(self.pending.len() - self.position);
            data[..n].copy_from_slice(&self.pending[self.position..self.position + n]);
            self.position += n;
            Ok(n)
        }

        fn write(&mut self, data: &[u8], timeout: Duration) -> Result<(), Fault> {
            let done = self.output.transfer_blocking(data.to_vec().into(), timeout);
            done.status?;
            if done.actual_len != data.len() {
                return Err(Fault::unexpected(format!("the device took {} of {} bytes", done.actual_len, data.len())));
            }
            Ok(())
        }
    }
}

enum Access<'a> {
    Read(usize),
    Write(&'a [u8]),
}

fn class(request: u8) -> Request {
    Request { target: Target::ClassInterface, request, value: 0 }
}

/// The 16-bit checksum SEND_DA answers with: the data's little-endian
/// halfwords XORed together.
pub fn checksum(data: &[u8]) -> u16 {
    data.chunks(2).fold(0, |sum, pair| sum ^ u16::from_le_bytes([pair[0], *pair.get(1).unwrap_or(&0)]))
}

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::fake::{FakeSerial, FakeUsb, Log, Op};

    const LONG: Duration = Duration::from_secs(5);

    fn download(incoming: &[u8], usb: Option<FakeUsb>) -> (Download, Log<u8>, Option<Log<Op>>) {
        let serial = FakeSerial { incoming: incoming.iter().copied().collect(), ..FakeSerial::default() };
        let written = serial.written.clone();
        let log = usb.as_ref().map(|u| u.log.clone());
        (Download { serial: Box::new(serial), usb: usb.map(|u| Box::new(u) as Box<dyn Usb>) }, written, log)
    }

    /// A device that sends nothing until asked (the empty chunk is a quiet
    /// moment), then answers one chunk per read.
    fn shaking(chunks: Vec<Vec<u8>>) -> (Download, Log<u8>) {
        let (mut d, written, _) = download(&[], None);
        d.serial = Box::new(Chunked { chunks: chunks.into(), written: written.clone() });
        (d, written)
    }

    #[test]
    fn a_fresh_boot_rom_takes_the_handshake() {
        let (mut d, written) = shaking(vec![vec![], vec![0x5f], vec![0xf5], vec![0xaf], vec![0xfa]]);
        d.handshake(LONG).unwrap();
        assert_eq!(*written.borrow(), HANDSHAKE);
    }

    #[test]
    fn the_preloader_greets_and_takes_a_first_a0_itself() {
        // READY until the first a0, the rest of it read away, then the answers.
        let (mut d, written) = shaking(vec![b"READYREADY".to_vec(), vec![], b"READY".to_vec(), vec![], vec![0x5f], vec![0xf5], vec![0xaf], vec![0xfa]]);
        d.handshake(LONG).unwrap();
        assert_eq!(*written.borrow(), [0xa0, 0xa0, 0x0a, 0x50, 0x05]);
    }

    #[test]
    fn a_boot_rom_past_the_handshake_echoes_a0() {
        let (mut d, written) = shaking(vec![vec![], vec![0xa0]]);
        d.handshake(LONG).unwrap();
        assert_eq!(*written.borrow(), [0xa0]);
    }

    #[test]
    fn a_wrong_handshake_answer_is_unexpected() {
        // 0x00 is no complement of 0x0a.
        let (mut d, _) = shaking(vec![vec![], vec![0x5f], vec![0x00]]);
        assert_eq!(d.handshake(LONG).unwrap_err().kind, Kind::Unexpected);
    }

    #[test]
    fn hw_code_and_target_config() {
        let (mut d, written, _) = download(&[0xfd, 0x81, 0x27, 0, 0, 0xd8, 0, 0, 0, 5, 0, 0], None);
        assert_eq!(d.hw_code(LONG).unwrap(), 0x8127);
        let config = d.target_config(LONG).unwrap();
        assert!(config.secure_boot() && config.da_authentication() && !config.serial_link_authentication());
        assert_eq!(*written.borrow(), [0xfd, 0xd8]);
    }

    #[test]
    fn a_refused_command_is_a_stall_with_its_status() {
        let (mut d, _, _) = download(&[0xda, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x40, 0x1d, 0x1b], None);
        let error = d.read(0, 0x40, LONG).unwrap_err();
        assert_eq!(error.kind, Kind::Stall);
        assert!(error.detail.contains("0x1d1b"), "{}", error.detail);
    }

    fn access_reply(mode: u32, address: u32, length: u32, data: &[u8]) -> Vec<u8> {
        let mut r = vec![REGISTER_ACCESS];
        for w in [mode, address, length] {
            r.extend(w.to_be_bytes());
        }
        r.extend([0, 0]);
        r.extend(data);
        r.extend([0, 0]);
        r
    }

    #[test]
    fn unlock_clears_seven_bytes_around_the_pointer_and_checks_the_read() {
        // Refused before the unlock.
        let mut incoming = vec![REGISTER_ACCESS];
        for w in [0u32, 0, 0x40] {
            incoming.extend(w.to_be_bytes());
        }
        incoming.extend([0x1d, 0x1b]);
        incoming.extend(access_reply(0, 0, 1, &[0]));
        incoming.extend([READ32]);
        incoming.extend(0x1000_7050u32.to_be_bytes());
        incoming.extend(1u32.to_be_bytes());
        incoming.extend([0, 0, 0, 0, 0, 0, 0, 0]);
        incoming.extend(access_reply(0, 0, 0x40, &[0x11; 0x40]));
        let usb = FakeUsb::replying(&[&[0x00, 0xc2, 0x01, 0x00, 0x00, 0x00, 0x08]]);
        let (mut d, _, log) = download(&incoming, Some(usb));
        d.unlock(0xb740, 0x1000_7000, LONG).unwrap();
        let log = log.unwrap();
        let log = log.borrow();
        let cleared: Vec<u32> = log
            .iter()
            .filter_map(|op| match op {
                Op::Out(r, data) if r.request == SET_LINE_CODING => Some(u32::from_le_bytes(data[8..12].try_into().unwrap())),
                _ => None,
            })
            .collect();
        assert_eq!(cleared, [0xb745, 0xb746, 0xb747, 0xb73e, 0xb73d, 0xb73c, 0xb73b]);
        assert!(log.iter().all(|op| match op {
            Op::Out(_, data) => data.len() == 12 && data[..7] == [0x00, 0xc2, 0x01, 0x00, 0x00, 0x00, 0x08] && data[7] == 0,
            Op::In(r, _) => r.request == GET_LINE_CODING || (r.request == GET_DESCRIPTOR && r.value == 0x02ff),
            _ => false,
        }));
    }

    #[test]
    fn a_boot_rom_unlocked_before_is_left_as_it_is() {
        let usb = FakeUsb::default();
        let (mut d, _, log) = download(&access_reply(0, 0, 0x40, &[0x11; 0x40]), Some(usb));
        d.unlock(0xb740, 0x1000_7000, LONG).unwrap();
        assert!(log.unwrap().borrow().is_empty());
    }

    #[test]
    fn writes_go_in_parts_and_reads_come_back_whole() {
        let data = vec![7u8; ACCESS + 4];
        let mut incoming = access_reply(1, 0x200000, ACCESS as u32, &[]);
        incoming.extend(access_reply(1, 0x200000 + ACCESS as u32, 4, &[]));
        let (mut d, written, _) = download(&incoming, None);
        d.write(0x200000, &data, LONG).unwrap();
        assert_eq!(written.borrow().iter().filter(|&&b| b == 7).count(), data.len());
    }

    #[test]
    fn send_da_checks_the_device_checksum() {
        let data = [1u8, 2, 3, 4];
        let sum = checksum(&data);
        let mut incoming = vec![SEND_DA];
        for w in [0x8000_1000u32, 4, 0] {
            incoming.extend(w.to_be_bytes());
        }
        incoming.extend([0, 0]);
        incoming.extend(sum.to_be_bytes());
        incoming.extend([0, 0]);
        let (mut d, _, _) = download(&incoming, None);
        d.send_da(0x8000_1000, &data, 0, LONG).unwrap();
        assert_eq!(sum, 0x0201 ^ 0x0403);

        incoming = vec![SEND_DA];
        for w in [0x8000_1000u32, 4, 0] {
            incoming.extend(w.to_be_bytes());
        }
        incoming.extend([0, 0, 0xde, 0xad, 0, 0]);
        let (mut d, _, _) = download(&incoming, None);
        assert_eq!(d.send_da(0x8000_1000, &data, 0, LONG).unwrap_err().kind, Kind::Unexpected);
    }

    #[test]
    fn a_jump_whose_status_is_lost_is_unconfirmed() {
        let mut incoming = vec![JUMP_DA];
        incoming.extend(0x200000u32.to_be_bytes());
        let (mut d, _, _) = download(&incoming, None);
        assert_eq!(d.jump_da(0x200000, LONG).unwrap(), Sent::Unconfirmed);
        incoming.extend([0, 0]);
        let (mut d, _, _) = download(&incoming, None);
        assert_eq!(d.jump_da(0x200000, LONG).unwrap(), Sent::Acknowledged);
    }

    /// A serial port that hands over one scripted chunk per read.
    struct Chunked {
        chunks: std::collections::VecDeque<Vec<u8>>,
        written: Log<u8>,
    }

    impl Serial for Chunked {
        fn read(&mut self, data: &mut [u8], _: Duration) -> Result<usize, Fault> {
            let chunk = self.chunks.pop_front().filter(|c| !c.is_empty()).ok_or_else(|| Fault::new(Kind::Timeout, "timed out"))?;
            data[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
        fn write(&mut self, data: &[u8], _: Duration) -> Result<(), Fault> {
            self.written.borrow_mut().extend_from_slice(data);
            Ok(())
        }
    }
}
