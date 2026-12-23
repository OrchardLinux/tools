//! eMMC RPMB frames (JEDEC JESD84-B51, 6.6.22): 512 bytes, big-endian
//! fields, authenticated by HMAC-SHA256 over bytes 228..512 with the
//! device's key; and the key a MediaTek SoC makes for its eMMC from the
//! eMMC's CID: the 16 CID bytes repeated to 32, encrypted by the SoC's SEJ
//! engine ([`crate::sej`]), byte order reversed. amonet's brom-payload
//! (GPLv2; mmc.c, derive_rpmb_key) only pointed to this method; none of its
//! code is used. The engine's sequence is Amazon's own 5.2.9.5 preloader's
//! (see [`crate::sej`]).
use crate::{Error, Result};
use hmac::{Hmac, Mac};
use sha2::Sha256;

pub const FRAME: usize = 512;
const MAC: usize = 196;
const DATA: usize = 228;
const NONCE: usize = 484;
const COUNTER: usize = 500;
const ADDRESS: usize = 504;
const BLOCKS: usize = 506;
const RESULT: usize = 508;
const KIND: usize = 510;

pub const READ_COUNTER: u16 = 0x0002;
pub const WRITE_DATA: u16 = 0x0003;
pub const READ_DATA: u16 = 0x0004;

/// A frame's fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub mac: [u8; 32],
    pub data: [u8; 256],
    pub nonce: [u8; 16],
    pub counter: u32,
    pub address: u16,
    pub blocks: u16,
    pub result: u16,
    pub kind: u16,
}

impl Frame {
    fn empty(kind: u16) -> Frame {
        Frame {
            mac: [0; 32],
            data: [0; 256],
            nonce: [0; 16],
            counter: 0,
            address: 0,
            blocks: 0,
            result: 0,
            kind,
        }
    }

    pub fn bytes(&self) -> [u8; FRAME] {
        let mut out = [0u8; FRAME];
        out[MAC..DATA].copy_from_slice(&self.mac);
        out[DATA..NONCE].copy_from_slice(&self.data);
        out[NONCE..COUNTER].copy_from_slice(&self.nonce);
        out[COUNTER..ADDRESS].copy_from_slice(&self.counter.to_be_bytes());
        out[ADDRESS..BLOCKS].copy_from_slice(&self.address.to_be_bytes());
        out[BLOCKS..RESULT].copy_from_slice(&self.blocks.to_be_bytes());
        out[RESULT..KIND].copy_from_slice(&self.result.to_be_bytes());
        out[KIND..].copy_from_slice(&self.kind.to_be_bytes());
        out
    }

    pub fn parse(bytes: &[u8]) -> Result<Frame> {
        if bytes.len() != FRAME {
            return Err(Error("an RPMB frame is 512 bytes"));
        }
        let be16 = |at: usize| u16::from_be_bytes([bytes[at], bytes[at + 1]]);
        Ok(Frame {
            mac: bytes[MAC..DATA].try_into().unwrap(),
            data: bytes[DATA..NONCE].try_into().unwrap(),
            nonce: bytes[NONCE..COUNTER].try_into().unwrap(),
            counter: u32::from_be_bytes(bytes[COUNTER..ADDRESS].try_into().unwrap()),
            address: be16(ADDRESS),
            blocks: be16(BLOCKS),
            result: be16(RESULT),
            kind: be16(KIND),
        })
    }
}

/// HMAC-SHA256 of a frame's bytes 228..512 with `key`.
pub fn mac(key: &[u8; 32], frame: &[u8; FRAME]) -> [u8; 32] {
    let mut hmac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key length");
    hmac.update(&frame[DATA..]);
    hmac.finalize().into_bytes().into()
}

/// The request for the write counter, with `nonce`.
pub fn read_counter(nonce: [u8; 16]) -> [u8; FRAME] {
    Frame {
        nonce,
        ..Frame::empty(READ_COUNTER)
    }
    .bytes()
}

/// The request for an authenticated read of one block at `address`.
pub fn read_data(address: u16, nonce: [u8; 16]) -> [u8; FRAME] {
    Frame {
        nonce,
        address,
        ..Frame::empty(READ_DATA)
    }
    .bytes()
}

/// An authenticated write of `data` to block `address`, the device's
/// current write `counter`, signed with `key`.
pub fn write_data(key: &[u8; 32], address: u16, counter: u32, data: [u8; 256]) -> [u8; FRAME] {
    let mut frame = Frame {
        data,
        counter,
        address,
        blocks: 1,
        ..Frame::empty(WRITE_DATA)
    }
    .bytes();
    let signed = mac(key, &frame);
    frame[MAC..DATA].copy_from_slice(&signed);
    frame
}

/// A response to request `kind` checked: its kind, its result (0: OK),
/// with `nonce` the request's nonce, and with `key` its MAC.
pub fn check(response: &[u8], kind: u16, nonce: Option<[u8; 16]>, key: Option<&[u8; 32]>) -> Result<Frame> {
    let frame = Frame::parse(response)?;
    // JEDEC answers request 0x000N with 0x0N00.
    if frame.kind != kind << 8 {
        return Err(Error("the RPMB answer is not to the request"));
    }
    if frame.result & 0x7f != 0 {
        return Err(Error("the eMMC refused the RPMB request"));
    }
    if nonce.is_some_and(|n| n != frame.nonce) {
        return Err(Error("the RPMB answer's nonce is not the request's"));
    }
    if let Some(key) = key {
        let bytes: [u8; FRAME] = response.try_into().unwrap();
        if mac(key, &bytes) != frame.mac {
            return Err(Error("the RPMB answer's MAC does not match the key"));
        }
    }
    Ok(frame)
}

/// The 32 bytes the SEJ engine encrypts: the CID, twice (amonet).
pub fn key_input(cid: &[u8; 16]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..16].copy_from_slice(cid);
    out[16..].copy_from_slice(cid);
    out
}

/// The RPMB key from what the SEJ engine made of [`key_input`]: its bytes
/// in reverse order (amonet).
pub fn key_from_sej(encrypted: &[u8; 32]) -> [u8; 32] {
    let mut key = *encrypted;
    key.reverse();
    key
}

/// The CID as Linux shows it (`/sys/block/mmcblkN/device/cid`, 32
/// hexadecimal digits).
pub fn cid(text: &str) -> Result<[u8; 16]> {
    let text = text.trim();
    if text.len() != 32 {
        return Err(Error("a CID is 32 hexadecimal digits"));
    }
    let mut out = [0u8; 16];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).map_err(|_| Error("a CID is 32 hexadecimal digits"))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_put_the_fields_where_jedec_has_them() {
        let frame = read_data(0x0102, [7; 16]);
        assert_eq!(&frame[504..506], &[1, 2]);
        assert_eq!(&frame[510..], &[0, 4]);
        assert_eq!(&frame[484..500], &[7; 16]);
        assert!(frame[..484].iter().all(|&b| b == 0));
        let parsed = Frame::parse(&frame).unwrap();
        assert_eq!(parsed.address, 0x0102);
        assert_eq!(parsed.bytes(), frame);
    }

    #[test]
    fn hmac_sha256_is_rfc4231s() {
        // RFC 4231 test case 2: the HMAC the frames are signed with.
        let mut hmac = Hmac::<Sha256>::new_from_slice(b"Jefe").unwrap();
        hmac.update(b"what do ya want for nothing?");
        let expected = "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843";
        let got: String = hmac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn a_write_is_signed_and_its_answer_checked() {
        let key = [0x11; 32];
        let frame = write_data(&key, 0, 41, [0; 256]);
        let parsed = Frame::parse(&frame).unwrap();
        assert_eq!((parsed.counter, parsed.blocks, parsed.kind), (41, 1, WRITE_DATA));
        assert_eq!(parsed.mac, mac(&key, &frame));
        // The eMMC's answer: kind 0x0300, the counter one up, signed with the same key.
        let mut answer = Frame {
            counter: 42,
            kind: 0x0300,
            ..Frame::empty(0)
        }
        .bytes();
        let signed = mac(&key, &answer);
        answer[196..228].copy_from_slice(&signed);
        assert_eq!(check(&answer, WRITE_DATA, None, Some(&key)).unwrap().counter, 42);
        assert!(check(&answer, WRITE_DATA, None, Some(&[0x22; 32])).is_err(), "another key");
        assert!(check(&answer, READ_DATA, None, None).is_err(), "another request");
        let mut refused = Frame::parse(&answer).unwrap();
        refused.result = 0x0002;
        assert!(check(&refused.bytes(), WRITE_DATA, None, None).is_err());
    }

    #[test]
    fn the_key_input_and_order_are_amonets() {
        let cid = cid("150100514533304d42015b3a8e0e4a00").unwrap();
        let input = key_input(&cid);
        assert_eq!(&input[..16], &cid);
        assert_eq!(&input[16..], &cid);
        let mut encrypted = [0u8; 32];
        encrypted.iter_mut().enumerate().for_each(|(i, b)| *b = i as u8);
        let key = key_from_sej(&encrypted);
        assert_eq!((key[0], key[31]), (31, 0));
        assert!(super::cid("15").is_err());
        assert!(super::cid(&"zz".repeat(16)).is_err());
    }
}
