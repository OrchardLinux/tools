//! Reading files of an ext4 filesystem by path: superblock, group
//! descriptors, inodes, extent trees and directories, no more. Only what
//! finding a file and its blocks needs; journal, checksums and inline data
//! are not read. Android's system images are ext4 with extents.
use crate::{Error, Result};

const SUPERBLOCK: u64 = 1024;
const MAGIC: u16 = 0xef53;
const ROOT: u32 = 2;
const EXTENTS_FLAG: u32 = 0x80000;
const INCOMPAT_64BIT: u32 = 0x80;
const EXTENT_MAGIC: u16 = 0xf30a;
/// Extent-tree depth beyond which a tree is refused (ext4 allows 5).
const MAX_DEPTH: u16 = 5;

/// The filesystem's bytes, read at an offset.
pub trait Disk {
    fn read(&mut self, offset: u64, len: usize) -> Result<Vec<u8>>;
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().expect("2 bytes"))
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Superblock {
    pub block_size: u64,
    pub inodes_per_group: u32,
    pub inode_size: u16,
    pub first_data_block: u32,
    pub descriptor_size: u16,
    pub blocks: u64,
}

impl Superblock {
    pub fn read(disk: &mut dyn Disk) -> Result<Superblock> {
        let b = disk.read(SUPERBLOCK, 1024)?;
        if b.len() < 1024 || u16_at(&b, 56) != MAGIC {
            return Err(Error("not an ext4 filesystem"));
        }
        let log = u32_at(&b, 24);
        if log > 6 {
            return Err(Error("bad ext4 block size"));
        }
        let incompat = u32_at(&b, 96);
        let wide = incompat & INCOMPAT_64BIT != 0;
        let descriptor_size = if wide { u16_at(&b, 254).max(32) } else { 32 };
        let mut blocks = u64::from(u32_at(&b, 4));
        if wide {
            blocks |= u64::from(u32_at(&b, 336)) << 32;
        }
        let rev = u32_at(&b, 76);
        let sb = Superblock {
            block_size: 1024 << log,
            inodes_per_group: u32_at(&b, 40),
            inode_size: if rev == 0 { 128 } else { u16_at(&b, 88) },
            first_data_block: u32_at(&b, 20),
            descriptor_size,
            blocks,
        };
        if sb.inodes_per_group == 0 || sb.inode_size < 128 {
            return Err(Error("bad ext4 superblock"));
        }
        Ok(sb)
    }
}

/// A run of a file's blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    /// The file's block it starts at.
    pub logical: u64,
    /// The filesystem's block it is in.
    pub physical: u64,
    pub blocks: u64,
}

/// What a file's inode says about its data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inode {
    pub mode: u16,
    pub size: u64,
    pub extents: Vec<Extent>,
}

impl Inode {
    pub fn is_dir(&self) -> bool {
        self.mode & 0xf000 == 0x4000
    }

    pub fn is_file(&self) -> bool {
        self.mode & 0xf000 == 0x8000
    }

    /// The byte ranges (offset in the filesystem, length) holding the
    /// file's `size` bytes, in order. Blocks no extent covers (holes) are
    /// refused.
    pub fn ranges(&self, block_size: u64) -> Result<Vec<(u64, u64)>> {
        let mut out: Vec<(u64, u64)> = Vec::new();
        let mut next = 0u64;
        let mut left = self.size;
        let mut extents = self.extents.clone();
        extents.sort_by_key(|e| e.logical);
        for e in extents {
            if left == 0 {
                break;
            }
            if e.logical != next {
                return Err(Error("ext4 file has a hole"));
            }
            let len = (e.blocks * block_size).min(left);
            let at = e.physical * block_size;
            match out.last_mut() {
                Some(last) if last.0 + last.1 == at => last.1 += len,
                _ => out.push((at, len)),
            }
            left -= len;
            next += e.blocks;
        }
        if left != 0 {
            return Err(Error("ext4 file's extents end before its size"));
        }
        Ok(out)
    }
}

pub struct Filesystem<'a> {
    disk: &'a mut dyn Disk,
    pub superblock: Superblock,
}

impl<'a> Filesystem<'a> {
    pub fn open(disk: &'a mut dyn Disk) -> Result<Filesystem<'a>> {
        let superblock = Superblock::read(disk)?;
        Ok(Filesystem { disk, superblock })
    }

    fn block(&mut self, n: u64) -> Result<Vec<u8>> {
        let size = self.superblock.block_size;
        if n >= self.superblock.blocks {
            return Err(Error("ext4 block beyond the filesystem"));
        }
        self.disk.read(n * size, size as usize)
    }

    pub fn inode(&mut self, number: u32) -> Result<Inode> {
        let sb = self.superblock;
        if number == 0 {
            return Err(Error("ext4 inode 0"));
        }
        let group = u64::from((number - 1) / sb.inodes_per_group);
        let index = u64::from((number - 1) % sb.inodes_per_group);
        let table_block = u64::from(sb.first_data_block) + 1;
        let at = table_block * sb.block_size + group * u64::from(sb.descriptor_size);
        let d = self.disk.read(at, usize::from(sb.descriptor_size))?;
        let mut table = u64::from(u32_at(&d, 8));
        if sb.descriptor_size >= 64 {
            table |= u64::from(u32_at(&d, 40)) << 32;
        }
        let at = table * sb.block_size + index * u64::from(sb.inode_size);
        let b = self.disk.read(at, 128)?;
        let mode = u16_at(&b, 0);
        let size = u64::from(u32_at(&b, 4)) | u64::from(u32_at(&b, 108)) << 32;
        let flags = u32_at(&b, 32);
        if flags & EXTENTS_FLAG == 0 {
            return Err(Error(
                "ext4 inode without extents (block maps are not read)",
            ));
        }
        let mut extents = Vec::new();
        self.extents(&b[40..100], 0, &mut extents)?;
        Ok(Inode {
            mode,
            size,
            extents,
        })
    }

    fn extents(&mut self, node: &[u8], level: u16, out: &mut Vec<Extent>) -> Result<()> {
        if node.len() < 12 || u16_at(node, 0) != EXTENT_MAGIC || level > MAX_DEPTH {
            return Err(Error("bad ext4 extent tree"));
        }
        let entries = usize::from(u16_at(node, 2));
        let depth = u16_at(node, 6);
        if 12 + entries * 12 > node.len() {
            return Err(Error("ext4 extent node overflows"));
        }
        for i in 0..entries {
            let e = &node[12 + i * 12..24 + i * 12];
            if depth == 0 {
                let len = u16_at(e, 4);
                // Lengths above 32768 mark extents allocated but not written.
                let (blocks, written) = if len > 32768 {
                    (len - 32768, false)
                } else {
                    (len, true)
                };
                if !written {
                    return Err(Error("ext4 extent not written"));
                }
                out.push(Extent {
                    logical: u64::from(u32_at(e, 0)),
                    physical: u64::from(u16_at(e, 6)) << 32 | u64::from(u32_at(e, 8)),
                    blocks: u64::from(blocks),
                });
            } else {
                let child = u64::from(u32_at(e, 4)) | u64::from(u16_at(e, 8)) << 32;
                let block = self.block(child)?;
                self.extents(&block, level + 1, out)?;
            }
        }
        Ok(())
    }

    /// The bytes of a file whose inode is read.
    pub fn read(&mut self, inode: &Inode) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        for (at, len) in inode.ranges(self.superblock.block_size)? {
            out.extend(self.disk.read(at, len as usize)?);
        }
        Ok(out)
    }

    /// The entries of a directory: name and inode number.
    pub fn list(&mut self, dir: &Inode) -> Result<Vec<(String, u32)>> {
        if !dir.is_dir() {
            return Err(Error("not an ext4 directory"));
        }
        let data = self.read(dir)?;
        let mut out = Vec::new();
        let bs = self.superblock.block_size as usize;
        for block in data.chunks(bs) {
            let mut at = 0;
            while at + 8 <= block.len() {
                let inode = u32_at(block, at);
                let len = usize::from(u16_at(block, at + 4));
                let name_len = usize::from(block[at + 6]);
                if len < 8 || at + len > block.len() || 8 + name_len > len {
                    return Err(Error("bad ext4 directory entry"));
                }
                if inode != 0 && name_len > 0 {
                    let name = String::from_utf8_lossy(&block[at + 8..at + 8 + name_len]);
                    if name != "." && name != ".." {
                        out.push((name.into_owned(), inode));
                    }
                }
                at += len;
            }
        }
        Ok(out)
    }

    /// The inode at `path`, relative to the root.
    pub fn lookup(&mut self, path: &str) -> Result<(u32, Inode)> {
        let mut number = ROOT;
        let mut inode = self.inode(ROOT)?;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            let entries = self.list(&inode)?;
            number = entries
                .iter()
                .find(|(name, _)| name == part)
                .map(|(_, n)| *n)
                .ok_or(Error("no such file in the ext4 filesystem"))?;
            inode = self.inode(number)?;
        }
        Ok((number, inode))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Disk for Vec<u8> {
        fn read(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
            self.get(offset as usize..offset as usize + len)
                .map(<[u8]>::to_vec)
                .ok_or(Error("read past the end"))
        }
    }

    const BS: usize = 1024;

    fn put16(b: &mut [u8], at: usize, v: u16) {
        b[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn put32(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// An inode with one extent at `block`.
    fn inode(img: &mut [u8], number: usize, mode: u16, size: u32, block: u32, blocks: u16) {
        let at = 5 * BS + (number - 1) * 128;
        let b = &mut img[at..at + 128];
        put16(b, 0, mode);
        put32(b, 4, size);
        put32(b, 32, EXTENTS_FLAG);
        put16(b, 40, EXTENT_MAGIC);
        put16(b, 42, 1);
        put16(b, 44, 4);
        put32(b, 52, 0);
        put16(b, 56, blocks);
        put32(b, 60, block);
    }

    fn dirent(block: &mut [u8], at: usize, inode: u32, name: &str, len: u16) -> usize {
        put32(block, at, inode);
        put16(block, at + 4, len);
        block[at + 6] = name.len() as u8;
        block[at + 8..at + 8 + name.len()].copy_from_slice(name.as_bytes());
        at + usize::from(len)
    }

    /// A 1 KiB-block filesystem: / holds etc/, etc/ holds a two-block file.
    fn image() -> Vec<u8> {
        let mut img = vec![0u8; 32 * BS];
        let sb = &mut img[1024..2048];
        put32(sb, 4, 32);
        put32(sb, 20, 1);
        put32(sb, 24, 0);
        put32(sb, 40, 16);
        put16(sb, 56, MAGIC);
        put32(sb, 76, 1);
        put16(sb, 88, 128);
        // Group descriptor in block 2: inode table at block 5.
        put32(&mut img[2 * BS..], 8, 5);
        inode(&mut img, 2, 0x41ed, BS as u32, 20, 1);
        inode(&mut img, 11, 0x41ed, BS as u32, 21, 1);
        inode(&mut img, 12, 0x81a4, 1500, 22, 2);
        let root = &mut img[20 * BS..21 * BS];
        let at = dirent(root, 0, 2, ".", 12);
        let at = dirent(root, at, 2, "..", 12);
        dirent(root, at, 11, "etc", (BS - at) as u16);
        let etc = &mut img[21 * BS..22 * BS];
        let at = dirent(etc, 0, 11, ".", 12);
        let at = dirent(etc, at, 2, "..", 12);
        let at = dirent(etc, at, 0, "gone", 16);
        dirent(etc, at, 12, "nvram.txt", (BS - at) as u16);
        for (i, b) in img[22 * BS..22 * BS + 1500].iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        img
    }

    #[test]
    fn finds_a_file() {
        let mut img = image();
        let mut fs = Filesystem::open(&mut img).unwrap();
        assert_eq!(fs.superblock.block_size, 1024);
        let (number, inode) = fs.lookup("etc/nvram.txt").unwrap();
        assert_eq!(number, 12);
        assert!(inode.is_file());
        assert_eq!(inode.ranges(1024).unwrap(), vec![(22 * 1024, 1500)]);
        let data = fs.read(&inode).unwrap();
        assert_eq!(data.len(), 1500);
        assert_eq!(data[300], (300 % 251) as u8);
        assert!(fs.lookup("etc/gone").is_err());
        assert!(fs.lookup("etc/nvram.txt/x").is_err());
    }

    #[test]
    fn refuses_other_data() {
        let mut img = vec![0u8; 4096];
        assert!(Filesystem::open(&mut img).is_err());
    }

    #[test]
    fn ranges_join_and_refuse_holes() {
        let inode = Inode {
            mode: 0x8000,
            size: 5000,
            extents: vec![
                Extent {
                    logical: 1,
                    physical: 11,
                    blocks: 1,
                },
                Extent {
                    logical: 0,
                    physical: 10,
                    blocks: 1,
                },
            ],
        };
        assert_eq!(inode.ranges(4096).unwrap(), vec![(40960, 5000)]);
        let hole = Inode {
            extents: vec![Extent {
                logical: 1,
                physical: 11,
                blocks: 1,
            }],
            ..inode
        };
        assert!(hole.ranges(4096).is_err());
    }
}
