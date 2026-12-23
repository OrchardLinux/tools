//! Android boot images, version 0 (AOSP `mkbootimg`'s layout), and the fake
//! header amonet's microloader needs in front of one on Amazon's old LK.
//!
//! An image is its header page, then the kernel, the ramdisk and the second
//! stage, each padded to the page size. The header (1632 bytes) names their
//! sizes and the addresses the loader copies them to; `id` is SHA-1 over
//! each part and its size, as mkbootimg makes it.
//!
//! Behind a fake header ([`behind_fake_header`]) the partition holds the
//! fake 1 KiB header, the image's own first 1 KiB, then the image from 2 KiB
//! on: what the image had at 0x400..0x800 is gone, so that range has to be
//! zero. The LK payload (orchard's boot/mediatek/tank) gives LK back the
//! image as it was on every read of the partition's start ([`as_read`]).
use crate::{Error, Result};
use sha1::{Digest, Sha1};

pub const MAGIC: &[u8; 8] = b"ANDROID!";
/// The header's own bytes, v0.
pub const HEADER: usize = 1632;
/// The fake header in front of the image, and where the image's own goes.
pub const FAKE: usize = 0x400;
const CMDLINE: usize = 512;
const EXTRA_CMDLINE: usize = 1024;

/// Where a loader puts the parts, and the page size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub page: u32,
    pub kernel: u32,
    pub ramdisk: u32,
    pub second: u32,
    pub tags: u32,
}

/// The Fire TV Stick's: base 0x80000000, page 2048, the offsets of Amazon's
/// own tank boot and recovery images (our unit's backup, 2026-12-20:
/// kernel 0x80008000, ramdisk 0x84000000, second 0x80f00000, tags
/// 0x80000100).
pub const TANK: Layout = Layout {
    page: 2048,
    kernel: 0x8000_8000,
    ramdisk: 0x8400_0000,
    second: 0x80f0_0000,
    tags: 0x8000_0100,
};

/// A parsed header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub kernel_size: u32,
    pub ramdisk_size: u32,
    pub second_size: u32,
    pub layout: Layout,
    pub cmdline: String,
    pub id: [u8; 20],
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn pad(out: &mut Vec<u8>, page: usize) {
    out.resize(out.len().next_multiple_of(page), 0);
}

/// An image of `kernel` and `ramdisk` (no second stage) with the command
/// line `cmdline`, which must fit the header's 512 bytes with its NUL;
/// nothing goes into the extra command line.
pub fn build(kernel: &[u8], ramdisk: &[u8], cmdline: &str, layout: Layout) -> Result<Vec<u8>> {
    let page = layout.page as usize;
    if !page.is_power_of_two() || page < 2048 {
        return Err(Error("an Android boot image's page is a power of two of at least 2048 bytes"));
    }
    if cmdline.len() >= CMDLINE || cmdline.contains('\0') {
        return Err(Error("the kernel command line does not fit a v0 boot header (511 bytes)"));
    }
    let (kernel_size, ramdisk_size) = (u32::try_from(kernel.len()), u32::try_from(ramdisk.len()));
    let (Ok(kernel_size), Ok(ramdisk_size)) = (kernel_size, ramdisk_size) else {
        return Err(Error("a boot image part is larger than 4 GiB"));
    };
    let mut id = Sha1::new();
    for (part, size) in [(kernel, kernel_size), (ramdisk, ramdisk_size), (&[][..], 0)] {
        id.update(part);
        id.update(size.to_le_bytes());
    }
    let id = id.finalize();
    let mut out = Vec::with_capacity(page + kernel.len() + ramdisk.len() + 2 * page);
    out.extend_from_slice(MAGIC);
    for word in [
        kernel_size,
        layout.kernel,
        ramdisk_size,
        layout.ramdisk,
        0,
        layout.second,
        layout.tags,
        layout.page,
        0,
        0,
    ] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    out.resize(48 + 16, 0); // name
    out.extend_from_slice(cmdline.as_bytes());
    out.resize(64 + CMDLINE, 0);
    out.extend_from_slice(&id);
    out.resize(64 + CMDLINE + 32 + EXTRA_CMDLINE, 0);
    debug_assert_eq!(out.len(), HEADER);
    pad(&mut out, page);
    out.extend_from_slice(kernel);
    pad(&mut out, page);
    out.extend_from_slice(ramdisk);
    pad(&mut out, page);
    Ok(out)
}

/// The header at the start of `image`.
pub fn parse(image: &[u8]) -> Result<Header> {
    if image.len() < HEADER || &image[..8] != MAGIC {
        return Err(Error("no Android boot image"));
    }
    let layout = Layout {
        kernel: le32(image, 12),
        ramdisk: le32(image, 20),
        second: le32(image, 28),
        tags: le32(image, 32),
        page: le32(image, 36),
    };
    let cmdline = &image[64..64 + CMDLINE];
    let cmdline = &cmdline[..cmdline.iter().position(|&b| b == 0).unwrap_or(CMDLINE)];
    Ok(Header {
        kernel_size: le32(image, 8),
        ramdisk_size: le32(image, 16),
        second_size: le32(image, 24),
        layout,
        cmdline: String::from_utf8_lossy(cmdline).into_owned(),
        id: image[576..596].try_into().unwrap(),
    })
}

/// `image` as it goes into the partition behind `fake` (the 1 KiB fake
/// header, orchard's `tank-microloader.bin`): fake, the image's first 1 KiB,
/// the image from 2 KiB on.
pub fn behind_fake_header(fake: &[u8], image: &[u8]) -> Result<Vec<u8>> {
    if fake.len() != FAKE || &fake[..8] != MAGIC {
        return Err(Error("the fake boot header is not 1 KiB starting ANDROID!"));
    }
    let header = parse(image)?;
    if (header.layout.page as usize) < 2 * FAKE || image.len() < 2 * FAKE {
        return Err(Error("the image's page is too small for a header behind the fake one"));
    }
    if image[FAKE..2 * FAKE].iter().any(|&b| b != 0) {
        return Err(Error("the image's header has data past 1 KiB, which the fake header would cover"));
    }
    let mut out = Vec::with_capacity(image.len());
    out.extend_from_slice(fake);
    out.extend_from_slice(&image[..FAKE]);
    out.extend_from_slice(&image[2 * FAKE..]);
    Ok(out)
}

/// What Amazon's LK reads from a partition written by [`behind_fake_header`]
/// once the LK payload hooks its reads: the image as it was.
pub fn as_read(written: &[u8]) -> Vec<u8> {
    let mut out = written.to_vec();
    if out.len() >= 2 * FAKE {
        out.copy_within(FAKE..2 * FAKE, 0);
        out[FAKE..2 * FAKE].fill(0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake() -> Vec<u8> {
        let mut fake = MAGIC.to_vec();
        fake.resize(FAKE, 0xaa);
        fake
    }

    #[test]
    fn the_header_is_mkbootimgs_v0() {
        let image = build(b"kernel", b"ramdisk!", "console=ttyS0", TANK).unwrap();
        assert_eq!(image.len(), 3 * 2048);
        let header = parse(&image).unwrap();
        assert_eq!((header.kernel_size, header.ramdisk_size, header.second_size), (6, 8, 0));
        assert_eq!(header.layout, TANK);
        assert_eq!(header.cmdline, "console=ttyS0");
        assert_eq!(&image[2048..2054], b"kernel");
        assert_eq!(&image[4096..4104], b"ramdisk!");
        // mkbootimg's id: SHA-1 of each part and its size, the second stage's included.
        let mut id = Sha1::new();
        for (part, size) in [(&b"kernel"[..], 6u32), (b"ramdisk!", 8), (b"", 0)] {
            id.update(part);
            id.update(size.to_le_bytes());
        }
        assert_eq!(header.id[..], id.finalize()[..]);
        assert!(image[HEADER..2048].iter().all(|&b| b == 0));
    }

    #[test]
    fn a_long_command_line_is_refused() {
        assert!(build(b"k", b"r", &"x".repeat(511), TANK).is_ok());
        assert!(build(b"k", b"r", &"x".repeat(512), TANK).is_err());
        assert!(build(b"k", b"r", "a\0b", TANK).is_err());
    }

    #[test]
    fn behind_the_fake_header_lk_reads_the_image_back() {
        let image = build(&[7u8; 5000], &[9u8; 300], "root=PARTUUID=x", TANK).unwrap();
        let written = behind_fake_header(&fake(), &image).unwrap();
        assert_eq!(written.len(), image.len());
        assert_eq!(&written[..FAKE], &fake()[..]);
        assert_eq!(&written[FAKE..2 * FAKE], &image[..FAKE]);
        assert_eq!(&written[2 * FAKE..], &image[2 * FAKE..]);
        assert_eq!(as_read(&written), image);
    }

    #[test]
    fn an_image_with_data_where_the_fake_header_goes_is_refused() {
        let mut image = build(b"k", b"r", "", TANK).unwrap();
        image[FAKE + 3] = 1;
        assert!(behind_fake_header(&fake(), &image).is_err());
        assert!(behind_fake_header(&fake()[..FAKE - 1], &build(b"k", b"r", "", TANK).unwrap()).is_err());
        assert!(behind_fake_header(&fake(), b"not an image").is_err());
    }
}
