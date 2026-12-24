//! Samsung's firmware server (FUS, `neofussvr.sslcs.cdngc.net`): the
//! messages it takes and gives, the signature its requests carry, and the
//! key of the files it serves. Only bytes in and out; the network is the
//! caller's.
//!
//! A session starts with a nonce the server sends (the `NONCE` header).
//! Every request after it carries that nonce and its signature: the nonce
//! run through Samsung's white-box AES, whose tables (`SEAW`, about 800 KB)
//! the caller procures and passes in; nothing here holds them. A firmware is
//! asked for by model, region and version (`BinaryInform`), which names its
//! file and gives the value its key comes from; `BinaryInitForMass` opens
//! the file for download. The file (`.zip.enc4`) is AES-128-ECB: every 16
//! bytes decrypt on their own, so any range can be read alone.
//!
//! The protocol and the white-box walk follow Bifrost
//! (github.com/zacharee/Bifrost, MIT) as samloader-rs ported it.
use crate::{Error, Result};
use aes::cipher::{BlockDecrypt, KeyInit};
use md5::{Digest, Md5};

/// The white-box's byte order of a state.
const SHIFT: [usize; 16] = [0, 5, 10, 15, 4, 9, 14, 3, 8, 13, 2, 7, 12, 1, 6, 11];
/// The tables' header.
const HEADER: usize = 56;

/// The signature of requests made with `nonce`: its first 16 bytes (padded
/// with `0`) through the white-box, as 32 hex digits.
pub fn signature(tables: &[u8], nonce: &str) -> Result<String> {
    let mut block = [b'0'; 16];
    let len = nonce.len().min(16);
    block[..len].copy_from_slice(&nonce.as_bytes()[..len]);
    let out = whitebox(tables, &block)?;
    Ok(out.iter().map(|b| format!("{b:02x}")).collect())
}

fn whitebox(tables: &[u8], input: &[u8; 16]) -> Result<[u8; 16]> {
    const SHORT: Error = Error("white-box tables are too short");
    if tables.len() < HEADER || &tables[..4] != b"SEAW" {
        return Err(Error("not Samsung's white-box tables"));
    }
    let word =
        |at: usize| u32::from_le_bytes(tables[at..at + 4].try_into().expect("4 bytes")) as usize;
    let (size1, size2, size3) = (word(12), word(20), word(44));
    let stream = &tables[HEADER..];
    let get = |at: usize| stream.get(at).copied().ok_or(SHORT);
    let mut state = [0usize; 320];
    for (s, &b) in state.iter_mut().zip(input) {
        *s = usize::from(b);
    }
    let mut mixed = [0usize; 64];
    for round in 0..9 {
        let src = round * 32;
        let mid = src + 16;
        for i in 0..16 {
            state[mid + i] = state[src + SHIFT[i]];
        }
        for column in 0..4 {
            let (c4, c16) = (column << 2, column << 4);
            for k in 0..4 {
                let id = round * 16 + c4 + k;
                let base = (id << 12) + (state[mid + c4 + k] << 4);
                let selector = size1 + size2 + (id << 5);
                for out in 0..4 {
                    let mut acc = 0;
                    for bit in 0..8 {
                        let sel = usize::from(get(selector + (out << 3) + bit)?);
                        let index = (sel >> 3) & 0x1f;
                        let byte = if index < 16 {
                            usize::from(get(base + index)?)
                        } else {
                            0
                        };
                        acc |= ((byte >> (7 - (sel & 7))) & 1) << (7 - bit);
                    }
                    mixed[c16 + (k << 2) + out] = acc;
                }
            }
            let tables_at = size1 + size2 + size3 + 6144 * (column + (round << 2));
            for k in 0..4 {
                let t = tables_at + 1536 * k;
                let a = [0, 4, 8, 12].map(|o| mixed[c16 + k + o]);
                let xor = |hi_at: usize, lo_at: usize, x: usize, y: usize| -> Result<usize> {
                    let hi = (x & 0xf0) | (y >> 4);
                    let lo = ((x & 0x0f) << 4) | (y & 0x0f);
                    Ok(((16 * usize::from(get(t + hi_at + hi)?))
                        ^ usize::from(get(t + lo_at + lo)?))
                        & 0xff)
                };
                let v6 = xor(0, 256, a[0], a[1])?;
                let v7 = xor(512, 768, a[2], a[3])?;
                state[src + 32 + c4 + k] = xor(1024, 1280, v6, v7)?;
            }
        }
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = get(size1 + (i << 8) + state[288 + SHIFT[i]])?;
    }
    Ok(out)
}

/// The `Authorization` header of a request.
pub fn authorization(nonce: &str, signature: &str) -> String {
    format!(
        "FUS nonce=\"{nonce}\", signature=\"{signature}\", nc=\"\", type=\"\", realm=\"\", newauth=\"1\""
    )
}

/// The check value a request carries: the characters of `value` that the
/// nonce's characters pick (each by its low four bits); `.` where `value`
/// is shorter.
pub fn logic_check(value: &str, nonce: &str) -> String {
    let value = value.as_bytes();
    nonce
        .bytes()
        .map(|c| {
            value
                .get(usize::from(c & 0xf))
                .map_or('.', |&b| char::from(b))
        })
        .collect()
}

/// The body of `NF_SmartDownloadBinaryInform.do`: `version` is
/// `PDA/CSC/MODEM/PDA`, such as
/// `G900FXXU1CRA2/G900FDBT1CRB1/G900FXXU1CQK3/G900FXXU1CRA2`.
pub fn binary_inform(model: &str, region: &str, version: &str, nonce: &str) -> String {
    let check = logic_check(version, nonce);
    format!(
        "<FUSMsg><FUSHdr><ProtoVer>1.0</ProtoVer><SessionID>0</SessionID><MsgID>1</MsgID></FUSHdr>\
         <FUSBody><Put><CmdID>1</CmdID>\
         <ACCESS_MODE><Data>1</Data></ACCESS_MODE>\
         <BINARY_NATURE><Data>1</Data></BINARY_NATURE>\
         <REQUEST_TYPE><Data>2</Data></REQUEST_TYPE>\
         <LOGIC_CHECK><Data>{check}</Data></LOGIC_CHECK>\
         <BINARY_SW_VERSION><Data>{}</Data></BINARY_SW_VERSION>\
         <BINARY_LOCAL_CODE><Data>{}</Data></BINARY_LOCAL_CODE>\
         <BINARY_MODEL_NAME><Data>{}</Data></BINARY_MODEL_NAME>\
         </Put><Get><CmdID>2</CmdID><BINARY_SW_VERSION></BINARY_SW_VERSION></Get></FUSBody></FUSMsg>",
        escape(version),
        escape(region),
        escape(model)
    )
}

/// The body of `NF_SmartDownloadBinaryInitForMass.do` for the file
/// `inform` names.
pub fn binary_init(inform: &Inform, nonce: &str) -> String {
    let name = &inform.name;
    let check = logic_check(
        name.get(name.len().saturating_sub(25)..name.len().saturating_sub(9))
            .unwrap_or_default(),
        nonce,
    );
    format!(
        "<FUSMsg><FUSHdr><ProtoVer>1.0</ProtoVer><SessionID>0</SessionID><MsgID>1</MsgID></FUSHdr>\
         <FUSBody><Put>\
         <BINARY_NAME><Data>{}</Data></BINARY_NAME>\
         <BINARY_SW_VERSION><Data>{}</Data></BINARY_SW_VERSION>\
         <DEVICE_LOCAL_CODE><Data>{}</Data></DEVICE_LOCAL_CODE>\
         <DEVICE_MODEL_TYPE><Data>{}</Data></DEVICE_MODEL_TYPE>\
         <LOGIC_CHECK><Data>{check}</Data></LOGIC_CHECK>\
         </Put></FUSBody></FUSMsg>",
        escape(name),
        escape(&inform.version),
        escape(&inform.region),
        escape(&inform.model_type)
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// What `BinaryInform` answered about a firmware.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inform {
    /// The file's name, such as `SM-G900F_1_20180131…_fac.zip.enc4`.
    pub name: String,
    /// Its directory on the download server, ending in `/`.
    pub path: String,
    /// The encrypted file's size.
    pub size: u64,
    /// The version the server answers for.
    pub version: String,
    pub region: String,
    pub model_type: String,
    /// The file's key (`enc4`).
    pub key: [u8; 16],
}

/// Reads a `BinaryInform` answer. A status other than 200 is an error.
pub fn parse_inform(xml: &str) -> Result<Inform> {
    status(xml)?;
    let field = |tag: &str| data(xml, tag).ok_or(Error("FUS answer lacks a field it always has"));
    let version = data(xml, "BINARY_SW_VERSION")
        .or_else(|| data(xml, "LATEST_FW_VERSION"))
        .ok_or(Error("FUS answer names no version"))?;
    let logic = data(xml, "LOGIC_VALUE_FACTORY")
        .or_else(|| data(xml, "LOGIC_VALUE_HOME"))
        .ok_or(Error("FUS answer has no key value"))?;
    Ok(Inform {
        name: field("BINARY_NAME")?,
        path: field("MODEL_PATH")?,
        size: field("BINARY_BYTE_SIZE")?
            .trim()
            .parse()
            .map_err(|_| Error("FUS file size is not a number"))?,
        key: Md5::digest(logic_check(&version, &logic).as_bytes()).into(),
        version,
        region: field("BINARY_LOCAL_CODE")?,
        model_type: field("DEVICE_MODEL_TYPE")?,
    })
}

/// Checks the `Status` of any answer.
pub fn status(xml: &str) -> Result<()> {
    match element(xml, "Status").map(str::trim) {
        Some("200" | "S00") => Ok(()),
        Some(_) => Err(Error(
            "FUS refused the request (no such firmware for this model, region and version)",
        )),
        None => Err(Error("FUS answer has no status")),
    }
}

/// The text of `<tag><Data>…</Data></tag>`, unescaped.
fn data(xml: &str, tag: &str) -> Option<String> {
    let inner = element(xml, tag)?;
    let data = element(inner, "Data")?;
    Some(
        data.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"),
    )
}

/// The text between the first `<tag>` and its `</tag>`.
fn element<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = start + xml[start..].find(&close)?;
    Some(&xml[start..end])
}

/// Decrypts whole 16-byte blocks in place. Every block is on its own (ECB),
/// so `bytes` may start at any multiple of 16 in the file.
pub fn decrypt_blocks(key: &[u8; 16], bytes: &mut [u8]) -> Result<()> {
    if bytes.len() % 16 != 0 {
        return Err(Error("FUS data is not whole AES blocks"));
    }
    let cipher = aes::Aes128::new(key.into());
    for block in bytes.chunks_exact_mut(16) {
        cipher.decrypt_block(block.into());
    }
    Ok(())
}

/// The length of the PKCS#7 padding that ends the decrypted file's last
/// block, which the file's own bytes don't include.
pub fn padding(last_block: &[u8; 16]) -> Result<usize> {
    let n = usize::from(last_block[15]);
    if n == 0 || n > 16 || last_block[16 - n..].iter().any(|&b| usize::from(b) != n) {
        return Err(Error("FUS file's last block has no valid padding"));
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logic_check_picks_by_low_bits() {
        // '0' is 0x30 (index 0), 'A' 0x41 (1), 'o' 0x6f (15).
        assert_eq!(logic_check("abcdefghijklmnop", "0Ao"), "abp");
        assert_eq!(logic_check("ab", "0Ao"), "ab.");
    }

    #[test]
    fn whitebox_refuses_other_data() {
        assert!(signature(b"nope", "x").is_err());
        let mut short = vec![0u8; HEADER];
        short[..4].copy_from_slice(b"SEAW");
        short[12] = 1;
        assert!(signature(&short, "0123456789abcdef").is_err());
    }

    const ANSWER: &str = "<FUSMsg><FUSBody><Results><Status>200</Status></Results><Put>\
        <BINARY_NAME><Data>SM-X_1_20180101000000_abcdefghij_fac.zip.enc4</Data></BINARY_NAME>\
        <BINARY_BYTE_SIZE><Data>1234</Data></BINARY_BYTE_SIZE>\
        <BINARY_SW_VERSION><Data>A/B/C/A</Data></BINARY_SW_VERSION>\
        <BINARY_LOCAL_CODE><Data>DBT</Data></BINARY_LOCAL_CODE>\
        <DEVICE_MODEL_TYPE><Data>9</Data></DEVICE_MODEL_TYPE>\
        <MODEL_PATH><Data>/neofus/9/</Data></MODEL_PATH>\
        <LOGIC_VALUE_FACTORY><Data>0123456789abcdef</Data></LOGIC_VALUE_FACTORY>\
        </Put></FUSBody></FUSMsg>";

    #[test]
    fn inform_answer() {
        let inform = parse_inform(ANSWER).unwrap();
        assert_eq!(inform.name, "SM-X_1_20180101000000_abcdefghij_fac.zip.enc4");
        assert_eq!(inform.path, "/neofus/9/");
        assert_eq!(inform.size, 1234);
        assert_eq!(inform.version, "A/B/C/A");
        let check = logic_check("A/B/C/A", "0123456789abcdef");
        assert_eq!(check, "A/B/C/A.../B/C/A");
        assert_eq!(inform.key, <[u8; 16]>::from(Md5::digest(check.as_bytes())));
        assert!(parse_inform("<Status>400</Status>").is_err());
    }

    #[test]
    fn requests_carry_their_fields() {
        let body = binary_inform(
            "SM-G900F",
            "DBT",
            "G900FXXU1CRA2/G900FDBT1CRB1/G900FXXU1CQK3/G900FXXU1CRA2",
            "0123456789abcdef",
        );
        assert!(body.contains("<BINARY_MODEL_NAME><Data>SM-G900F</Data></BINARY_MODEL_NAME>"));
        assert!(body.contains("<LOGIC_CHECK><Data>G900FXXU1C900FXX</Data>"));
        let init = binary_init(&parse_inform(ANSWER).unwrap(), "0123456789abcdef");
        // Name minus its last 9 characters, its last 16 of those.
        assert!(init.contains("<LOGIC_CHECK><Data>0_abcdefgh_abcde<"));
        assert!(init.contains("<DEVICE_MODEL_TYPE><Data>9</Data>"));
    }

    #[test]
    fn ecb_blocks_decrypt_alone() {
        let key = [7u8; 16];
        let cipher = aes::Aes128::new((&key).into());
        let plain: Vec<u8> = (0..64u8).collect();
        let mut enc = plain.clone();
        for block in enc.chunks_exact_mut(16) {
            aes::cipher::BlockEncrypt::encrypt_block(&cipher, block.into());
        }
        let mut tail = enc[32..].to_vec();
        decrypt_blocks(&key, &mut tail).unwrap();
        assert_eq!(tail, &plain[32..]);
        assert!(decrypt_blocks(&key, &mut [0u8; 15]).is_err());
    }

    #[test]
    fn padding_is_checked() {
        let mut block = [0u8; 16];
        block[12..].copy_from_slice(&[4; 4]);
        assert_eq!(padding(&block).unwrap(), 4);
        block[12] = 3;
        assert!(padding(&block).is_err());
    }
}
