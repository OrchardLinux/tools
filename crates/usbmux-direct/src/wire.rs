//! The usbmux packets on the USB bulk pipes, as a device running iOS
//! speaks them (the behaviour usbmuxd's device.c implements; this is our
//! own code).
//!
//! Every packet starts with a mux header, all fields big-endian:
//! protocol (u32), length of the whole packet (u32), and from protocol
//! version 2 on also a magic (u32), the sender's packet counter and the
//! last counter it saw from the other side (u16 each): 8 bytes before
//! version 2, 16 bytes after. The host sends the magic 0xfeedface; what a
//! device sends there differs (iOS 13.3 on an iPhone 7 Plus: 0xfaceface,
//! #395), and usbmuxd never reads it, so neither do we. The version
//! exchange itself uses the 8-byte form. TCP packets carry a plain 20-byte TCP header
//! (no options, no checksum) after the mux header.
use std::io;

/// The version exchange: major, minor, padding (u32 each).
pub const VERSION: u32 = 0;
/// The device's log lines: a kind byte (3 error, 5 warning, 7 info), text.
pub const CONTROL: u32 = 1;
/// Sent once after version 2 is agreed: a single byte 0x07.
pub const SETUP: u32 = 2;
/// TCP-like connections to ports on the device (IPPROTO_TCP).
pub const TCP: u32 = 6;
pub const MAGIC: u32 = 0xfeed_face;

/// The largest packet the host sends: three times usbfs's 16 KiB transfer
/// limit, as usbmuxd does.
pub const MTU: usize = 3 * 16384;
/// What one transfer from the device holds at most.
pub const MRU: usize = 16384;
/// The largest packet accepted from the device.
pub const MAX_PACKET: usize = 65536;

pub const FIN: u8 = 0x01;
pub const SYN: u8 = 0x02;
pub const RST: u8 = 0x04;
pub const ACK: u8 = 0x10;

/// The mux header's size at this protocol version.
pub fn header_len(version: u32) -> usize {
    if version >= 2 {
        16
    } else {
        8
    }
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes(b[..4].try_into().unwrap())
}

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes(b[..2].try_into().unwrap())
}

/// A packet with its mux header: `seq` is (sent counter, last counter
/// seen) from version 2 on.
pub fn encode(version: u32, protocol: u32, seq: (u16, u16), body: &[u8]) -> Vec<u8> {
    let total = header_len(version) + body.len();
    let mut out = Vec::with_capacity(total);
    out.extend(protocol.to_be_bytes());
    out.extend((total as u32).to_be_bytes());
    if version >= 2 {
        out.extend(MAGIC.to_be_bytes());
        out.extend(seq.0.to_be_bytes());
        out.extend(seq.1.to_be_bytes());
    }
    out.extend(body);
    out
}

/// The version packet's body: what the host asks for (2.0).
pub fn version_body(major: u32, minor: u32) -> Vec<u8> {
    [major, minor, 0].iter().flat_map(|v| v.to_be_bytes()).collect()
}

/// A packet from the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub protocol: u32,
    /// The device's (sent counter, last counter seen), version 2 only.
    pub seq: Option<(u16, u16)>,
    /// What follows the mux header.
    pub body: Vec<u8>,
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("usbmux: {what}"))
}

/// One whole packet, read with the header form of `version`. A version
/// packet always has the 8-byte form (the device answers the host's in it).
/// The magic isn't checked, as usbmuxd doesn't: devices differ in it.
pub fn decode(version: u32, packet: &[u8]) -> io::Result<Packet> {
    if packet.len() < 8 {
        return Err(bad("packet shorter than its header"));
    }
    let protocol = be32(packet);
    let len = be32(&packet[4..]) as usize;
    if len != packet.len() {
        return Err(bad("packet length doesn't match its header"));
    }
    let version = if protocol == VERSION { 0 } else { version };
    let header = header_len(version);
    if packet.len() < header {
        return Err(bad("packet shorter than its header"));
    }
    let seq = (version >= 2).then(|| (be16(&packet[12..]), be16(&packet[14..])));
    Ok(Packet { protocol, seq, body: packet[header..].to_vec() })
}

/// Puts together a packet from the device that came in several
/// transfers, as usbmuxd's device.c does: each transfer starts a packet,
/// unless one is pending; a packet longer than a transfer comes in full
/// 16 KiB transfers and ends with a shorter one or when its length is
/// reached. A packet whose length doesn't match its header is dropped.
#[derive(Default)]
pub struct Reassembler {
    pending: Vec<u8>,
}

fn length(packet: &[u8]) -> usize {
    be32(&packet[4..]) as usize
}

impl Reassembler {
    /// One transfer's bytes; the packet they complete, if any. An error is
    /// a dropped packet: what was pending is gone, the next transfer starts
    /// afresh.
    pub fn push(&mut self, transfer: &[u8]) -> io::Result<Option<Vec<u8>>> {
        if transfer.is_empty() {
            return Ok(None);
        }
        if !self.pending.is_empty() {
            if self.pending.len() + transfer.len() > MAX_PACKET {
                self.pending.clear();
                return Err(bad("split packet too large, dropped"));
            }
            self.pending.extend_from_slice(transfer);
            if transfer.len() < MRU || length(&self.pending) == self.pending.len() {
                return whole(std::mem::take(&mut self.pending)).map(Some);
            }
            return Ok(None);
        }
        if transfer.len() < 8 {
            return Err(bad("transfer shorter than a header, dropped"));
        }
        if transfer.len() == MRU && length(transfer) > MRU {
            if length(transfer) > MAX_PACKET {
                return Err(bad("packet length out of range, dropped"));
            }
            self.pending = transfer.to_vec();
            return Ok(None);
        }
        whole(transfer.to_vec()).map(Some)
    }
}

fn whole(packet: Vec<u8>) -> io::Result<Vec<u8>> {
    if packet.len() < 8 || length(&packet) != packet.len() {
        return Err(bad("packet size doesn't match its header, dropped"));
    }
    Ok(packet)
}

/// The TCP header of a mux TCP packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tcp {
    pub sport: u16,
    pub dport: u16,
    pub seq: u32,
    pub ack: u32,
    pub flags: u8,
    /// The window in 256-byte units, as it is on the wire.
    pub window: u16,
}

pub const TCP_LEN: usize = 20;

impl Tcp {
    pub fn encode(&self, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(TCP_LEN + payload.len());
        out.extend(self.sport.to_be_bytes());
        out.extend(self.dport.to_be_bytes());
        out.extend(self.seq.to_be_bytes());
        out.extend(self.ack.to_be_bytes());
        // Data offset: 5 words, in the upper nibble.
        out.push((TCP_LEN as u8 / 4) << 4);
        out.push(self.flags);
        out.extend(self.window.to_be_bytes());
        out.extend([0u8; 4]); // checksum and urgent pointer: unused
        out.extend(payload);
        out
    }

    /// The header and the payload of a TCP packet's body.
    pub fn decode(body: &[u8]) -> io::Result<(Tcp, &[u8])> {
        if body.len() < TCP_LEN {
            return Err(bad("TCP packet shorter than its header"));
        }
        let tcp = Tcp {
            sport: be16(body),
            dport: be16(&body[2..]),
            seq: be32(&body[4..]),
            ack: be32(&body[8..]),
            flags: body[13],
            window: be16(&body[14..]),
        };
        // usbmuxd takes the payload right after 20 bytes, whatever the data
        // offset says; devices send no options.
        Ok((tcp, &body[TCP_LEN..]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_packet_has_the_short_header() {
        let p = encode(0, VERSION, (0, 0), &version_body(2, 0));
        assert_eq!(p, [0, 0, 0, 0, 0, 0, 0, 20, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0]);
        let back = decode(2, &p).unwrap();
        assert_eq!(back, Packet { protocol: VERSION, seq: None, body: version_body(2, 0) });
    }

    #[test]
    fn version_2_packets_carry_the_magic_and_counters() {
        let p = encode(2, SETUP, (0, 0xffff), &[7]);
        assert_eq!(p, [0, 0, 0, 2, 0, 0, 0, 17, 0xfe, 0xed, 0xfa, 0xce, 0, 0, 0xff, 0xff, 7]);
        assert_eq!(decode(2, &p).unwrap().seq, Some((0, 0xffff)));
        assert!(decode(2, &p[..16]).is_err(), "length mismatch");
    }

    #[test]
    fn the_devices_magic_is_not_checked() {
        // A SYN|ACK from lockdownd's port shaped like the 36-byte reply an
        // iPhone 7 Plus on iOS 13.3 sent (#395): 16-byte mux header with
        // 0xfaceface, 20-byte TCP header.
        let p = [
            0, 0, 0, 6, 0, 0, 0, 36, 0xfa, 0xce, 0xfa, 0xce, 0, 3, 0, 1, // mux
            0xf2, 0x7e, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0x50, SYN | ACK, 0, 1, 0, 0, 0, 0, // TCP
        ];
        let back = decode(2, &p).unwrap();
        assert_eq!(back.protocol, TCP);
        assert_eq!(back.seq, Some((3, 1)));
        let (t, payload) = Tcp::decode(&back.body).unwrap();
        assert_eq!(t, Tcp { sport: 62078, dport: 1, seq: 0, ack: 1, flags: SYN | ACK, window: 1 });
        assert!(payload.is_empty());
        // Nor any other value: usbmuxd ignores the field.
        let mut zero = p;
        zero[8..12].fill(0);
        assert_eq!(decode(2, &zero).unwrap(), back);
    }

    #[test]
    fn tcp_headers_round_trip() {
        let t = Tcp { sport: 1, dport: 62078, seq: 5, ack: 9, flags: ACK, window: 512 };
        let body = t.encode(b"hi");
        assert_eq!(body.len(), 22);
        assert_eq!(body[12], 0x50);
        assert_eq!(Tcp::decode(&body).unwrap(), (t, &b"hi"[..]));
        assert!(Tcp::decode(&body[..19]).is_err());
    }

    #[test]
    fn packets_longer_than_a_transfer_are_put_together() {
        let mut r = Reassembler::default();
        let a = encode(2, TCP, (1, 2), &[1; 30000]);
        let chunks: Vec<&[u8]> = a.chunks(MRU).collect();
        assert_eq!(r.push(chunks[0]).unwrap(), None);
        assert_eq!(r.push(chunks[1]).unwrap(), Some(a.clone()), "a short transfer ends it");
        // Exactly two full transfers: ended by reaching the length.
        let b = encode(2, TCP, (2, 2), &vec![2; 2 * MRU - 16]);
        assert_eq!(r.push(&b[..MRU]).unwrap(), None);
        assert_eq!(r.push(&b[MRU..]).unwrap(), Some(b.clone()));
        let c = encode(2, CONTROL, (3, 2), b"\x07hello");
        assert_eq!(r.push(&c).unwrap(), Some(c));
    }

    #[test]
    fn a_packet_whose_size_is_wrong_is_dropped_and_the_next_starts_afresh() {
        let mut r = Reassembler::default();
        let mut wrong = encode(2, TCP, (1, 2), &[0; 40]);
        wrong.truncate(50);
        assert!(r.push(&wrong).is_err(), "shorter than its header says");
        let ok = encode(2, TCP, (2, 2), &[0; 40]);
        assert_eq!(r.push(&ok).unwrap(), Some(ok.clone()));
        // A split packet ended early by a short transfer.
        let long = encode(2, TCP, (3, 2), &[0; 40000]);
        assert_eq!(r.push(&long[..MRU]).unwrap(), None);
        assert!(r.push(&long[MRU..MRU + 100]).is_err());
        assert_eq!(r.push(&ok).unwrap(), Some(ok.clone()), "nothing left pending");
        assert!(r.push(&[0, 0, 0, 6]).is_err());
        let mut huge = vec![0u8; MRU];
        huge[4..8].copy_from_slice(&(1u32 << 20).to_be_bytes());
        assert!(r.push(&huge).is_err());
        assert_eq!(r.push(&[]).unwrap(), None);
    }
}
