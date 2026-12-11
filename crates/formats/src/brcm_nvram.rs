//! Broadcom text NVRAM, the `key=value` file brcmfmac reads next to its
//! firmware (`brcmfmac*-sdio.txt`).
use crate::{Error, Result};

/// The NVRAM with a `macaddr` line set to `placeholder_mac` added at the end
/// when it has none; unchanged when it has one.
///
/// Some firmware never brings its interface up without the line (the iPad
/// 2's BCM4329), and iOS's copy has none: iOS gives the address from syscfg.
pub fn add_macaddr(nvram: &[u8], placeholder_mac: &str) -> Result<Vec<u8>> {
    let text = std::str::from_utf8(nvram)
        .ok()
        .filter(|t| t.is_ascii() && !t.contains('\0'))
        .ok_or(Error("NVRAM is not ASCII text"))?;
    let has_macaddr = text.split(['\n', '\r']).any(|line| {
        let line = line.split('#').next().unwrap_or("");
        line.split_once('=')
            .is_some_and(|(key, _)| key.trim_matches([' ', '\t']) == "macaddr")
    });
    if has_macaddr {
        return Ok(nvram.to_vec());
    }
    let mut out = nvram.to_vec();
    let newline: &[u8] = if text.contains("\r\n") {
        b"\r\n"
    } else {
        b"\n"
    };
    if !out.is_empty() && !out.ends_with(b"\n") && !out.ends_with(b"\r") {
        out.extend(newline);
    }
    out.extend(format!("macaddr={placeholder_mac}").as_bytes());
    out.extend(newline);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: &str = "02:00:00:00:00:00";

    #[test]
    fn adds_the_line_at_the_end() {
        assert_eq!(
            add_macaddr(b"boardtype=0x1\nsromrev=3\n", MAC).unwrap(),
            b"boardtype=0x1\nsromrev=3\nmacaddr=02:00:00:00:00:00\n"
        );
        // A last line without its newline gets one first.
        assert_eq!(
            add_macaddr(b"boardtype=0x1", MAC).unwrap(),
            b"boardtype=0x1\nmacaddr=02:00:00:00:00:00\n"
        );
        assert_eq!(
            add_macaddr(b"", MAC).unwrap(),
            b"macaddr=02:00:00:00:00:00\n"
        );
    }

    #[test]
    fn keeps_the_files_line_endings() {
        assert_eq!(
            add_macaddr(b"a=1\r\nb=2", MAC).unwrap(),
            b"a=1\r\nb=2\r\nmacaddr=02:00:00:00:00:00\r\n"
        );
    }

    #[test]
    fn leaves_an_nvram_with_an_address_alone() {
        for nvram in [
            &b"a=1\nmacaddr=00:11:22:33:44:55\n"[..],
            b"a=1\r\n  macaddr = 00:11:22:33:44:55",
        ] {
            assert_eq!(add_macaddr(nvram, MAC).unwrap(), nvram);
        }
    }

    #[test]
    fn a_commented_or_longer_key_is_not_the_address() {
        assert_eq!(
            add_macaddr(b"#macaddr=00:11:22:33:44:55\nmacaddr2=1\n", MAC).unwrap(),
            b"#macaddr=00:11:22:33:44:55\nmacaddr2=1\nmacaddr=02:00:00:00:00:00\n"
        );
    }

    #[test]
    fn refuses_what_is_not_text() {
        assert!(add_macaddr(b"a=1\0", MAC).is_err());
        assert!(add_macaddr(&[0xff, b'\n'], MAC).is_err());
    }
}
