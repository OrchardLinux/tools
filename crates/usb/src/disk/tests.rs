//! The host side against a fake disk program that speaks the contract from
//! the device's side.
use super::*;
use std::sync::mpsc::{Receiver, Sender};

struct FakeOut(Sender<Vec<u8>>, usize);
impl Outbound for FakeOut {
    fn packet(&self) -> usize {
        self.1
    }

    fn write(&mut self, data: &[u8], _: &dyn Fn() -> bool) -> Result<(), Fault> {
        self.0.send(data.to_vec()).map_err(|_| Fault::new(Kind::Disconnected, "fake gone"))
    }
}

struct FakeIn(Receiver<Vec<u8>>);
impl Inbound for FakeIn {
    fn read(&mut self, timeout: Duration) -> Result<Vec<u8>, Fault> {
        match self.0.recv_timeout(timeout) {
            Ok(b) => Ok(b),
            Err(RecvTimeoutError::Timeout) => Err(Fault::new(Kind::Timeout, "quiet")),
            Err(RecvTimeoutError::Disconnected) => Err(Fault::new(Kind::Disconnected, "unplugged")),
        }
    }
}

/// A disk file of 1 MiB with a GPT header on 4096-byte sectors.
fn disk_file() -> (tempfile::TempDir, Disk) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("disk.img");
    let mut bytes = vec![0u8; 1 << 20];
    bytes[4096..4104].copy_from_slice(b"EFI PART");
    bytes[4096 + 56..4096 + 72].copy_from_slice(&[7u8; 16]);
    std::fs::write(&path, bytes).unwrap();
    let disk = Disk::open(&path).unwrap();
    (dir, disk)
}

fn request(kind: u16, handle: u64, offset: u64, length: u32, flags: u16) -> Vec<u8> {
    let mut out = REQUEST_MAGIC.to_be_bytes().to_vec();
    out.extend_from_slice(&flags.to_be_bytes());
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&handle.to_be_bytes());
    out.extend_from_slice(&offset.to_be_bytes());
    out.extend_from_slice(&length.to_be_bytes());
    out
}

thread_local! {
    /// How often the last session of this thread said the disk was taken.
    static ATTACHED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Runs a session against what the fake sends after its Hello answer
/// (status STATUS); returns how it ended and everything the host sent.
fn session(disk: &Disk, status: u32, sends: Vec<Vec<u8>>, close: bool) -> (End, Vec<u8>) {
    let (end, transfers) = session_transfers(disk, status, 0, 0, sends, close);
    (end, transfers.into_iter().flatten().collect())
}

fn session_transfers(
    disk: &Disk, status: u32, flags: u32, packet: usize, sends: Vec<Vec<u8>>, close: bool,
) -> (End, Vec<Vec<u8>>) {
    let (host_tx, dev_rx) = mpsc::channel::<Vec<u8>>();
    let (dev_tx, host_rx) = mpsc::channel::<Vec<u8>>();
    let device = std::thread::spawn(move || {
        let hello = dev_rx.recv().unwrap();
        let mut answer = b"ORDK".to_vec();
        answer.extend_from_slice(&1u32.to_le_bytes());
        answer.extend_from_slice(&status.to_le_bytes());
        answer.extend_from_slice(&flags.to_le_bytes());
        answer.extend_from_slice(&hello[16..32]);
        dev_tx.send(answer[..13].to_vec()).unwrap();
        dev_tx.send(answer[13..].to_vec()).unwrap();
        for piece in sends {
            // Split oddly, as USB transfers may.
            let (a, b) = piece.split_at(piece.len() / 3);
            dev_tx.send(a.to_vec()).unwrap();
            dev_tx.send(b.to_vec()).unwrap();
        }
        let mut seen = vec![hello];
        // Everything the host answers, until it lets the link go: a slow
        // fsync (a busy CI machine) may keep it quiet for a while.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match dev_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(more) => seen.push(more),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if std::time::Instant::now() < deadline => {}
                Err(_) => break,
            }
        }
        if close {
            drop(dev_tx);
        } else {
            std::mem::forget(dev_tx);
        }
        seen
    });
    ATTACHED.with(|told| told.set(0));
    let end = serve_link_told(disk, FakeOut(host_tx, packet), FakeIn(host_rx), &|| ATTACHED.with(|told| told.set(told.get() + 1)));
    (end, device.join().unwrap())
}

fn reply_of(handle: u64, error: u32) -> Vec<u8> {
    reply(handle, error)
}

#[test]
fn hello_names_the_disk_by_size_and_gpt_guid() {
    let (_dir, disk) = disk_file();
    let h = hello(&disk);
    assert_eq!(&h[..4], b"ORDK");
    assert_eq!(u32::from_le_bytes(h[4..8].try_into().unwrap()), 1);
    assert_eq!(u64::from_le_bytes(h[8..16].try_into().unwrap()), 1 << 20);
    assert_eq!(&h[16..], &[7u8; 16]);
}

#[test]
fn writes_reads_flush_and_trim_are_answered_from_the_file() {
    let (_dir, disk) = disk_file();
    let data: Vec<u8> = (0..8192u32).map(|i| (i % 251) as u8).collect();
    let mut write = request(1, 1, 65536, 8192, 1);
    write.extend_from_slice(&data);
    let sends = vec![write, request(0, 2, 65536, 8192, 0), request(3, 3, 0, 0, 0), request(4, 4, 0, 4096, 0), request(2, 5, 0, 0, 0)];
    let (end, seen) = session(&disk, 0, sends, false);
    assert!(matches!(end, End::Detached), "{end:?}");
    let mut expected = hello(&disk).to_vec();
    expected.extend(reply_of(1, 0));
    expected.extend(reply_of(2, 0));
    expected.extend(&data);
    expected.extend(reply_of(3, 0));
    expected.extend(reply_of(4, 0));
    assert_eq!(seen, expected);
    let mut back = vec![0u8; 8192];
    disk.file.read_exact_at(&mut back, 65536).unwrap();
    assert_eq!(back, data);
}

#[test]
fn a_request_outside_the_disk_is_refused_with_einval() {
    let (_dir, disk) = disk_file();
    let (end, seen) = session(&disk, 0, vec![request(0, 9, (1 << 20) - 4096, 8192, 0)], true);
    assert!(matches!(end, End::Lost(_)), "{end:?}");
    assert_eq!(&seen[HELLO..], &reply_of(9, EINVAL)[..]);
}

#[test]
fn another_disk_is_reported_and_nothing_served() {
    let (_dir, disk) = disk_file();
    let (end, seen) = session(&disk, 1, vec![], true);
    assert!(matches!(end, End::Refused(Status::OtherDisk)), "{end:?}");
    assert_eq!(seen.len(), HELLO);
}

/// "Served again" is said once the device took the disk in a session, and
/// never for one it refused.
#[test]
fn a_session_says_once_when_the_device_took_the_disk() {
    let (_dir, disk) = disk_file();
    let (end, _) = session(&disk, 0, vec![request(2, 1, 0, 0, 0)], false);
    assert!(matches!(end, End::Detached), "{end:?}");
    assert_eq!(ATTACHED.with(|told| told.get()), 1);
    let (end, _) = session(&disk, 1, vec![], true);
    assert!(matches!(end, End::Refused(_)), "{end:?}");
    assert_eq!(ATTACHED.with(|told| told.get()), 0);
}

#[test]
fn a_file_without_whole_blocks_or_a_gpt_is_not_a_disk() {
    let dir = tempfile::tempdir().unwrap();
    let odd = dir.path().join("odd.img");
    std::fs::write(&odd, vec![0u8; 5000]).unwrap();
    assert!(Disk::open(&odd).is_err());
    let blank = dir.path().join("blank.img");
    std::fs::write(&blank, vec![0u8; 8192]).unwrap();
    assert!(Disk::open(&blank).is_err());
}

#[test]
fn arm32_read_reply_chunks_end_on_short_packets_and_preserve_the_stream() {
    let (_dir, disk) = disk_file();
    let data: Vec<u8> = (0..16384).map(|i| (i % 251) as u8).collect();
    let mut write = request(1, 1, 65536, 16384, 0);
    write.extend_from_slice(&data);
    let requests = vec![write, request(0, 2, 65536, 16384, 0), request(2, 3, 0, 0, 0)];
    let (end, transfers) = session_transfers(
        &disk, 0, ARM32_OUT_CHUNKS | (1 << 31), 512, requests.clone(), false,
    );
    assert!(matches!(end, End::Detached), "{end:?}");
    assert_eq!(
        transfers.iter().map(Vec::len).collect::<Vec<_>>(),
        [32, 16, 8176, 8176, 48],
    );
    let mut expected = hello(&disk).to_vec();
    expected.extend(reply(1, 0));
    expected.extend(reply(2, 0));
    expected.extend(data);
    assert_eq!(transfers.into_iter().flatten().collect::<Vec<_>>(), expected);

    let (end, transfers) = session_transfers(&disk, 0, 0, 512, requests, false);
    assert!(matches!(end, End::Detached), "{end:?}");
    assert_eq!(transfers.iter().map(Vec::len).collect::<Vec<_>>(), [32, 16, 16400]);
    assert_eq!(transfers.into_iter().flatten().collect::<Vec<_>>(), expected);
}

#[test]
fn zlp_terminates_an_aligned_final_chunk_only_on_usb() {
    for (length, packet, expected) in [
        (511, 512, vec![511]),
        (512, 512, vec![512, 0]),
        (513, 512, vec![513]),
        (1024, 1024, vec![1024, 0]),
        (8176 + 512, 512, vec![8176, 512, 0]),
        (8176 + 1024, 1024, vec![8176, 1024, 0]),
        (8176 + 512, 0, vec![8176 + 512]),
        (8176 * 2, 64, vec![8176, 8176]),
        (64, 64, vec![64, 0]),
    ] {
        let (tx, rx) = mpsc::channel();
        write_answer(&mut FakeOut(tx, packet), &vec![0; length], ARM32_OUT_CHUNKS).unwrap();
        assert_eq!(rx.try_iter().map(|bytes| bytes.len()).collect::<Vec<_>>(), expected);
    }
}

/// The device's side of a link whose reads say when they stop.
struct WatchedIn(Receiver<Vec<u8>>, std::sync::Arc<std::sync::atomic::AtomicBool>);
impl Inbound for WatchedIn {
    fn read(&mut self, timeout: Duration) -> Result<Vec<u8>, Fault> {
        match self.0.recv_timeout(timeout) {
            Ok(b) if b.is_empty() => Err(Fault::new(Kind::Stall, "the device halted the endpoint")),
            Ok(b) => Ok(b),
            Err(RecvTimeoutError::Timeout) => Err(Fault::new(Kind::Timeout, "quiet")),
            Err(RecvTimeoutError::Disconnected) => Err(Fault::new(Kind::Disconnected, "unplugged")),
        }
    }
}
impl Drop for WatchedIn {
    fn drop(&mut self) {
        self.1.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Writes after the Hello fail, as when the device stops taking data.
struct FailingOut(usize);
impl Outbound for FailingOut {
    fn write(&mut self, _: &[u8], _: &dyn Fn() -> bool) -> Result<(), Fault> {
        self.0 += 1;
        if self.0 > 1 {
            return Err(Fault::new(Kind::Timeout, "the device's disk program stopped taking data"));
        }
        Ok(())
    }
}

fn attached_answer(disk: &Disk) -> Vec<u8> {
    let mut answer = b"ORDK".to_vec();
    answer.extend_from_slice(&1u32.to_le_bytes());
    answer.extend_from_slice(&0u32.to_le_bytes());
    answer.extend_from_slice(&0u32.to_le_bytes());
    answer.extend_from_slice(&disk.id);
    answer
}

#[test]
fn a_session_lost_on_a_write_leaves_no_reader_behind() {
    // A reader left over keeps the interface claimed and takes the next
    // session's transfers: its Hello answer, or requests sent again.
    let (_dir, disk) = disk_file();
    let (tx, rx) = mpsc::channel();
    let gone = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    tx.send(attached_answer(&disk)).unwrap();
    tx.send(request(3, 1, 0, 0, 0)).unwrap();
    let end = serve_link(&disk, FailingOut(0), WatchedIn(rx, gone.clone()));
    assert!(matches!(&end, End::Lost(e) if e.kind == Kind::Timeout), "{end:?}");
    assert!(gone.load(std::sync::atomic::Ordering::SeqCst), "the session's reader is still reading");
    drop(tx);
}

#[test]
fn a_halted_in_endpoint_ends_the_session_as_a_stall() {
    // The device ends a stuck session by halting its IN endpoint.
    let (_dir, disk) = disk_file();
    let (tx, rx) = mpsc::channel();
    let gone = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    tx.send(attached_answer(&disk)).unwrap();
    tx.send(Vec::new()).unwrap();
    let (out, _seen) = mpsc::channel();
    let end = serve_link(&disk, FakeOut(out, 0), WatchedIn(rx, gone.clone()));
    assert!(matches!(&end, End::Lost(e) if e.kind == Kind::Stall), "{end:?}");
    assert!(gone.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn a_read_ended_by_its_timeout_keeps_what_came() {
    use nusb::transfer::TransferError;
    assert_eq!(received(Err(TransferError::Cancelled), b"half").unwrap(), b"half");
    assert_eq!(received(Ok(()), b"whole").unwrap(), b"whole");
    assert_eq!(received(Err(TransferError::Cancelled), b"").unwrap_err().kind, Kind::Timeout);
    assert_eq!(received(Err(TransferError::Stall), b"x").unwrap_err().kind, Kind::Stall);
}
