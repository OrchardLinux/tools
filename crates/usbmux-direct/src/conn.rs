//! One connection to a port on the device: the TCP-like state machine,
//! without I/O. It takes the device's segments and the client's bytes and
//! says which segments to send.
//!
//! The device's side is not full TCP, and neither is this one; it follows
//! what usbmuxd does, which devices are built to talk to:
//! - the host opens with SYN seq 0 ack 0; the device answers SYN|ACK, and
//!   the host's seq and ack both become 1 (the device starts its own seq at
//!   0, so ack 1 acknowledges its SYN);
//! - in a connection every segment is a plain ACK; any other flags (RST,
//!   FIN) end it;
//! - the host acknowledges the device's bytes once the client took them,
//!   and advertises a constant window (128 KiB, in 256-byte units), so the
//!   device never has more than that in flight;
//! - the host sends no more than the device's window minus what it has
//!   not acknowledged yet, and no segment over the MTU;
//! - nothing is retransmitted: USB doesn't lose packets.
use crate::wire::{Tcp, ACK, MTU, RST, SYN, TCP_LEN};
use std::collections::VecDeque;

/// The window the host advertises.
pub const WINDOW: u32 = 131_072;
/// The most bytes of one segment's payload.
pub const MAX_PAYLOAD: usize = MTU - 16 - TCP_LEN;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// SYN sent.
    Connecting,
    Connected,
    /// The device answered the SYN with anything else (nothing listens).
    Refused,
    /// Reset by either side, or the device went away.
    Closed,
}

#[derive(Debug)]
pub struct Conn {
    pub sport: u16,
    pub dport: u16,
    pub state: State,
    /// The next byte the host sends.
    tx_seq: u32,
    /// What the host acknowledges: the device's bytes the client took.
    tx_ack: u32,
    /// What the device acknowledged of the host's bytes.
    rx_ack: u32,
    /// The device's window, in bytes.
    rx_win: u32,
    /// The device's bytes the client hasn't taken yet.
    inbound: VecDeque<u8>,
    /// The RST's text, when the device gave one.
    pub reason: Option<String>,
}

impl Conn {
    pub fn new(sport: u16, dport: u16) -> Self {
        Conn { sport, dport, state: State::Connecting, tx_seq: 0, tx_ack: 0, rx_ack: 0, rx_win: 0, inbound: VecDeque::new(), reason: None }
    }

    fn segment(&self, flags: u8) -> Tcp {
        Tcp { sport: self.sport, dport: self.dport, seq: self.tx_seq, ack: self.tx_ack, flags, window: (WINDOW >> 8) as u16 }
    }

    /// The SYN that opens it.
    pub fn syn(&self) -> Tcp {
        self.segment(SYN)
    }

    /// A segment from the device; what to send back.
    pub fn input(&mut self, tcp: &Tcp, payload: &[u8]) -> Option<Tcp> {
        self.rx_ack = tcp.ack;
        self.rx_win = u32::from(tcp.window) << 8;
        if tcp.flags & RST != 0 && !payload.is_empty() {
            self.reason = Some(String::from_utf8_lossy(payload).trim_end().to_owned());
        }
        match self.state {
            State::Connecting if tcp.flags == SYN | ACK => {
                self.tx_seq = self.tx_seq.wrapping_add(1);
                self.tx_ack = self.tx_ack.wrapping_add(1);
                self.state = State::Connected;
                Some(self.segment(ACK))
            }
            State::Connecting => {
                // usbmuxd resets a connection the device answered with
                // neither SYN|ACK nor RST.
                let reply = (tcp.flags & RST == 0).then(|| self.segment(RST));
                self.state = State::Refused;
                reply
            }
            State::Connected if tcp.flags == ACK => {
                self.inbound.extend(payload);
                // Prompt ACKs keep the device sending (usbmuxd: "device likes
                // it best when we are promptly ACKing data"); the ack itself
                // moves only as the client takes the bytes.
                (!payload.is_empty()).then(|| self.segment(ACK))
            }
            State::Connected => {
                let reply = (tcp.flags & RST == 0).then(|| self.segment(RST));
                self.state = State::Closed;
                reply
            }
            State::Refused | State::Closed => None,
        }
    }

    /// How many of the client's bytes may go out now.
    pub fn sendable(&self) -> usize {
        if self.state != State::Connected {
            return 0;
        }
        let in_flight = self.tx_seq.wrapping_sub(self.rx_ack);
        (self.rx_win.saturating_sub(in_flight) as usize).min(MAX_PAYLOAD)
    }

    /// The segment that carries the first `n` of the client's bytes
    /// (`n` <= [`Conn::sendable`]).
    pub fn send(&mut self, n: usize) -> Tcp {
        debug_assert!(n <= self.sendable());
        let tcp = self.segment(ACK);
        self.tx_seq = self.tx_seq.wrapping_add(n as u32);
        tcp
    }

    /// Bytes from the device waiting for the client.
    pub fn buffered(&self) -> usize {
        self.inbound.len()
    }

    /// Up to `max` of the device's bytes for the client, and the ACK that
    /// tells the device they were taken (opening its window again).
    pub fn take(&mut self, max: usize) -> (Vec<u8>, Option<Tcp>) {
        let n = max.min(self.inbound.len());
        let data: Vec<u8> = self.inbound.drain(..n).collect();
        if n == 0 || self.state != State::Connected {
            return (data, None);
        }
        self.tx_ack = self.tx_ack.wrapping_add(n as u32);
        (data, Some(self.segment(ACK)))
    }

    /// Ends it from the host's side: the RST to send, if the device doesn't
    /// know it's over yet.
    pub fn close(&mut self) -> Option<Tcp> {
        let open = matches!(self.state, State::Connecting | State::Connected);
        self.state = State::Closed;
        open.then(|| self.segment(RST))
    }

    /// The device went away.
    pub fn lost(&mut self) {
        self.state = State::Closed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_device(flags: u8, seq: u32, ack: u32, window: u16) -> Tcp {
        Tcp { sport: 62078, dport: 1, seq, ack, flags, window }
    }

    fn connected() -> Conn {
        let mut c = Conn::new(1, 62078);
        c.input(&from_device(SYN | ACK, 0, 1, 512), &[]);
        c
    }

    #[test]
    fn the_handshake_acknowledges_the_devices_syn() {
        let mut c = Conn::new(1, 62078);
        let syn = c.syn();
        assert_eq!((syn.flags, syn.seq, syn.ack, syn.window), (SYN, 0, 0, 512));
        let ack = c.input(&from_device(SYN | ACK, 0, 1, 512), &[]).unwrap();
        assert_eq!((ack.flags, ack.seq, ack.ack), (ACK, 1, 1));
        assert_eq!(c.state, State::Connected);
        assert_eq!(c.sendable(), MAX_PAYLOAD, "a 128 KiB window, one segment at a time");
    }

    #[test]
    fn a_reset_answer_is_a_refusal() {
        let mut c = Conn::new(1, 22);
        assert_eq!(c.input(&from_device(RST | ACK, 0, 1, 0), &[]), None);
        assert_eq!(c.state, State::Refused);
        let mut odd = Conn::new(1, 22);
        assert_eq!(odd.input(&from_device(ACK, 0, 1, 0), &[]).map(|t| t.flags), Some(RST));
        assert_eq!(odd.state, State::Refused);
    }

    #[test]
    fn the_hosts_sending_keeps_within_the_devices_window() {
        let mut c = Conn::new(1, 62078);
        c.input(&from_device(SYN | ACK, 0, 1, 1), &[]); // a 256-byte window
        assert_eq!(c.sendable(), 256);
        let seg = c.send(200);
        assert_eq!((seg.seq, seg.flags), (1, ACK));
        assert_eq!(c.sendable(), 56);
        c.send(56);
        assert_eq!(c.sendable(), 0, "the window is full until the device acknowledges");
        c.input(&from_device(ACK, 1, 201, 1), &[]);
        assert_eq!(c.sendable(), 200);
        c.input(&from_device(ACK, 1, 257, 4096), &[]);
        assert_eq!(c.sendable(), MAX_PAYLOAD.min(4096 << 8), "never more than one segment");
    }

    #[test]
    fn the_devices_bytes_are_acknowledged_as_the_client_takes_them() {
        let mut c = connected();
        let prompt = c.input(&from_device(ACK, 1, 1, 512), b"hello").unwrap();
        assert_eq!(prompt.ack, 1, "the prompt ACK doesn't take the bytes yet");
        assert_eq!(c.input(&from_device(ACK, 6, 1, 512), &[]), None, "a pure ACK gets no answer");
        let (data, ack) = c.take(3);
        assert_eq!((data.as_slice(), ack.unwrap().ack), (&b"hel"[..], 4));
        let (data, ack) = c.take(100);
        assert_eq!((data.as_slice(), ack.unwrap().ack), (&b"lo"[..], 6));
        assert_eq!(c.take(100), (vec![], None));
    }

    #[test]
    fn a_reset_ends_it_and_keeps_its_reason() {
        let mut c = connected();
        c.input(&from_device(ACK, 1, 1, 512), b"x");
        assert_eq!(c.input(&from_device(RST, 2, 1, 0), b"gone\n"), None);
        assert_eq!(c.state, State::Closed);
        assert_eq!(c.reason.as_deref(), Some("gone"));
        assert_eq!(c.sendable(), 0);
        assert_eq!(c.take(10).0, b"x", "what came before stays readable");
        assert_eq!(c.close(), None, "no RST back to a reset");
        let mut fin = connected();
        assert_eq!(fin.input(&from_device(FIN_ACK, 1, 1, 512), &[]).map(|t| t.flags), Some(RST));
    }

    const FIN_ACK: u8 = crate::wire::FIN | ACK;

    #[test]
    fn closing_an_open_one_resets_it_once() {
        let mut c = connected();
        assert_eq!(c.close().map(|t| (t.flags, t.seq)), Some((RST, 1)));
        assert_eq!(c.close(), None);
    }
}
