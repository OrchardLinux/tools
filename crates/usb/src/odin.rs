//! Samsung's download mode (USB `04e8:685d`), the protocol Odin and Heimdall
//! speak: enough to read the phone's partition table (PIT) and write one
//! partition from a buffer, then restart the phone.
//!
//! What goes over the wire follows Heimdall (github.com/Benjamin-Dobell/
//! Heimdall and Henrik Grimler's continuation, MIT licence): its
//! `BridgeManager.cpp` (handshake, session, PIT and file transfers) and the
//! packet classes beside it. Written here from that description, not
//! copied.
//!
//! The link is the phone's CDC data interface (class 0x0a), two bulk
//! endpoints. The host says `ODIN`, the phone `LOKE`. Every request is a
//! 1024-byte control packet of little-endian words, the first its kind
//! (0x64 session, 0x65 PIT, 0x66 file transfer, 0x67 end of session), the
//! second its request, then arguments, followed by an empty transfer. Every
//! answer is 8 bytes: the kind it answers and a value. A file goes in
//! sequences of parts of one fixed size, each part answered with its index;
//! a sequence ends with a packet that names the partition.
use crate::error::{During, Fault, Kind};
use crate::fastboot::Link;
use crate::wire::Deadline;
use crate::{Device, Error, Mode, Sent};
use std::time::Duration;

const CONTROL: usize = 1024;
const ANSWER: usize = 8;
/// The PIT comes in parts of at most this many bytes.
const PIT_PART: usize = 500;

const SESSION: u32 = 0x64;
const PIT: u32 = 0x65;
const FILE: u32 = 0x66;
const END: u32 = 0x67;
/// File parts are answered with this kind.
const PART: u32 = 0x00;

/// Session requests.
const BEGIN: u32 = 0;
const TOTAL_BYTES: u32 = 2;
const PART_SIZE: u32 = 5;
/// The protocol version the session is begun with (Heimdall's).
const VERSION: u32 = 4;

/// PIT and file transfer requests.
const FLASH: u32 = 0;
const DUMP: u32 = 1;
const SEQUENCE: u32 = 2;
const DONE: u32 = 3;

/// End of session requests.
const END_SESSION: u32 = 0;
const REBOOT: u32 = 1;

/// How long one packet may take each way (Heimdall's 3 s), and an empty
/// transfer (100 ms, its failure ignored).
const PACKET: Duration = Duration::from_secs(3);
const EMPTY: Duration = Duration::from_millis(100);

/// A device in [`Mode::SamsungDownload`], once [`Odin::handshake`] is done.
pub struct Odin {
    link: Box<dyn Link>,
    /// Bytes of one file part, and parts of one sequence: 128 KiB and 800
    /// by default, 1 MiB and 30 where the phone takes a larger part.
    part: usize,
    parts: usize,
    /// How long the phone may take to write a sequence.
    sequence_wait: Duration,
}

/// The CDC data interface download mode talks over.
const CDC_DATA: u8 = 0x0a;

impl Odin {
    /// Opens the download interface of a device in [`Mode::SamsungDownload`].
    #[track_caller]
    pub fn open(device: &Device) -> Result<Odin, Error> {
        crate::guard::refuse("open Samsung's download mode")?;
        let open = || -> Result<Odin, Fault> {
            crate::wire::expect_mode(device, Mode::SamsungDownload)?;
            let cdc = |i: &nusb::InterfaceInfo| i.class() == CDC_DATA;
            Ok(Odin::over(Box::new(crate::fastboot::bulk::open(
                device,
                "Samsung download",
                cdc,
            )?)))
        };
        crate::error::denied_a_while(open).during("open Samsung's download mode")
    }

    pub(crate) fn over(link: Box<dyn Link>) -> Odin {
        Odin {
            link,
            part: 128 << 10,
            parts: 800,
            sequence_wait: Duration::from_secs(30),
        }
    }

    /// `ODIN`, answered `LOKE`.
    pub fn handshake(&mut self, timeout: Duration) -> Result<(), Error> {
        let deadline = Deadline::after(timeout);
        let mut greet = || -> Result<(), Fault> {
            self.link.write(b"ODIN", short(&deadline)?)?;
            let answer = self.link.read(short(&deadline)?)?;
            match &answer[..] {
                b"LOKE" => Ok(()),
                other => Err(Fault::unexpected(format!(
                    "the phone answered {:?}, not LOKE",
                    String::from_utf8_lossy(other)
                ))),
            }
        };
        greet().during("greet Samsung's download mode")
    }

    /// Begins the session. A phone that answers with a part size takes
    /// 1 MiB parts, asked for at once.
    pub fn begin_session(&mut self, timeout: Duration) -> Result<(), Error> {
        let deadline = Deadline::after(timeout);
        let mut begin = || -> Result<(), Fault> {
            let larger = self.request(SESSION, &[BEGIN, VERSION], &deadline)?;
            if larger != 0 {
                let size = 1 << 20;
                match self.request(SESSION, &[PART_SIZE, size as u32], &deadline)? {
                    0 => {}
                    other => {
                        return Err(Fault::unexpected(format!(
                            "the phone answered the part size with {other}"
                        )))
                    }
                }
                self.part = size;
                self.parts = 30;
                self.sequence_wait = Duration::from_secs(120);
            }
            Ok(())
        };
        begin().during("begin a download mode session")
    }

    /// Tells the phone how many bytes the session sends in all.
    pub fn total_bytes(&mut self, bytes: u64, timeout: Duration) -> Result<(), Error> {
        let deadline = Deadline::after(timeout);
        let words = [TOTAL_BYTES, bytes as u32, (bytes >> 32) as u32];
        match self.request(SESSION, &words, &deadline) {
            Ok(0) => Ok(()),
            Ok(other) => Err(Fault::unexpected(format!(
                "the phone answered the session's size with {other}"
            ))),
            Err(fault) => Err(fault),
        }
        .during("give the session's size")
    }

    /// The phone's partition table (`orchard_formats::samsung_pit`).
    pub fn pit(&mut self, timeout: Duration) -> Result<Vec<u8>, Error> {
        let deadline = Deadline::after(timeout);
        let mut read = || -> Result<Vec<u8>, Fault> {
            let size = self.request(PIT, &[DUMP], &deadline)? as usize;
            if size == 0 || size > 1 << 20 {
                return Err(Fault::unexpected(format!("a PIT of {size} bytes")));
            }
            let count = size.div_ceil(PIT_PART);
            let mut pit = Vec::with_capacity(size);
            for index in 0..count {
                self.control(PIT, &[SEQUENCE, index as u32], &deadline)?;
                let part = self.link.read(short(&deadline)?)?;
                if part.is_empty() || part.len() > PIT_PART {
                    return Err(Fault::unexpected(format!(
                        "a PIT part of {} bytes",
                        part.len()
                    )));
                }
                pit.extend_from_slice(&part);
            }
            // An empty transfer follows the last part.
            let _ = self.link.read(EMPTY);
            self.request(PIT, &[DONE], &deadline)?;
            pit.truncate(size);
            Ok(pit)
        };
        read().during("read the phone's partition table")
    }

    /// Writes `data` into the partition the PIT knows by `identifier`, on
    /// the storage of `device_type` (the entry's own two values). Only a
    /// partition the application processor writes (not the modem's).
    /// `progress` hears the bytes sent so far.
    pub fn flash(
        &mut self,
        identifier: u32,
        device_type: u32,
        data: &[u8],
        timeout: Duration,
        progress: &mut dyn FnMut(usize),
    ) -> Result<(), Error> {
        let deadline = Deadline::after(timeout);
        let mut send = || -> Result<(), Fault> {
            if data.is_empty() {
                return Err(Fault::invalid("nothing to write"));
            }
            self.request(FILE, &[FLASH], &deadline)?;
            let sequence = self.part * self.parts;
            let count = data.len().div_ceil(sequence);
            let mut sent = 0;
            for (index, bytes) in data.chunks(sequence).enumerate() {
                let parts = bytes.len().div_ceil(self.part);
                self.request(FILE, &[SEQUENCE, (parts * self.part) as u32], &deadline)?;
                for (number, chunk) in bytes.chunks(self.part).enumerate() {
                    if number > 0 {
                        let _ = self.link.write(&[], EMPTY);
                    }
                    // Every part is sent whole, the last one padded.
                    let mut part = chunk.to_vec();
                    part.resize(self.part, 0);
                    self.link.write(&part, short(&deadline)?)?;
                    match answer(&self.link.read(short(&deadline)?)?)? {
                        (PART, n) if n as usize == number => {}
                        (PART, n) => {
                            return Err(Fault::unexpected(format!(
                                "the phone took part {n}, not {number}"
                            )))
                        }
                        (kind, _) => return Err(answer_of(kind, PART)),
                    }
                    sent += chunk.len();
                    progress(sent);
                }
                // The sequence's end names the partition: to the phone
                // (destination 0), its bytes, then 0, the storage, the
                // partition and whether this is the file's last sequence.
                let last = u32::from(index + 1 == count);
                let end = packet(
                    FILE,
                    &[
                        DONE,
                        0,
                        bytes.len() as u32,
                        0,
                        device_type,
                        identifier,
                        last,
                    ],
                );
                let _ = self.link.write(&[], EMPTY);
                self.link.write(&end, short(&deadline)?)?;
                let _ = self.link.write(&[], EMPTY);
                let wait = self.sequence_wait.min(deadline.left()?);
                match answer(&self.link.read(wait)?)? {
                    (FILE, _) => {}
                    (kind, _) => return Err(answer_of(kind, FILE)),
                }
            }
            Ok(())
        };
        send().during("write a partition in download mode")
    }

    /// Ends the session.
    pub fn end_session(&mut self, timeout: Duration) -> Result<(), Error> {
        let deadline = Deadline::after(timeout);
        self.request(END, &[END_SESSION], &deadline)
            .map(|_| ())
            .during("end the download mode session")
    }

    /// Restarts the phone, after [`Odin::end_session`]. It may leave the
    /// bus before its answer arrives: then only what enumerates next tells.
    pub fn reboot(&mut self, timeout: Duration) -> Result<Sent, Error> {
        let deadline = Deadline::after(timeout);
        match self.request(END, &[REBOOT], &deadline) {
            Ok(_) => Ok(Sent::Acknowledged),
            Err(fault)
                if matches!(fault.kind, Kind::Disconnected | Kind::Fault | Kind::Timeout) =>
            {
                Ok(Sent::Unconfirmed)
            }
            Err(fault) => Err(fault).during("restart the phone from download mode"),
        }
    }

    /// Sends a control packet of `kind` with `words`, then an empty transfer.
    fn control(&mut self, kind: u32, words: &[u32], deadline: &Deadline) -> Result<(), Fault> {
        self.link.write(&packet(kind, words), short(deadline)?)?;
        let _ = self.link.write(&[], EMPTY);
        Ok(())
    }

    /// [`Odin::control`] and its answer of the same kind: the answer's value.
    fn request(&mut self, kind: u32, words: &[u32], deadline: &Deadline) -> Result<u32, Fault> {
        self.control(kind, words, deadline)?;
        match answer(&self.link.read(short(deadline)?)?)? {
            (k, value) if k == kind => Ok(value),
            (k, _) => Err(answer_of(k, kind)),
        }
    }
}

/// The time for one packet: Heimdall's, within what is left.
fn short(deadline: &Deadline) -> Result<Duration, Fault> {
    Ok(deadline.left()?.min(PACKET))
}

/// A control packet: `kind`, then `words`, little-endian, zero-padded.
fn packet(kind: u32, words: &[u32]) -> Vec<u8> {
    let mut packet = vec![0u8; CONTROL];
    for (i, word) in std::iter::once(&kind).chain(words).enumerate() {
        packet[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    packet
}

/// An 8-byte answer: its kind and value.
fn answer(bytes: &[u8]) -> Result<(u32, u32), Fault> {
    if bytes.len() != ANSWER {
        return Err(Fault::unexpected(format!(
            "an answer of {} bytes, not {ANSWER}",
            bytes.len()
        )));
    }
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
    Ok((word(0), word(4)))
}

fn answer_of(got: u32, wanted: u32) -> Fault {
    Fault::unexpected(format!("the phone answered kind {got:#x}, not {wanted:#x}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    /// A phone that answers each read from a script and records writes.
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

    fn odin(replies: Vec<Result<Vec<u8>, Fault>>) -> (Odin, Arc<Mutex<Vec<Vec<u8>>>>) {
        let written = Arc::new(Mutex::new(Vec::new()));
        let link = Scripted {
            replies: replies.into(),
            written: written.clone(),
        };
        (Odin::over(Box::new(link)), written)
    }

    fn says(kind: u32, value: u32) -> Result<Vec<u8>, Fault> {
        let mut answer = kind.to_le_bytes().to_vec();
        answer.extend_from_slice(&value.to_le_bytes());
        Ok(answer)
    }

    /// The words at the start of a written control packet.
    fn words(packet: &[u8], n: usize) -> Vec<u32> {
        assert_eq!(packet.len(), CONTROL);
        (0..n)
            .map(|i| u32::from_le_bytes(packet[i * 4..i * 4 + 4].try_into().unwrap()))
            .collect()
    }

    /// The writes that aren't empty transfers.
    fn sent(written: &Arc<Mutex<Vec<Vec<u8>>>>) -> Vec<Vec<u8>> {
        written
            .lock()
            .unwrap()
            .iter()
            .filter(|w| !w.is_empty())
            .cloned()
            .collect()
    }

    const T: Duration = Duration::from_secs(60);

    #[test]
    fn handshake_says_odin_and_wants_loke() {
        let (mut phone, written) = odin(vec![Ok(b"LOKE".to_vec())]);
        phone.handshake(T).unwrap();
        assert_eq!(written.lock().unwrap()[0], b"ODIN");
        let (mut phone, _) = odin(vec![Ok(b"NOPE".to_vec())]);
        assert_eq!(phone.handshake(T).unwrap_err().kind, Kind::Unexpected);
    }

    #[test]
    fn a_session_with_larger_parts_asks_for_one_mebibyte() {
        let (mut phone, written) = odin(vec![says(SESSION, 0x20000), says(SESSION, 0)]);
        phone.begin_session(T).unwrap();
        let sent = sent(&written);
        assert_eq!(words(&sent[0], 3), [SESSION, BEGIN, VERSION]);
        assert_eq!(words(&sent[1], 3), [SESSION, PART_SIZE, 1 << 20]);
        assert_eq!((phone.part, phone.parts), (1 << 20, 30));
        // Each control packet is followed by an empty transfer.
        let all = written.lock().unwrap();
        assert!(all[1].is_empty() && all[3].is_empty());
    }

    #[test]
    fn a_session_without_a_part_size_keeps_the_default() {
        let (mut phone, written) = odin(vec![says(SESSION, 0)]);
        phone.begin_session(T).unwrap();
        assert_eq!(sent(&written).len(), 1);
        assert_eq!((phone.part, phone.parts), (128 << 10, 800));
    }

    #[test]
    fn total_bytes_splits_the_size_into_two_words() {
        let (mut phone, written) = odin(vec![says(SESSION, 0)]);
        phone.total_bytes(0x1_0000_0010, T).unwrap();
        assert_eq!(
            words(&sent(&written)[0], 4),
            [SESSION, TOTAL_BYTES, 0x10, 1]
        );
        let (mut phone, _) = odin(vec![says(SESSION, 1)]);
        assert_eq!(phone.total_bytes(1, T).unwrap_err().kind, Kind::Unexpected);
    }

    #[test]
    fn the_pit_is_read_in_parts_of_500_bytes() {
        let pit: Vec<u8> = (0..1100u32).map(|i| i as u8).collect();
        let (mut phone, written) = odin(vec![
            says(PIT, 1100),
            Ok(pit[..500].to_vec()),
            Ok(pit[500..1000].to_vec()),
            Ok(pit[1000..].to_vec()),
            Ok(Vec::new()),
            says(PIT, 0),
        ]);
        assert_eq!(phone.pit(T).unwrap(), pit);
        let sent = sent(&written);
        assert_eq!(words(&sent[0], 2), [PIT, DUMP]);
        assert_eq!(words(&sent[1], 3), [PIT, SEQUENCE, 0]);
        assert_eq!(words(&sent[3], 3), [PIT, SEQUENCE, 2]);
        assert_eq!(words(&sent[4], 2), [PIT, DONE]);
    }

    #[test]
    fn a_partition_goes_in_whole_parts_and_its_end_names_it() {
        // 128 KiB parts: 300 KiB is three parts, the last padded.
        let data = vec![0x5a; 300 << 10];
        let (mut phone, written) = odin(vec![
            says(FILE, 0),
            says(FILE, 0),
            says(PART, 0),
            says(PART, 1),
            says(PART, 2),
            says(FILE, 0),
        ]);
        let mut heard = Vec::new();
        phone
            .flash(20, 2, &data, T, &mut |n| heard.push(n))
            .unwrap();
        assert_eq!(heard, [128 << 10, 256 << 10, 300 << 10]);
        let sent = sent(&written);
        assert_eq!(words(&sent[0], 2), [FILE, FLASH]);
        assert_eq!(words(&sent[1], 3), [FILE, SEQUENCE, 3 * (128 << 10)]);
        assert!(sent[2..5].iter().all(|p| p.len() == 128 << 10));
        assert!(sent[4][(300 - 256) << 10..].iter().all(|&b| b == 0));
        assert_eq!(words(&sent[5], 8), [FILE, DONE, 0, 300 << 10, 0, 2, 20, 1]);
        // Parts after the first, and the end, have empty transfers around them.
        let all = written.lock().unwrap();
        let empties = all.iter().filter(|w| w.is_empty()).count();
        assert_eq!(empties, 2 + 2 + 2);
    }

    #[test]
    fn a_large_file_takes_several_sequences_and_only_the_last_says_so() {
        let (mut phone, written) = odin(vec![says(SESSION, 1), says(SESSION, 0)]);
        phone.begin_session(T).unwrap();
        written.lock().unwrap().clear();
        phone.parts = 2;
        // 2 MiB sequences: 5 MiB is three, of 2, 2 and 1 parts.
        let data = vec![1u8; 5 << 20];
        let mut replies = vec![says(FILE, 0)];
        for parts in [2, 2, 1] {
            replies.push(says(FILE, 0));
            replies.extend((0..parts).map(|n| says(PART, n)));
            replies.push(says(FILE, 0));
        }
        let link = Scripted {
            replies: replies.into(),
            written: written.clone(),
        };
        phone.link = Box::new(link);
        phone.flash(20, 2, &data, T, &mut |_| {}).unwrap();
        let ends: Vec<Vec<u32>> = sent(&written)
            .iter()
            .filter(|p| p.len() == CONTROL && words(p, 2) == [FILE, DONE])
            .map(|p| words(p, 8))
            .collect();
        assert_eq!(ends.len(), 3);
        assert_eq!(ends[0][3], 2 << 20);
        assert_eq!(ends[2][3], 1 << 20);
        assert_eq!(ends.iter().map(|e| e[7]).collect::<Vec<_>>(), [0, 0, 1]);
    }

    #[test]
    fn a_part_answered_out_of_order_stops_the_write() {
        let (mut phone, _) = odin(vec![says(FILE, 0), says(FILE, 0), says(PART, 3)]);
        let error = phone.flash(20, 2, &[1; 10], T, &mut |_| {}).unwrap_err();
        assert_eq!(error.kind, Kind::Unexpected);
        assert!(error.detail.contains("part 3"));
    }

    #[test]
    fn the_end_and_the_restart() {
        let (mut phone, written) = odin(vec![says(END, 0), says(END, 0)]);
        phone.end_session(T).unwrap();
        assert_eq!(phone.reboot(T).unwrap(), Sent::Acknowledged);
        let sent = sent(&written);
        assert_eq!(words(&sent[0], 2), [END, END_SESSION]);
        assert_eq!(words(&sent[1], 2), [END, REBOOT]);
        let (mut phone, _) = odin(vec![Err(Fault::new(Kind::Disconnected, "gone"))]);
        assert_eq!(phone.reboot(T).unwrap(), Sent::Unconfirmed);
    }

    #[test]
    fn an_answer_of_another_kind_is_unexpected() {
        let (mut phone, _) = odin(vec![says(PIT, 0)]);
        assert_eq!(phone.end_session(T).unwrap_err().kind, Kind::Unexpected);
        let (mut phone, _) = odin(vec![Ok(vec![0; 7])]);
        assert_eq!(phone.end_session(T).unwrap_err().kind, Kind::Unexpected);
    }
}
