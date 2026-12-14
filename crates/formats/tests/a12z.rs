//! The 2020 iPad Pros' (A12Z) touch and USB3 PHY firmware from Apple's own
//! files, against the hashes orchard's J417 recipe pins. The files are not
//! in the tree: point `ORCHARD_TEST_A12Z` at a directory holding the J417
//! recipe's inputs `J417_Multitouch.im4p` (iPadOS 17.7, 21H16) and
//! `kernelcache-24B156` (the decoded kernel of iPadOS 27.2.1) to run these.
use orchard_formats::kernelcache::Kernelcache;
use orchard_formats::z2fw::{self, Bootloader};
use orchard_formats::{im4p, typec_phy};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn input(name: &str, expected: &str) -> Option<Vec<u8>> {
    let dir = PathBuf::from(std::env::var_os("ORCHARD_TEST_A12Z")?);
    let data = std::fs::read(dir.join(name)).unwrap();
    assert_eq!(sha256(&data), expected, "{name}");
    Some(data)
}

#[test]
fn usb3_phy_sram_from_the_24b156_kernelcache() {
    let Some(kernel) = input(
        "kernelcache-24B156",
        "b07e095ae759a0d08b1a2437b119de873abfb47f03d4f56d3420f9c0d689ddde",
    ) else {
        return;
    };
    let kc = Kernelcache::new(&kernel).unwrap();
    let sram = typec_phy::sram(&kc, "com.apple.driver.AppleT8027TypeCPhy").unwrap();
    // What a12z-linux's firmware/usb3-sram.py makes of this kext.
    assert_eq!(
        sha256(&sram),
        "93b2e273ca80f58e4dbc1f5ead5f6573298e0c9e8e995d4c6ac439d81fdcb22f"
    );
}

#[test]
fn k1f19_7_touch_firmware_from_the_21h16_multitouch_image() {
    let Some(image) = input(
        "J417_Multitouch.im4p",
        "bdbfd12e7363c6abeac08d96221a150f1168a3fe7f9d95607361cfb8e15475bc",
    ) else {
        return;
    };
    let mtfw = im4p::payload(&image).unwrap();
    let bootloader = Bootloader {
        hbpp_version: 0x105,
        blob_size: 0x3f0,
    };
    // The recipe's: makez2fw's OTP read first, as on the iPad 8, then the
    // personality with its Poll items and its tap-to-wake calibrations.
    let fw = z2fw::from_mtfw(mtfw, "K1F19,7", true, Some(&bootloader)).unwrap();
    assert_eq!(
        sha256(&fw),
        "83774d09903de00c34e7cdf1fc7f62b51f1d370f03d7cee9a16fda42193bead9"
    );
    let no_otp = z2fw::from_mtfw(mtfw, "K1F19,7", false, Some(&bootloader)).unwrap();
    assert_eq!(
        sha256(&no_otp),
        "37f0a41aa7b8e1e9cca8e6eb7a050576cedf1b1fab9fe0db36c0bc4334ec816c"
    );
}
