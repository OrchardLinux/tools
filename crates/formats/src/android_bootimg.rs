//! Android boot images, versions 0 and 2: what a Qualcomm phone's bootloader (lk,
//! lk2nd) loads and starts, in a boot partition or sent with fastboot `boot`.
//!
//! A header page, then the kernel, the RAM disk and an optional second stage,
//! each padded to whole pages. The header names the load addresses, the
//! kernel command line and an id: the SHA-1 of each part followed by its size,
//! as AOSP's mkbootimg makes it (layout: AOSP `boot_img_hdr_v0`). A mainline
//! kernel's device tree goes after the kernel (`kernel` = zImage + DTB), where
//! lk2nd finds it, picks it and fills in memory, command line and RAM disk.
//! Version 2 has a place of its own for the device tree, after the second
//! stage (AOSP `boot_img_hdr_v2`): U-Boot takes it only from there.
use crate::{Error, Result};
use sha1::{Digest, Sha1};

const MAGIC: &[u8; 8] = b"ANDROID!";
const NAME: usize = 16;
const CMDLINE: usize = 512;
const EXTRA_CMDLINE: usize = 1024;
/// The v0 header's own size: magic, ten words, name, command line, id, extra command line.
const HEADER: usize = 8 + 10 * 4 + NAME + CMDLINE + 32 + EXTRA_CMDLINE;
/// What versions 1 and 2 add: the recovery DTBO's size and offset and the
/// header's size, then the device tree's size and load address.
const HEADER_V2: usize = HEADER + 4 + 8 + 4 + 4 + 8;

/// Where the bootloader puts each part: a base and the offsets mkbootimg
/// adds to it, as a board's boot data gives them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub base: u32,
    pub kernel_offset: u32,
    pub ramdisk_offset: u32,
    pub second_offset: u32,
    pub tags_offset: u32,
    pub page_size: u32,
}

/// A boot image to make or as read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootImage {
    pub layout: Layout,
    pub kernel: Vec<u8>,
    pub ramdisk: Vec<u8>,
    pub second: Vec<u8>,
    /// The device tree in its own place, which makes a version 2 image; empty for version 0.
    pub dtb: Vec<u8>,
    pub cmdline: String,
    pub name: String,
}

impl BootImage {
    /// The image's bytes.
    pub fn build(&self) -> Result<Vec<u8>> {
        let page = self.layout.page_size as usize;
        if !page.is_power_of_two() || page < HEADER.next_power_of_two() {
            return Err(Error(
                "boot image page size must be a power of two of at least 2048",
            ));
        }
        if self.name.len() >= NAME || !self.name.is_ascii() {
            return Err(Error(
                "boot image name is longer than 15 bytes or not ASCII",
            ));
        }
        let cmdline = self.cmdline.as_bytes();
        // Both fields end in a NUL, as mkbootimg keeps them.
        if cmdline.len() > CMDLINE + EXTRA_CMDLINE - 2 || cmdline.contains(&0) {
            return Err(Error(
                "boot image command line is longer than 1534 bytes or has a NUL",
            ));
        }
        let size = |part: &[u8]| {
            u32::try_from(part.len()).map_err(|_| Error("boot image part over 4 GiB"))
        };
        let (kernel_size, ramdisk_size, second_size) = (
            size(&self.kernel)?,
            size(&self.ramdisk)?,
            size(&self.second)?,
        );
        let at = |offset: u32| self.layout.base.wrapping_add(offset);

        let mut header = Vec::with_capacity(page);
        header.extend_from_slice(MAGIC);
        for word in [
            kernel_size,
            at(self.layout.kernel_offset),
            ramdisk_size,
            at(self.layout.ramdisk_offset),
            second_size,
            at(self.layout.second_offset),
            at(self.layout.tags_offset),
            self.layout.page_size,
            if self.dtb.is_empty() { 0 } else { 2 }, // header version
            0, // OS version and patch level
        ] {
            header.extend_from_slice(&word.to_le_bytes());
        }
        header.extend_from_slice(&padded(self.name.as_bytes(), NAME));
        let (first, rest) = cmdline.split_at(cmdline.len().min(CMDLINE - 1));
        header.extend_from_slice(&padded(first, CMDLINE));
        header.extend_from_slice(&padded(&id(&self.kernel, &self.ramdisk, &self.second, &self.dtb), 32));
        header.extend_from_slice(&padded(rest, EXTRA_CMDLINE));
        debug_assert_eq!(header.len(), HEADER);
        if !self.dtb.is_empty() {
            header.extend_from_slice(&[0; 12]); // no recovery DTBO
            header.extend_from_slice(&(HEADER_V2 as u32).to_le_bytes());
            header.extend_from_slice(&size(&self.dtb)?.to_le_bytes());
            header.extend_from_slice(&u64::from(at(self.layout.tags_offset)).to_le_bytes());
            debug_assert_eq!(header.len(), HEADER_V2);
        }

        let mut image = header;
        for part in [&self.kernel[..], &self.ramdisk, &self.second, &self.dtb] {
            pad_to(&mut image, page);
            image.extend_from_slice(part);
        }
        pad_to(&mut image, page);
        Ok(image)
    }

    /// Reads a version 0 or 2 image back.
    pub fn parse(image: &[u8]) -> Result<BootImage> {
        if image.len() < HEADER || &image[..8] != MAGIC {
            return Err(Error("not an Android boot image"));
        }
        let word = |n: usize| u32::from_le_bytes(image[8 + 4 * n..12 + 4 * n].try_into().unwrap());
        let dtb_size = match word(8) {
            0 => 0,
            2 if image.len() >= HEADER_V2 && image[HEADER..HEADER + 4] == [0; 4] => {
                u32::from_le_bytes(image[HEADER + 16..HEADER + 20].try_into().unwrap())
            }
            _ => return Err(Error("Android boot image of a header version other than 0 and 2, or with a recovery DTBO")),
        };
        let (kernel_size, kernel_addr, ramdisk_size, ramdisk_addr) =
            (word(0), word(1), word(2), word(3));
        let (second_size, second_addr, tags_addr, page_size) = (word(4), word(5), word(6), word(7));
        let page = page_size as usize;
        if !page.is_power_of_two() || page < HEADER.next_power_of_two() {
            return Err(Error("bad Android boot image page size"));
        }
        let text = |from: usize, len: usize| {
            let field = &image[from..from + len];
            field[..field.iter().position(|&b| b == 0).unwrap_or(len)].to_vec()
        };
        let name =
            String::from_utf8(text(48, NAME)).map_err(|_| Error("boot image name is not UTF-8"))?;
        let mut cmdline = text(48 + NAME, CMDLINE);
        cmdline.extend(text(48 + NAME + CMDLINE + 32, EXTRA_CMDLINE));
        let cmdline = String::from_utf8(cmdline)
            .map_err(|_| Error("boot image command line is not UTF-8"))?;

        let mut offset = page;
        let mut part = |size: u32| -> Result<Vec<u8>> {
            let end = offset
                .checked_add(size as usize)
                .filter(|&end| end <= image.len());
            let end = end.ok_or(Error("truncated Android boot image"))?;
            let bytes = image[offset..end].to_vec();
            offset = end.div_ceil(page) * page;
            Ok(bytes)
        };
        let (kernel, ramdisk, second, dtb) = (
            part(kernel_size)?,
            part(ramdisk_size)?,
            part(second_size)?,
            part(dtb_size)?,
        );
        // The header holds absolute addresses, not mkbootimg's base and
        // offsets: read back, they are offsets from base 0.
        let layout = Layout {
            base: 0,
            kernel_offset: kernel_addr,
            ramdisk_offset: ramdisk_addr,
            second_offset: second_addr,
            tags_offset: tags_addr,
            page_size,
        };
        Ok(BootImage {
            layout,
            kernel,
            ramdisk,
            second,
            dtb,
            cmdline,
            name,
        })
    }
}

/// mkbootimg's id: SHA-1 over each part and its little-endian size; with a
/// device tree, over the (absent) recovery DTBO's and the tree's too.
fn id(kernel: &[u8], ramdisk: &[u8], second: &[u8], dtb: &[u8]) -> Vec<u8> {
    let mut sha = Sha1::new();
    let version_2: &[&[u8]] = if dtb.is_empty() { &[] } else { &[&[], dtb] };
    for part in [kernel, ramdisk, second].iter().chain(version_2) {
        sha.update(part);
        sha.update((part.len() as u32).to_le_bytes());
    }
    sha.finalize().to_vec()
}

fn padded(bytes: &[u8], len: usize) -> Vec<u8> {
    let mut field = bytes.to_vec();
    field.resize(len, 0);
    field
}

fn pad_to(image: &mut Vec<u8>, page: usize) {
    image.resize(image.len().div_ceil(page) * page, 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Galaxy S5's (klte) addresses, as postmarketOS's deviceinfo gives them.
    const KLTE: Layout = Layout {
        base: 0,
        kernel_offset: 0x8000,
        ramdisk_offset: 0x0200_0000,
        second_offset: 0x00f0_0000,
        tags_offset: 0x01e0_0000,
        page_size: 2048,
    };

    fn image(cmdline: &str) -> BootImage {
        BootImage {
            layout: KLTE,
            kernel: vec![0x11; 5000],
            ramdisk: vec![0x22; 3000],
            second: Vec::new(),
            dtb: Vec::new(),
            cmdline: cmdline.to_string(),
            name: "orchard".to_string(),
        }
    }

    #[test]
    fn header_fields_and_page_layout() {
        let bytes = image("console=tty0 rdinit=/init").build().unwrap();
        let word = |n: usize| u32::from_le_bytes(bytes[8 + 4 * n..12 + 4 * n].try_into().unwrap());
        assert_eq!(&bytes[..8], b"ANDROID!");
        assert_eq!((word(0), word(1)), (5000, 0x8000));
        assert_eq!((word(2), word(3)), (3000, 0x0200_0000));
        assert_eq!(
            (word(4), word(5), word(6), word(7)),
            (0, 0x00f0_0000, 0x01e0_0000, 2048)
        );
        // Header page, three kernel pages, two RAM disk pages.
        assert_eq!(bytes.len(), 2048 * 6);
        assert_eq!(bytes[2048], 0x11);
        assert_eq!(bytes[2048 * 4], 0x22);
        assert_eq!(&bytes[48..55], b"orchard");
    }

    #[test]
    fn the_id_is_mkbootimgs_sha1_of_parts_and_sizes() {
        let bytes = image("").build().unwrap();
        let mut sha = Sha1::new();
        sha.update(vec![0x11; 5000]);
        sha.update(5000u32.to_le_bytes());
        sha.update(vec![0x22; 3000]);
        sha.update(3000u32.to_le_bytes());
        sha.update(0u32.to_le_bytes());
        let at = 48 + NAME + CMDLINE;
        assert_eq!(&bytes[at..at + 20], &sha.finalize()[..]);
        assert!(bytes[at + 20..at + 32].iter().all(|&b| b == 0));
    }

    #[test]
    fn reads_back_what_it_builds() {
        let built = image("console=ttyMSM0,115200n8 msm.allow_vram_carveout=1");
        assert_eq!(BootImage::parse(&built.build().unwrap()).unwrap(), built);
    }

    #[test]
    fn a_device_tree_of_its_own_makes_version_2() {
        let mut built = image("rdinit=/init");
        built.layout.page_size = 4096;
        built.dtb = vec![0x33; 700];
        let bytes = built.build().unwrap();
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        // Version, then no recovery DTBO, the header's size and the tree's.
        assert_eq!(word(8 + 4 * 8), 2);
        assert_eq!(
            (word(1632), word(1644), word(1648)),
            (0, HEADER_V2 as u32, 700)
        );
        // Header page, two kernel pages, one RAM disk page, the tree's page.
        assert_eq!(bytes.len(), 4096 * 5);
        assert_eq!(bytes[4096 * 4], 0x33);
        assert_eq!(BootImage::parse(&bytes).unwrap(), built);
    }

    #[test]
    fn a_long_command_line_continues_in_the_extra_field() {
        let long = "x".repeat(900);
        let bytes = image(&long).build().unwrap();
        // 511 bytes and a NUL in the first field, the rest after the id.
        assert_eq!(bytes[48 + NAME + CMDLINE - 1], 0);
        assert_eq!(BootImage::parse(&bytes).unwrap().cmdline, long);
        assert!(image(&"x".repeat(1534)).build().is_ok());
        assert!(image(&"x".repeat(1535)).build().is_err());
    }

    #[test]
    fn refuses_what_lk_would_not_take() {
        let mut bad = image("");
        bad.layout.page_size = 1000;
        assert!(bad.build().is_err());
        assert!(BootImage {
            name: "x".repeat(16),
            ..image("")
        }
        .build()
        .is_err());
        assert!(BootImage::parse(b"ANDROID?").is_err());
        let mut truncated = image("").build().unwrap();
        truncated.truncate(2048 * 2);
        assert!(BootImage::parse(&truncated).is_err());
    }
}
