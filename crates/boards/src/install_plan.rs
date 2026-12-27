//! Where a system is installed and the plan the device carries out, from the
//! layout the install system reports (`Inspect`). A port of orchard's
//! `install_layout.py` for GPT disks (install protocol 1); the device checks
//! the plan against its live table again before it changes anything.
//!
//! The rules: APFS and every partition that is not a Linux type are never
//! touched, unless the user chose the whole disk ([`whole_disk`]: the plan
//! then names every partition it erases). A target is a free range or one existing Linux partition to
//! replace. The disk has at most one XBOOTLDR boot partition: an existing one
//! is reused, a missing one is made at the start of the target.
use crate::catalog::InstallData;
use orchard_cache::{Code, Error, Result};
use serde::Deserialize;
use orchard_formats::lwvm;
use serde_json::{json, Value};

pub const XBOOTLDR: &str = "bc13c2ff-59e6-4262-a352-b275fd6f7172";
pub const ROOT_ARM64: &str = "b921b045-1df0-41c3-af44-4c6f280d3fae";
pub const LINUX_DATA: &str = "0fc63daf-8483-4772-8e79-3d69d8477de4";
const LINUX_HOME: &str = "933ac7e1-2eb4-4f13-b844-0e14e2aef915";
const LINUX_SWAP: &str = "0657fd6d-a4ab-43c4-84e5-0933c84b4f4f";

/// Whether a partition type is a Linux one as resize-apfs counts them
/// (`Partition.isLinux`): the split may only erase these.
pub fn is_linux(kind: &str) -> bool {
    let kind = kind.to_ascii_lowercase();
    [LINUX_DATA, ROOT_ARM64, XBOOTLDR, LINUX_HOME, LINUX_SWAP].contains(&kind.as_str())
}

/// What a split shares out after iOS's APFS partition, from the partitions
/// as (first LBA, type GUID): the indexes of the Linux partitions right after
/// it, in disk order, up to the first partition of any other kind, and the
/// last sector the split may use (just before that partition, else the
/// disk's last usable one). Any other partition after it stays: tvOS 14 and
/// later keep Apple's recovery system in a second APFS partition at the end
/// of an Apple TV HD's disk (orchard#820). resize-apfs's
/// `StorageLayout.replaceableFollowing`; the host, the companion's helper and
/// the in-app installer all count so.
pub fn split_run(apfs_last: u64, last_usable: u64, partitions: &[(u64, &str)]) -> (Vec<usize>, u64) {
    let mut after: Vec<usize> = (0..partitions.len()).filter(|&i| partitions[i].0 > apfs_last).collect();
    after.sort_by_key(|&i| partitions[i].0);
    let mut run = Vec::new();
    for i in after {
        if !is_linux(partitions[i].1) {
            return (run, partitions[i].0 - 1);
        }
        run.push(i);
    }
    (run, last_usable)
}
const MIB: u64 = 1 << 20;
/// A new boot partition (orchard docs/boot-contract.md): a system's kernel,
/// initrd and device tree take about 10 MB, so it holds dozens. One that is
/// there already (1 GiB, from installers before) is reused as it is.
pub const BOOT_BYTES: u64 = 512 * MIB;
/// The least root partition for a release that declares no `minimum_bytes`:
/// with a new boot partition, 10 GB in all (orchard
/// docs/distribution-contract.md, Space a system needs).
pub const DEFAULT_MINIMUM_BYTES: u64 = 10_000_000_000 - BOOT_BYTES;

/// The least root partition for a release: its `minimum_bytes`, or
/// [`DEFAULT_MINIMUM_BYTES`] where it declares none.
pub fn root_floor(minimum_bytes: Option<u64>) -> u64 {
    minimum_bytes.unwrap_or(DEFAULT_MINIMUM_BYTES)
}
pub const PLAN_VERSION: u64 = 2;
/// The boot partition on an LwVM disk, whose space is the tablet's own
/// flash: the kernel, initrd and device tree of a few systems fit, and
/// FAT32 is possible. It takes whole chunks, so at least this.
pub const LWVM_BOOT_BYTES: u64 = 512 * MIB;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Disk {
    pub path: String,
    pub sector: u64,
    #[serde(default)]
    pub bytes: u64,
    pub table_sha256: String,
    /// `lwvm` on the 32-bit boards, whose disk is iOS's; a GPT disk says
    /// nothing or `gpt`.
    #[serde(default)]
    pub table: Option<String>,
    /// On an LwVM disk: how many of its eight entries are taken.
    #[serde(default)]
    pub entries: Option<u64>,
    /// On an LwVM disk: the size of a chunk, the unit entries are made of.
    #[serde(default)]
    pub chunk_bytes: Option<u64>,
    /// On an LwVM disk: the header after the device checked its primary and
    /// backup copies agree, which a new entry is added to.
    #[serde(default, skip)]
    pub header: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Partition {
    pub number: u64,
    pub start: u64,
    pub blocks: u64,
    #[serde(default)]
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub partuuid: String,
    /// `ext4`, `vfat`, `apfs` or None, from the partition's first 4 KiB.
    #[serde(default)]
    pub fs: Option<String>,
    #[serde(default)]
    pub fs_uuid: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    /// An LwVM entry's attributes; any (encryption) rule it out as a target.
    #[serde(default)]
    pub attributes: u64,
    /// An LwVM entry whose chunks are scattered: the device's kernel shows
    /// it on its view disk (`applesftlNlwvm`), and `start` is where it lies
    /// there ([`lwvm::place`]).
    #[serde(default)]
    pub scattered: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Free {
    pub start: u64,
    pub blocks: u64,
}

/// The layout the install system reports.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Layout {
    pub disk: Disk,
    pub partitions: Vec<Partition>,
    pub free: Vec<Free>,
    /// Linux entries of an LwVM disk that the device's kernel did not add,
    /// each said as the person reads it: a partition no system can go into
    /// with this install system.
    #[serde(default)]
    pub unusable: Vec<String>,
}

impl Layout {
    pub fn from_inspect(value: &Value) -> Result<Layout> {
        if value["disk"]["table"].as_str() == Some("lwvm") && value["disk"]["header"].is_string() {
            return Layout::from_lwvm(value);
        }
        serde_json::from_value(value.clone()).map_err(|e| Error::new(Code::Format, format!("unreadable layout: {e}")))
    }

    /// The layout of an LwVM disk, from the header the install system
    /// hands over and the partitions its kernel made of it
    /// (`install_direct.inspect_lwvm`): those on the disk itself
    /// (`kernel`), and those whose chunks are scattered, on the kernel's
    /// view disk (`view`, OrchardLinux/linux#333). The kernel says where a
    /// partition lies, the header what it is; one that lies elsewhere than
    /// [`lwvm::place`] says for its entry stops the install. A scattered
    /// entry an install system without the view lists is not offered.
    fn from_lwvm(value: &Value) -> Result<Layout> {
        let bad = |what: &str| Error::new(Code::Format, format!("unreadable LwVM layout: {what}"));
        let disk = &value["disk"];
        let text = |key: &str| disk[key].as_str().map(str::to_owned).ok_or_else(|| bad(key));
        let number = |key: &str| disk[key].as_u64().ok_or_else(|| bad(key));
        let hex = text("header")?;
        if hex.len() != lwvm::HEADER_BYTES * 2 || !hex.is_ascii() {
            return Err(bad("header"));
        }
        let header: Vec<u8> = (0..lwvm::HEADER_BYTES)
            .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| bad("header")))
            .collect::<Result<_>>()?;
        let (sector, media) = (number("sector")?, number("bytes")?);
        if sector == 0 {
            return Err(bad("sector"));
        }
        let snapshot = lwvm::parse(&header, &header, Some(media)).map_err(|e| Error::new(Code::Format, format!("the LwVM header: {e}")))?;
        let mut partitions = Vec::new();
        let mut listed = Vec::new();
        for (key, scattered) in [("kernel", false), ("view", true)] {
            listed.extend(value[key].as_array().map(Vec::as_slice).unwrap_or_default().iter().map(|seen| (scattered, seen)));
        }
        for (scattered, seen) in listed {
            let (Some(index), Some(start), Some(sectors)) = (seen["number"].as_u64(), seen["start"].as_u64(), seen["sectors"].as_u64()) else {
                return Err(bad(if scattered { "view" } else { "kernel" }));
            };
            let Some(entry) = snapshot.partitions.iter().find(|p| p.number as u64 == index) else {
                continue;
            };
            let in_place = lwvm::place(&snapshot, entry.number) == Some(lwvm::Place { scattered, start: start * 512, bytes: sectors * 512 });
            if !in_place {
                return Err(Error::new(Code::Format, format!("partition {index} lies elsewhere than its LwVM entry says")));
            }
            let field = |key: &str| seen[key].as_str().map(str::to_owned);
            partitions.push(Partition {
                number: index,
                start: start * 512 / sector,
                blocks: sectors * 512 / sector,
                name: entry.name.clone(),
                kind: entry.kind.clone(),
                partuuid: entry.partuuid.clone(),
                fs: field("fs"),
                fs_uuid: field("fs_uuid"),
                label: field("label"),
                attributes: entry.attributes,
                scattered,
            });
        }
        partitions.sort_by_key(|p| (p.scattered, p.start));
        let chunk = snapshot.chunk_bytes;
        // A Linux entry whose chunks lie in several runs (iOS grows an entry
        // over whatever chunks are free) is on the kernel's view disk; an
        // install system whose kernel has none lists nothing for it.
        let unusable = snapshot
            .partitions
            .iter()
            .filter(|entry| entry.kind.eq_ignore_ascii_case(LINUX_DATA) && !partitions.iter().any(|p| p.number == entry.number as u64))
            .map(|entry| {
                let size = format!("partition {} \"{}\", {:.1} GB", entry.number, entry.name, entry.bytes as f64 / 1e9);
                if entry.extents.len() > 1 {
                    format!("the device's kernel did not add the Linux {size}, which lies in {} separate pieces on the flash", entry.extents.len())
                } else {
                    format!("the device's kernel did not add the Linux {size}")
                }
            })
            .collect();
        // An iPhone 5 whose Data iOS has shrunk (resize-hfs-n42) but whose
        // table is still the restore's: the new entries go into iOS's own
        // release of Data's tail, in the same header. The device's kernel
        // takes it only where Data's filesystem fits the released size.
        let (header, snapshot) = match lwvm::n42_released(&header) {
            Some(released) => {
                let snapshot = lwvm::parse(&released, &released, Some(media)).map_err(|e| Error::new(Code::Format, format!("the released LwVM header: {e}")))?;
                (released, snapshot)
            }
            None => (header, snapshot),
        };
        let mut free: Vec<Free> = lwvm::free_space(&header, &snapshot).into_iter().map(|(first, count)| Free { start: first * chunk / sector, blocks: count * chunk / sector }).collect();
        free.sort_by_key(|f| f.start);
        Ok(Layout {
            disk: Disk {
                path: text("path")?,
                sector,
                bytes: media,
                table_sha256: text("table_sha256")?,
                table: Some("lwvm".into()),
                entries: Some(snapshot.partitions.len() as u64),
                chunk_bytes: Some(chunk),
                header: Some(header),
            },
            partitions,
            free,
            unusable,
        })
    }

    /// Whether the disk is partitioned with LwVM (32-bit boards): a root
    /// goes into one Linux entry, in one piece or scattered.
    pub fn lwvm(&self) -> bool {
        self.disk.table.as_deref() == Some("lwvm")
    }

    fn replaceable(kind: &str) -> bool {
        let kind = kind.to_ascii_lowercase();
        kind == ROOT_ARM64 || kind == LINUX_DATA
    }

    /// The disk's XBOOTLDR partition. More than one is refused.
    pub fn boot_partition(&self) -> Result<Option<&Partition>> {
        let boots: Vec<&Partition> = self.partitions.iter().filter(|p| p.kind.eq_ignore_ascii_case(XBOOTLDR)).collect();
        match boots.len() {
            0 => Ok(None),
            1 => Ok(Some(boots[0])),
            _ => Err(Error::new(Code::Format, "the disk has more than one XBOOTLDR boot partition")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Free,
    /// Replaces this Linux partition; everything on it is erased.
    Replace(Partition),
}

/// A place a system can go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub kind: Kind,
    pub start: u64,
    pub blocks: u64,
    pub creates_boot: bool,
}

impl Target {
    pub fn bytes(&self, sector: u64) -> u64 {
        self.blocks * sector
    }
}

fn align_up(value: u64, step: u64) -> u64 {
    value.div_ceil(step) * step
}

fn align_down(value: u64, step: u64) -> u64 {
    value / step * step
}

/// Every allowed target, in disk order (`install_layout.options`), for a
/// root partition of at least `floor` bytes ([`root_floor`]).
pub fn targets(layout: &Layout, floor: u64) -> Result<Vec<Target>> {
    let block = layout.disk.sector;
    if block == 0 || !MIB.is_multiple_of(block) {
        return Err(Error::new(Code::Format, "unusual sector size"));
    }
    if layout.lwvm() {
        return Ok(lwvm_targets(layout, floor));
    }
    let boot = layout.boot_partition()?;
    let needed = floor + if boot.is_some() { 0 } else { BOOT_BYTES };
    let align = MIB / block;
    let mut out = Vec::new();
    for free in &layout.free {
        let start = align_up(free.start, align);
        let end = align_down(free.start + free.blocks, align);
        if end > start && (end - start) * block >= needed {
            out.push(Target { kind: Kind::Free, start, blocks: end - start, creates_boot: boot.is_none() });
        }
    }
    for part in &layout.partitions {
        if Layout::replaceable(&part.kind) && part.blocks * block >= needed {
            out.push(Target {
                kind: Kind::Replace(part.clone()),
                start: part.start,
                blocks: part.blocks,
                creates_boot: boot.is_none(),
            });
        }
    }
    out.sort_by_key(|t| t.start);
    Ok(out)
}

/// The targets of an LwVM disk (`install_layout.lwvm_options`): free space
/// a new Linux entry can take, where an entry is left, and the Linux
/// partitions a root fits in, in one piece or scattered. Nothing is
/// aligned: chunks are the unit.
fn lwvm_targets(layout: &Layout, floor: u64) -> Vec<Target> {
    let block = layout.disk.sector;
    let mut out = Vec::new();
    if layout.disk.entries.unwrap_or(8) < 8 {
        for free in &layout.free {
            if free.blocks * block >= floor {
                out.push(Target { kind: Kind::Free, start: free.start, blocks: free.blocks, creates_boot: false });
            }
        }
    }
    for part in &layout.partitions {
        if part.kind.eq_ignore_ascii_case(LINUX_DATA) && part.attributes == 0 && part.blocks * block >= floor {
            out.push(Target { kind: Kind::Replace(part.clone()), start: part.start, blocks: part.blocks, creates_boot: false });
        }
    }
    out.sort_by_key(|t| t.start);
    out
}

/// The plan for an LwVM disk (`install_layout.lwvm_plan`): the root fills
/// the chosen Linux partition, which keeps its place and identity, or a new
/// Linux entry over a free run. No partition is removed. A scattered root
/// is planned where the kernel's view disk shows it (`"scattered": true`);
/// the install system writes it through that disk.
#[allow(clippy::too_many_arguments)]
fn lwvm_plan(
    layout: &Layout,
    target: &Target,
    sizes: Sizes,
    image: Value,
    layer: Value,
    entry: Value,
    firmware: Option<Value>,
    account: Option<Value>,
    uuid: &mut dyn FnMut() -> String,
) -> Result<Value> {
    let block = layout.disk.sector;
    if block == 0 {
        return Err(Error::new(Code::Format, "the LwVM sector size is zero"));
    }
    let floor = sizes.minimum_bytes;
    if matches!(&target.kind, Kind::Replace(part) if !part.kind.eq_ignore_ascii_case(LINUX_DATA) || part.attributes != 0) {
        return Err(Error::new(Code::Format, "on an LwVM disk only an existing, unencrypted Linux partition can be replaced"));
    }
    let entries = layout.disk.entries.unwrap_or(0);
    // The boot partition m1n1 starts the system from: the one that is
    // there, else a new one over the first chunks of the target's free
    // space, or of another free run when a partition is replaced. With a
    // header to add entries to, that is; without one (an install system
    // that hands none over) the boot entry goes to the root's own /boot,
    // where nothing on the device starts it. A header without room for it
    // stops the install: a system m1n1 cannot start is no install.
    let existing = layout.partitions.iter().find(|p| p.kind.eq_ignore_ascii_case(XBOOTLDR) && p.attributes == 0);
    if let Some(part) = existing.filter(|p| p.scattered) {
        return Err(Error::new(Code::Format, format!("the boot partition (LwVM partition {}) lies in pieces, and m1n1 reads a boot partition only in one piece", part.number))
            .hint("delete it in iOS and run again: the installer makes a boot partition in one piece"));
    }
    let chunk_blocks = layout
        .disk
        .chunk_bytes
        .filter(|chunk| chunk.is_multiple_of(block))
        .map(|chunk| chunk / block)
        .filter(|blocks| *blocks > 0);
    let boot_blocks = chunk_blocks.map(|chunk| (LWVM_BOOT_BYTES / block).div_ceil(chunk) * chunk);
    let (mut start, mut blocks) = (target.start, target.blocks);
    let mut next = entries + 1;
    let mut header = layout.disk.header.clone();
    let mut root_split = false;
    // A scattered root lies on the kernel's view disk.
    let mut root_scattered = matches!(&target.kind, Kind::Replace(part) if part.scattered);
    let add = |header: &mut Option<Vec<u8>>, kind: &str, name: &str, partuuid: &str, start: u64, blocks: u64| -> Result<()> {
        let (Some(old), Some(chunk)) = (header.as_ref(), chunk_blocks) else {
            return Err(Error::new(Code::Format, "the install system handed over no LwVM header to add an entry to"));
        };
        let (made, _) = lwvm::allocate(old, old, kind, name, partuuid, start / chunk, blocks / chunk)
            .map_err(|e| Error::new(Code::Format, format!("the new LwVM entry: {e}")))?;
        *header = Some(made);
        Ok(())
    };
    let boot = match (existing, boot_blocks) {
        (Some(part), _) => json!({"create": false, "number": part.number, "start": part.start, "blocks": part.blocks,
                                  "partuuid": part.partuuid, "fs_uuid": part.fs_uuid}),
        (None, Some(wanted))
            if layout.disk.header.is_some()
                && matches!(&target.kind, Kind::Replace(_))
                && entries < 8
                && !layout.free.iter().any(|free| free.blocks >= wanted) =>
        {
            // resize-hfs, or a person in iOS, can hand the installer one
            // Linux entry over all of Linux's space, in one piece or
            // scattered. Keep its leading bytes and identity as root, and
            // plan a new XBOOTLDR entry over whole chunks of it that lie
            // back to back, its last in LwVM order where they do
            // (lwvm::split_linux_tail): m1n1 reads a boot partition only in
            // one piece.
            let Kind::Replace(part) = &target.kind else { unreachable!() };
            let partuuid = uuid();
            let fs_uuid: String = uuid().replace('-', "")[..8].to_ascii_uppercase();
            let old = header.as_ref().expect("the match arm requires an LwVM header");
            let boot_bytes = wanted.checked_mul(block).ok_or_else(|| Error::new(Code::Format, "the LwVM boot size overflows"))?;
            // Inspect collapses the device-checked, identical header pair to this copy.
            // A release's minimum is any byte count (Omarchy A's are whole
            // half gigabytes); the split takes it in whole LwVM blocks.
            let least_root = floor.next_multiple_of(lwvm::HEADER_BYTES as u64);
            let split = lwvm::split_linux_tail(old, old, part.number as usize, &partuuid, boot_bytes, least_root)
                .map_err(|e| Error::new(Code::Format, format!("splitting the existing LwVM Linux entry: {e}")))?;
            let differ = || Error::new(Code::Format, "the split LwVM entries differ from the selected install target");
            let chunk = layout.disk.chunk_bytes.ok_or_else(|| Error::new(Code::Format, "the LwVM chunk size is missing"))?;
            let before = lwvm::parse(old, old, Some(layout.disk.bytes)).map_err(|_| differ())?;
            let after = lwvm::parse(&split.header, &split.header, Some(layout.disk.bytes)).map_err(|_| differ())?;
            let expected_root_blocks = part.blocks.checked_sub(wanted)
                .ok_or_else(|| Error::new(Code::Format, "the LwVM Linux entry is smaller than its boot tail"))?;
            let bytes = |blocks: u64| blocks.checked_mul(block).ok_or_else(differ);
            let expected_boot_number = entries.checked_add(1).ok_or_else(differ)?;
            // Where the kernel shows the source now, and root and boot once the header is written.
            let source_place = lwvm::place(&before, part.number as usize).ok_or_else(differ)?;
            let root_place = lwvm::place(&after, part.number as usize).ok_or_else(differ)?;
            let boot_place = lwvm::place(&after, split.boot.number).ok_or_else(differ)?;
            if split.source.number as u64 != part.number
                || split.source.partuuid != part.partuuid
                || split.source.kind != LINUX_DATA
                || split.source.attributes != 0
                || split.source.bytes != bytes(part.blocks)?
                || source_place != (lwvm::Place { scattered: part.scattered, start: bytes(part.start)?, bytes: bytes(part.blocks)? })
                || split.root.number != split.source.number
                || split.root.partuuid != part.partuuid
                || split.root.kind != LINUX_DATA
                || split.root.attributes != 0
                || split.root.name != split.source.name
                || split.root.begin != split.source.begin
                || split.root.end != split.boot.begin
                || split.root.bytes != bytes(expected_root_blocks)?
                || root_place.bytes != split.root.bytes
                || !root_place.start.is_multiple_of(block)
                || split.boot.number as u64 != expected_boot_number
                || split.boot.partuuid != partuuid
                || split.boot.kind != XBOOTLDR
                || split.boot.attributes != 0
                || split.boot.name != "Boot"
                || split.boot.end != split.source.end
                || split.boot.bytes != boot_bytes
                || boot_place != (lwvm::Place { scattered: false, start: split.tail_first_chunk * chunk, bytes: boot_bytes })
                || split.tail_chunks.checked_mul(chunk) != Some(boot_bytes)
            {
                return Err(differ());
            }
            start = root_place.start / block;
            blocks = expected_root_blocks;
            root_scattered = root_place.scattered;
            let boot_start = boot_place.start / block;
            let boot_number = split.boot.number;
            header = Some(split.header);
            root_split = true;
            json!({"create": true, "number": boot_number, "start": boot_start, "blocks": wanted,
                   "partuuid": partuuid, "fs_uuid": fs_uuid})
        }
        (None, Some(wanted))
            if layout.disk.header.is_some()
                && entries + if matches!(&target.kind, Kind::Free) { 2 } else { 1 } <= 8 =>
        {
            // Another free run that holds the boot partition, the smallest,
            // so that the root keeps the whole target: on an iPhone 5 the
            // released Data tail frees a short run apart from the long one.
            // Only where the virtual space the header has left holds both
            // entries, as the target already counts against it.
            let room = layout.disk.header.as_deref().and_then(|h| lwvm::parse(h, h, None).ok()).map(|s| lwvm::virtual_room(&s).1 / block);
            // The root gives up what the boot partition needs of the virtual
            // space iOS allows (lwvm::virtual_end), down to a usable root.
            let elsewhere = layout
                .free
                .iter()
                .filter(|f| f.start != target.start && f.blocks >= wanted)
                .min_by_key(|f| f.blocks)
                .map(|f| f.start)
                .filter(|_| room.is_some_and(|room| wanted + floor / block <= room));
            if let (Kind::Free, Some(_), Some(room), Some(chunk)) = (&target.kind, elsewhere, room, chunk_blocks) {
                blocks = blocks.min((room - wanted) / chunk * chunk);
            }
            let place = match &target.kind {
                Kind::Free if elsewhere.is_some() => elsewhere,
                Kind::Free if blocks >= wanted + floor / block => {
                    let at = start;
                    start += wanted;
                    blocks -= wanted;
                    Some(at)
                }
                Kind::Free => None,
                Kind::Replace(_) => layout.free.iter().find(|f| f.blocks >= wanted).map(|f| f.start),
            };
            match place {
                Some(at) => {
                    let partuuid = uuid();
                    let fs_uuid: String = uuid().replace('-', "")[..8].to_ascii_uppercase();
                    add(&mut header, XBOOTLDR, "Boot", &partuuid, at, wanted)?;
                    let number = next;
                    next += 1;
                    json!({"create": true, "number": number, "start": at, "blocks": wanted, "partuuid": partuuid, "fs_uuid": fs_uuid})
                }
                None => Value::Null,
            }
        }
        _ => Value::Null,
    };
    if boot.is_null() && layout.disk.header.is_some() {
        return Err(Error::new(Code::Format, "there is no room for the boot partition m1n1 starts the system from beside the root")
            .hint(format!("the free space needs 512 MiB more than the system's {:.1} GB, inside the space iOS's partition header allows; make more room in iOS first", floor as f64 / 1e9)));
    }
    let (number, partuuid, create) = match &target.kind {
        Kind::Free => {
            let partuuid = uuid();
            if layout.disk.header.is_some() {
                add(&mut header, LINUX_DATA, "Linux", &partuuid, start, blocks)?;
            }
            (next, partuuid, true)
        }
        Kind::Replace(part) => (part.number, part.partuuid.clone(), false),
    };
    if blocks * block < floor {
        return Err(Error::new(Code::Format, "the target is too small for a root partition"));
    }
    if ((blocks * block) as f64) < (sizes.image_expanded + sizes.layer_expanded) as f64 * 1.25 {
        return Err(Error::new(Code::Format, "the target is too small for this system"));
    }
    let label: String = entry.get("id").and_then(Value::as_str).unwrap_or("linux").chars().take(16).collect();
    let mut disk = json!({"path": layout.disk.path, "sector": block, "table": "lwvm", "table_sha256": layout.disk.table_sha256});
    let created = create || root_split || boot["create"].as_bool() == Some(true);
    if let (true, Some(header)) = (created, header.filter(|_| layout.disk.header.is_some())) {
        disk["header"] = Value::String(header.iter().map(|b| format!("{b:02x}")).collect());
    }
    let mut root = json!({"number": number, "start": start, "blocks": blocks, "partuuid": partuuid, "create": create,
                          "fs_uuid": uuid(), "fs": "ext4", "label": label});
    if root_split {
        root["split"] = Value::Bool(true);
    }
    if root_scattered {
        root["scattered"] = Value::Bool(true);
    }
    Ok(json!({
        "version": PLAN_VERSION,
        "disk": disk,
        "remove": Value::Null,
        "boot": boot,
        "root": root,
        "image": image,
        "layer": layer,
        "entry": entry,
        "firmware": firmware,
        "account": account,
    }))
}

/// The installer's choice: everything outside iPadOS is Omarchy's, so the
/// one target, or the largest of several, for a root of at least `floor`.
pub fn choose(layout: &Layout, floor: u64) -> Result<Target> {
    targets(layout, floor)?.into_iter().max_by_key(|t| t.blocks).ok_or_else(|| {
        let error = Error::new(Code::NotFound, "there is no room for a system outside iPadOS");
        if layout.unusable.is_empty() {
            return error;
        }
        error.hint(format!(
            "{}. Its install system predates scattered LwVM partitions: update Orchard (orchard update), or give a \
             newer kernel with --kernel, and run again. Keep the partition as it is: iOS takes space that no partition \
             holds back into its Data partition when it restarts",
            layout.unusable.join("; ")
        ))
    })
}

/// The whole disk for the system: the layout as it is once every partition
/// on it is gone (iPadOS's included), and those partitions as the plan's
/// `erase` names them. Only on a GPT disk, and only after the user approved
/// erasing iPadOS: the table itself stays (orchard docs/remove-ios.md), the
/// install system deletes the named partitions from it and checks each
/// against its live table first (docs/install-protocol.md, `erase`).
pub fn whole_disk(layout: &Layout) -> Result<(Layout, Vec<Value>)> {
    if layout.lwvm() {
        return Err(Error::new(Code::Format, "the whole disk is offered on GPT disks only"));
    }
    let erase = layout
        .partitions
        .iter()
        .map(|p| json!({"number": p.number, "partuuid": p.partuuid, "start": p.start, "blocks": p.blocks}))
        .collect();
    let mut ranges: Vec<(u64, u64)> = layout.free.iter().map(|f| (f.start, f.blocks)).chain(layout.partitions.iter().map(|p| (p.start, p.blocks))).collect();
    ranges.sort();
    let mut free: Vec<Free> = Vec::new();
    for (start, blocks) in ranges {
        match free.last_mut() {
            Some(last) if last.start + last.blocks >= start => last.blocks = last.blocks.max(start + blocks - last.start),
            _ => free.push(Free { start, blocks }),
        }
    }
    Ok((Layout { disk: layout.disk.clone(), partitions: Vec::new(), free, unusable: Vec::new() }, erase))
}

/// Sizes of what is written, as the release states them.
#[derive(Debug, Clone, Copy)]
pub struct Sizes {
    pub image_expanded: u64,
    pub layer_expanded: u64,
    /// The least root partition ([`root_floor`] of the release's
    /// `minimum_bytes`).
    pub minimum_bytes: u64,
}

/// The plan the device carries out (`install_layout.plan`, version 2).
/// `image`, `layer`, `entry`, `firmware` and `account` are passed through as
/// the release and the installer make them; `uuid` makes random UUIDs.
#[allow(clippy::too_many_arguments)]
pub fn plan(
    layout: &Layout,
    target: &Target,
    sizes: Sizes,
    image: Value,
    layer: Value,
    entry: Value,
    firmware: Option<Value>,
    account: Option<Value>,
    uuid: &mut dyn FnMut() -> String,
) -> Result<Value> {
    if layout.lwvm() {
        return lwvm_plan(layout, target, sizes, image, layer, entry, firmware, account, uuid);
    }
    let block = layout.disk.sector;
    let align = MIB / block;
    let boot = layout.boot_partition()?;
    let (mut start, end) = (target.start, target.start + target.blocks);
    if matches!(target.kind, Kind::Replace(_)) {
        // A replaced partition's range is reused; new partitions start aligned.
        start = align_up(start, align);
    }
    let boot_plan = match boot {
        Some(b) => json!({"create": false, "partuuid": b.partuuid, "number": b.number}),
        None => {
            let blocks = BOOT_BYTES / block;
            let fs_uuid: String = uuid().replace('-', "")[..8].to_ascii_uppercase();
            let made = json!({"create": true, "start": start, "blocks": blocks, "partuuid": uuid(), "fs_uuid": fs_uuid});
            start += blocks;
            made
        }
    };
    let root_blocks = align_down(end, align).saturating_sub(start);
    if root_blocks * block < sizes.minimum_bytes {
        return Err(Error::new(Code::Format, "the target is too small for a root partition"));
    }
    let needed = (sizes.image_expanded + sizes.layer_expanded) as f64 * 1.25;
    if ((root_blocks * block) as f64) < needed {
        return Err(Error::new(Code::Format, "the target is too small for this system"));
    }
    let remove = match &target.kind {
        Kind::Replace(p) => json!({"number": p.number, "partuuid": p.partuuid, "start": p.start, "blocks": p.blocks}),
        Kind::Free => Value::Null,
    };
    let label: String = entry.get("id").and_then(Value::as_str).unwrap_or("linux").chars().take(16).collect();
    Ok(json!({
        "version": PLAN_VERSION,
        "disk": {"path": layout.disk.path, "sector": block, "table_sha256": layout.disk.table_sha256},
        "remove": remove,
        "boot": boot_plan,
        "root": {"start": start, "blocks": root_blocks, "partuuid": uuid(), "fs_uuid": uuid(), "fs": "ext4", "label": label},
        "image": image,
        "layer": layer,
        "entry": entry,
        "firmware": firmware,
        "account": account,
    }))
}

/// The least boot partition lk2nd looks into: it skips smaller ones unless
/// their name starts with `boot` (lk2nd 23.1, `lk2nd/boot/boot.c:16-47`).
pub const LK2ND_BOOT_MIN_BYTES: u64 = 16 * MIB;

/// The partitions a system takes on a disk whose table stays
/// ([`InstallData`]): the root's and the boot partition's, each the one
/// partition of its GPT name (ASCII case ignored).
pub fn in_place_parts(
    layout: &Layout,
    data: &InstallData,
) -> Result<(Partition, Option<Partition>)> {
    if layout.lwvm() {
        return Err(Error::new(
            Code::Format,
            "partitions that stay are named on GPT disks only",
        ));
    }
    let root = in_place_named(layout, &data.root)?;
    let boot = data
        .boot
        .as_deref()
        .map(|name| in_place_named(layout, name))
        .transpose()?;
    Ok((root, boot))
}

/// The one partition of that GPT name (ASCII case ignored).
fn in_place_named(layout: &Layout, name: &str) -> Result<Partition> {
    let found: Vec<&Partition> = layout
        .partitions
        .iter()
        .filter(|p| p.name.eq_ignore_ascii_case(name))
        .collect();
    match found.as_slice() {
        [one] => Ok((*one).clone()),
        [] => Err(Error::new(
            Code::NotFound,
            format!("the disk has no partition named {name}"),
        )),
        _ => Err(Error::new(
            Code::Format,
            format!("the disk has more than one partition named {name}"),
        )),
    }
}

/// The plan for a system in partitions that stay (`install.toml`): the
/// root and the boot partition named exactly as inspected, with `create`
/// false; the device writes no table (docs/install-protocol.md, Plan,
/// feature `in-place`). The entry carries the board's `loader`.
#[allow(clippy::too_many_arguments)]
pub fn in_place_plan(
    layout: &Layout,
    data: &InstallData,
    sizes: Sizes,
    image: Value,
    layer: Value,
    mut entry: Value,
    firmware: Option<Value>,
    account: Option<Value>,
    uuid: &mut dyn FnMut() -> String,
) -> Result<Value> {
    let (root, boot) = in_place_parts(layout, data)?;
    if let Some(name) = &data.boot_image {
        // By the name the table has: the installed system finds it by that.
        entry["boot_image"]["partition"] = json!(in_place_named(layout, name)?.name);
    }
    let block = layout.disk.sector;
    let bytes = root.blocks * block;
    if bytes < sizes.minimum_bytes {
        return Err(Error::new(
            Code::Format,
            format!(
                "the {} partition ({:.1} GB) is smaller than the {:.1} GB this system needs",
                root.name,
                bytes as f64 / 1e9,
                sizes.minimum_bytes as f64 / 1e9
            ),
        ));
    }
    let needed = (sizes.image_expanded + sizes.layer_expanded) as f64 * 1.25;
    if (bytes as f64) < needed {
        return Err(Error::new(
            Code::Format,
            format!("the {} partition is too small for this system", root.name),
        ));
    }
    let keep = |p: &Partition| {
        json!({"create": false, "number": p.number, "name": p.name, "start": p.start,
               "blocks": p.blocks, "partuuid": p.partuuid})
    };
    let boot_plan = match &boot {
        Some(p) => {
            if data.loader.as_deref() == Some("extlinux")
                && p.blocks * block < LK2ND_BOOT_MIN_BYTES
                && !p.name.to_ascii_lowercase().starts_with("boot")
            {
                return Err(Error::new(
                    Code::Format,
                    format!(
                        "the {} partition is smaller than the 16 MiB lk2nd looks into",
                        p.name
                    ),
                ));
            }
            let mut made = keep(p);
            made["fs"] = json!(data.boot_fs.as_deref().unwrap_or("ext2"));
            made["fs_uuid"] = json!(uuid());
            made
        }
        None => Value::Null,
    };
    let label: String = entry
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("linux")
        .chars()
        .take(16)
        .collect();
    let mut root_plan = keep(&root);
    root_plan["fs_uuid"] = json!(uuid());
    root_plan["fs"] = json!("ext4");
    root_plan["label"] = json!(label);
    if let Some(loader) = &data.loader {
        entry["loader"] = json!(loader);
    }
    Ok(json!({
        "version": PLAN_VERSION,
        "disk": {"path": layout.disk.path, "sector": block, "table_sha256": layout.disk.table_sha256},
        "remove": Value::Null,
        "boot": boot_plan,
        "root": root_plan,
        "image": image,
        "layer": layer,
        "entry": entry,
        "firmware": firmware,
        "account": account,
    }))
}

/// The boot entry of a release (`service.entry_for`).
pub fn entry(name: &str, cmdline: Option<&str>, devicetree: &str) -> Value {
    let mut id = String::new();
    for c in name.to_ascii_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            id.push(c);
        } else if !id.ends_with('-') {
            id.push('-');
        }
    }
    let id = id.trim_matches('-');
    json!({
        "id": if id.is_empty() { "linux" } else { id },
        "title": name,
        "options": format!("{} fbcon=map:9 vt.global_cursor_default=0", cmdline.unwrap_or("rootwait")),
        "devicetree": devicetree,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_split_stops_at_the_first_partition_that_is_not_linux() {
        const APFS: &str = "7c3457ef-0000-11aa-aa11-00306543ecac";
        // Apple TV HD, tvOS 14 and later: Container, then RecoveryOSContainer at the end.
        let tv = [(6, APFS), (7_741_850, APFS)];
        assert_eq!(super::split_run(7_741_849, 7_812_494, &tv), (vec![], 7_741_849));
        // After a split: Linux partitions between the two stay replaceable.
        let split = [(6, APFS), (7_741_850, APFS), (5_000_000, super::XBOOTLDR), (5_200_000, super::ROOT_ARM64)];
        assert_eq!(super::split_run(4_999_999, 7_812_494, &split), (vec![2, 3], 7_741_849));
        // An iPhone or iPad: everything after APFS up to the end.
        assert_eq!(super::split_run(4_999_999, 7_812_494, &split[2..]), (vec![0, 1], 7_812_494));
        assert!(super::is_linux("0FC63DAF-8483-4772-8E79-3D69D8477DE4"));
        assert!(!super::is_linux(APFS));
    }

    use super::*;

    const GIB: u64 = 1 << 30;
    const APFS: &str = "7c3457ef-0000-11aa-aa11-00306543ecac";
    const SECTOR: u64 = 4096;
    const G: u64 = GIB / SECTOR;

    fn part(number: u64, start: u64, blocks: u64, kind: &str) -> Partition {
        Partition { number, start, blocks, name: String::new(), kind: kind.into(), partuuid: format!("p{number}"), fs: None, fs_uuid: None, label: None, attributes: 0, scattered: false }
    }

    fn layout(partitions: Vec<Partition>, free: Vec<Free>) -> Layout {
        Layout { disk: Disk { path: "/dev/nvme0n1".into(), sector: SECTOR, bytes: 128 * GIB, table_sha256: "t".into(), table: None, entries: None, chunk_bytes: None, header: None }, partitions, free, unusable: Vec::new() }
    }

    fn uuids() -> impl FnMut() -> String {
        let mut n = 0;
        move || {
            n += 1;
            format!("0000000{n}-0000-4000-8000-000000000000")
        }
    }

    /// orchard's Python install layout's least root, which its LwVM cases were made with.
    const PY_FLOOR: u64 = 8 * GIB;
    /// The least root of a release that declares nothing.
    const FLOOR: u64 = DEFAULT_MINIMUM_BYTES;

    fn sizes() -> Sizes {
        Sizes { image_expanded: 3_318_181_888, layer_expanded: 26_440_929, minimum_bytes: FLOOR }
    }

    /// iPadOS erased: its container and anything else go, the space joins
    /// the free run after it, and the system gets the whole disk with a new
    /// boot partition at its start.
    #[test]
    fn the_whole_disk_erases_every_partition_and_keeps_the_table() {
        let disk = layout(vec![part(1, 6, 100 * G, APFS), part(2, 100 * G + 6, G, XBOOTLDR), part(3, 101 * G + 6, 10 * G, ROOT_ARM64)], vec![Free { start: 111 * G + 6, blocks: 5 * G }]);
        let (whole, erase) = whole_disk(&disk).unwrap();
        assert!(whole.partitions.is_empty());
        assert_eq!(whole.free, vec![Free { start: 6, blocks: 116 * G }]);
        // Space between partitions that the inspect didn't list stays out.
        let gap = layout(vec![part(1, 6, 100 * G, APFS)], vec![Free { start: 101 * G + 6, blocks: G }]);
        assert_eq!(whole_disk(&gap).unwrap().0.free, vec![Free { start: 6, blocks: 100 * G }, Free { start: 101 * G + 6, blocks: G }]);
        assert_eq!(whole.disk, disk.disk, "the same table, by its checksum");
        assert_eq!(erase.iter().map(|e| e["number"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(erase[0], json!({"number": 1, "partuuid": "p1", "start": 6, "blocks": 100 * G}));
        let target = choose(&whole, FLOOR).unwrap();
        assert!(target.creates_boot && target.kind == Kind::Free);
        let made = plan(&whole, &target, sizes(), json!({}), json!({}), entry("Omarchy A", None, "t8010-j71b"), None, None, &mut uuids()).unwrap();
        assert_eq!(made["boot"]["create"], json!(true));
        assert_eq!(made["boot"]["start"], json!(256), "aligned to 1 MiB");
        assert_eq!(made["remove"], Value::Null);
    }

    #[test]
    fn the_whole_disk_is_for_gpt_disks_only() {
        assert!(whole_disk(&Layout::from_inspect(&lwvm_inspect()).unwrap()).is_err());
    }

    /// LwVM disks against orchard's Python (`install_layout`): its targets
    /// and plans for a disk with free space and for one with a Linux
    /// partition to replace, on its tests' synthetic headers.
    #[test]
    fn lwvm_targets_and_plans_are_pythons() {
        let cases: Value = serde_json::from_str(include_str!("testdata-lwvm-plans.json")).unwrap();
        for name in ["free", "replace"] {
            let case = &cases[name];
            let layout = Layout::from_inspect(&case["layout"]).unwrap();
            assert!(layout.lwvm());
            let found = targets(&layout, PY_FLOOR).unwrap();
            let listed: Vec<Value> = found
                .iter()
                .map(|t| json!({"kind": if t.kind == Kind::Free { "free" } else { "replace" }, "start": t.start, "blocks": t.blocks}))
                .collect();
            assert_eq!(json!(listed), case["options"], "{name}");
            assert!(!found[0].creates_boot);
            let sizes = Sizes { image_expanded: case["image"]["expanded_bytes"].as_u64().unwrap(), layer_expanded: case["layer"]["expanded_bytes"].as_u64().unwrap(), minimum_bytes: PY_FLOOR };
            let made = plan(&layout, &found[0], sizes, case["image"].clone(), case["layer"].clone(), case["entry"].clone(), None, None, &mut uuids()).unwrap();
            assert_eq!(made, case["plan"], "{name}");
        }
    }

    /// What the install system answers for an LwVM disk: the header and
    /// the kernel's partitions (docs/install-protocol.md in orchard).
    fn lwvm_inspect() -> Value {
        let header = include_bytes!("testdata-lwvm-shrunk.bin");
        let snapshot = lwvm::parse(header, header, None).unwrap();
        let kernel: Vec<Value> = snapshot
            .partitions
            .iter()
            .map(|p| json!({"number": p.number, "start": p.extents[0].physical / 512, "sectors": p.bytes / 512, "fs": null, "fs_uuid": null, "label": null}))
            .collect();
        json!({
            "disk": {"path": "/dev/applesftl0", "sector": 4096, "bytes": snapshot.media_bytes, "table": "lwvm", "table_sha256": "t",
                     "chunk_bytes": snapshot.chunk_bytes, "header": header.iter().map(|b| format!("{b:02x}")).collect::<String>()},
            "kernel": kernel,
        })
    }

    #[test]
    fn an_lwvm_disk_gets_a_boot_partition_and_a_root_in_one_new_header() {
        let layout = Layout::from_inspect(&lwvm_inspect()).unwrap();
        assert!(layout.lwvm() && layout.disk.entries == Some(2) && layout.partitions.len() == 2);
        let chunk = layout.disk.chunk_bytes.unwrap() / 4096;
        let target = choose(&layout, PY_FLOOR).unwrap();
        // The free run 601..952 holds 352 chunks; the virtual space iOS allows
        // (eight chunks short of the media) leaves 345 of them.
        assert_eq!((target.kind.clone(), target.start, target.blocks), (Kind::Free, 601 * chunk, 345 * chunk));
        let sizes = Sizes { image_expanded: 1 << 30, layer_expanded: 1 << 20, minimum_bytes: PY_FLOOR };
        let entry = entry("Minimal", None, "s5l8942x-p105");
        let made = plan(&layout, &target, sizes, json!({"bytes": 1}), json!({"path": "/run/orchard/layer"}), entry, None, None, &mut uuids()).unwrap();
        // The boot partition takes the first whole chunks that hold 512 MiB, the root the rest.
        let boot_chunks = (LWVM_BOOT_BYTES / 4096).div_ceil(chunk);
        assert_eq!(made["boot"], json!({"create": true, "number": 3, "start": 601 * chunk, "blocks": boot_chunks * chunk,
                                        "partuuid": "00000001-0000-4000-8000-000000000000", "fs_uuid": "00000002"}));
        assert_eq!((made["root"]["number"].as_u64(), made["root"]["start"].as_u64(), made["root"]["blocks"].as_u64(), made["root"]["create"].as_bool()),
                   (Some(4), Some((601 + boot_chunks) * chunk), Some((345 - boot_chunks) * chunk), Some(true)));
        // The header the device is to write: the old one with exactly these two entries.
        let hex = made["disk"]["header"].as_str().unwrap();
        let header: Vec<u8> = (0..4096).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap()).collect();
        let after = lwvm::parse(&header, &header, None).unwrap();
        assert_eq!(after.partitions.len(), 4);
        assert!(after.partitions.iter().all(|p| p.end <= lwvm::virtual_end(&after)));
        assert_eq!(after.partitions[..2], lwvm::parse(layout.disk.header.as_ref().unwrap(), layout.disk.header.as_ref().unwrap(), None).unwrap().partitions[..]);
        assert_eq!((after.partitions[2].kind.as_str(), after.partitions[2].name.as_str()), (XBOOTLDR, "Boot"));
        assert_eq!((after.partitions[3].kind.as_str(), after.partitions[3].partuuid.as_str()), (LINUX_DATA, made["root"]["partuuid"].as_str().unwrap()));
        assert_eq!(after.partitions[3].extents.len(), 1);
    }

    /// A header whose Linux entry (over all of the free space) has its
    /// first two chunks swapped: logically in order, physically not, as iOS
    /// grows an entry over whatever chunks are free (infirms' iPad mini 1,
    /// linux#333). The inspect lists it on the view disk when `view`, as an
    /// install system does whose kernel maps scattered partitions, else not
    /// at all.
    fn scattered_inspect(view: bool) -> (Value, lwvm::Snapshot, lwvm::Partition) {
        let base = include_bytes!("testdata-lwvm-shrunk.bin");
        let initial = lwvm::parse(base, base, None).unwrap();
        let (first, chunks) = lwvm::free_space(base, &initial)[0];
        let (mut header, linux) = lwvm::allocate_free(base, base, "44444444-5555-4666-8777-888888888888", first, chunks).unwrap();
        let word = |at: u64| 0x800 + at as usize * 2;
        let (a, b) = (word(first), word(first + 1));
        let (x, y) = ([header[a], header[a + 1]], [header[b], header[b + 1]]);
        header[a..a + 2].copy_from_slice(&y);
        header[b..b + 2].copy_from_slice(&x);
        let sum = lwvm::checksum(&header);
        header[0x2c..0x30].copy_from_slice(&sum.to_le_bytes());
        let snapshot = lwvm::parse(&header, &header, None).unwrap();
        assert!(snapshot.partitions[linux.number - 1].extents.len() > 1);
        let kernel: Vec<Value> = snapshot.partitions[..2]
            .iter()
            .map(|p| json!({"number": p.number, "start": p.extents[0].physical / 512, "sectors": p.bytes / 512, "fs": null, "fs_uuid": null, "label": null}))
            .collect();
        let mut inspect = json!({
            "disk": {"path": "/dev/applesftl0", "sector": 4096, "bytes": snapshot.media_bytes, "table": "lwvm", "table_sha256": "t",
                     "chunk_bytes": snapshot.chunk_bytes, "header": header.iter().map(|b| format!("{b:02x}")).collect::<String>()},
            "kernel": kernel,
        });
        if view {
            // The view disk lists it from its second chunk on.
            inspect["view"] = json!([{"number": linux.number, "start": snapshot.chunk_bytes / 512, "sectors": linux.bytes / 512,
                                      "fs": null, "fs_uuid": null, "label": null}]);
        }
        (inspect, snapshot, linux)
    }

    /// An install system that predates scattered LwVM partitions lists none:
    /// with no free space left there is no target, and the error says which
    /// partition it is and to update, not to delete it.
    #[test]
    fn a_scattered_linux_entry_the_install_system_does_not_list_is_named() {
        let (inspect, _, linux) = scattered_inspect(false);
        let layout = Layout::from_inspect(&inspect).unwrap();
        assert_eq!(layout.unusable.len(), 1, "{:?}", layout.unusable);
        let error = choose(&layout, PY_FLOOR).unwrap_err().to_string();
        assert!(error.starts_with("there is no room for a system outside iPadOS"), "{error}");
        assert!(error.contains(&format!("partition {}", linux.number)) && error.contains("separate pieces") && error.contains("predates"), "{error}");
        assert!(!error.contains("delete") && !error.contains("one piece"), "{error}");
        // A layout the kernel reads in full names nothing.
        assert!(Layout::from_inspect(&lwvm_inspect()).unwrap().unusable.is_empty());
    }

    /// The same entry on the view disk is the target: the boot partition
    /// takes its last chunks, which lie back to back, and the root, still
    /// scattered, stays on the view disk where it was, one boot partition
    /// smaller.
    #[test]
    fn a_scattered_linux_entry_is_split_and_its_root_planned_on_the_view_disk() {
        let (inspect, snapshot, linux) = scattered_inspect(true);
        let layout = Layout::from_inspect(&inspect).unwrap();
        assert!(layout.unusable.is_empty() && layout.free.is_empty());
        let target = choose(&layout, PY_FLOOR).unwrap();
        let Kind::Replace(part) = &target.kind else { panic!("{target:?}") };
        assert!(part.scattered && part.number == linux.number as u64);
        let chunk = snapshot.chunk_bytes / 4096;
        let sizes = Sizes { image_expanded: 1 << 30, layer_expanded: 1 << 20, minimum_bytes: PY_FLOOR };
        let made = plan(&layout, &target, sizes, json!({"bytes": 1}), json!({"path": "/run/orchard/layer"}), entry("Minimal", None, "s5l8942x-p105"), None, None, &mut uuids()).unwrap();
        let boot_chunks = LWVM_BOOT_BYTES / snapshot.chunk_bytes;
        let all = linux.bytes / snapshot.chunk_bytes;
        let first = linux.extents[0].physical / snapshot.chunk_bytes;
        assert_eq!(made["root"]["scattered"], json!(true));
        assert_eq!(made["root"]["split"], json!(true));
        assert_eq!(placed(&made["root"]), (Some(linux.number as u64), Some(chunk), Some((all - boot_chunks) * chunk)));
        assert_eq!(placed(&made["boot"]), (Some(linux.number as u64 + 1), Some((first + all - boot_chunks) * chunk), Some(boot_chunks * chunk)));
        assert!(made["boot"].get("scattered").is_none());
        // The view disk's place for it must be the one the header gives.
        let mut moved = inspect.clone();
        moved["view"][0]["start"] = json!(2 * snapshot.chunk_bytes / 512);
        assert!(Layout::from_inspect(&moved).unwrap_err().message.contains("lies elsewhere"));
        // A partition the view disk lists that is in one piece is not on it.
        let mut wrong = lwvm_inspect();
        wrong["view"] = wrong["kernel"].clone();
        wrong["kernel"] = json!([]);
        assert!(Layout::from_inspect(&wrong).unwrap_err().message.contains("lies elsewhere"));
    }

    /// Reinstalling over a scattered root that a boot partition already
    /// sits beside: the root is replaced where the view disk shows it.
    #[test]
    fn a_scattered_root_beside_a_boot_partition_is_replaced_on_the_view_disk() {
        let (inspect, snapshot, linux) = scattered_inspect(true);
        let layout = Layout::from_inspect(&inspect).unwrap();
        let target = choose(&layout, PY_FLOOR).unwrap();
        let sizes = Sizes { image_expanded: 1 << 30, layer_expanded: 1 << 20, minimum_bytes: PY_FLOOR };
        let first = plan(&layout, &target, sizes, json!({"bytes": 1}), json!({"path": "/run/orchard/layer"}), entry("Minimal", None, "s5l8942x-p105"), None, None, &mut uuids()).unwrap();
        // The table as the first install left it, as the next inspect gives it.
        let hex = first["disk"]["header"].as_str().unwrap().to_owned();
        let header: Vec<u8> = (0..4096).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap()).collect();
        let after = lwvm::parse(&header, &header, None).unwrap();
        let shown = |number: usize, view: bool| {
            let place = lwvm::place(&after, number).unwrap();
            assert_eq!(place.scattered, view);
            json!({"number": number, "start": place.start / 512, "sectors": place.bytes / 512, "fs": "ext4", "fs_uuid": null, "label": null})
        };
        let mut again = inspect.clone();
        again["disk"]["header"] = json!(hex);
        again["kernel"] = json!([shown(1, false), shown(2, false), shown(linux.number + 1, false)]);
        again["view"] = json!([shown(linux.number, true)]);
        let layout = Layout::from_inspect(&again).unwrap();
        let target = choose(&layout, PY_FLOOR).unwrap();
        let made = plan(&layout, &target, sizes, json!({"bytes": 1}), json!({"path": "/run/orchard/layer"}), entry("Minimal", None, "s5l8942x-p105"), None, None, &mut uuids()).unwrap();
        assert_eq!(made["boot"]["create"], json!(false));
        assert_eq!(made["root"]["scattered"], json!(true));
        assert!(made["root"].get("split").is_none() && made["disk"].get("header").is_none());
        assert_eq!(placed(&made["root"]), (Some(linux.number as u64), Some(snapshot.chunk_bytes / 4096), first["root"]["blocks"].as_u64()));
    }

    #[test]
    fn a_preallocated_p105_linux_entry_is_split_for_boot_and_root() {
        let base = include_bytes!("testdata-lwvm-shrunk.bin");
        let initial = lwvm::parse(base, base, Some(64_000_000_000)).unwrap();
        let (first, chunks) = lwvm::free_space(base, &initial)[0];
        let linux_id = "44444444-5555-4666-8777-888888888888";
        let (mut allocated, linux) = lwvm::allocate_free(base, base, linux_id, first, chunks).unwrap();
        // Keep P105's partial final root chunk in the end-to-end planner test.
        let end_at = 0x200 + (linux.number - 1) * 0x80 + 40;
        let end = u64::from_le_bytes(allocated[end_at..end_at + 8].try_into().unwrap()) - initial.chunk_bytes / 2;
        allocated[end_at..end_at + 8].copy_from_slice(&end.to_le_bytes());
        let sum = lwvm::checksum(&allocated);
        allocated[0x2c..0x30].copy_from_slice(&sum.to_le_bytes());

        let snapshot = lwvm::parse(&allocated, &allocated, Some(64_000_000_000)).unwrap();
        let kernel: Vec<Value> = snapshot
            .partitions
            .iter()
            .map(|part| json!({"number": part.number, "start": part.extents[0].physical / 512,
                               "sectors": part.bytes / 512, "fs": null, "fs_uuid": null, "label": null}))
            .collect();
        let inspect = json!({
            "disk": {"path": "/dev/applesftl0", "sector": 4096, "bytes": snapshot.media_bytes,
                     "table": "lwvm", "table_sha256": "allocated", "chunk_bytes": snapshot.chunk_bytes,
                     "header": allocated.iter().map(|byte| format!("{byte:02x}")).collect::<String>()},
            "kernel": kernel,
        });
        let mut moved = inspect.clone();
        moved["kernel"][linux.number - 1]["start"] = json!(snapshot.partitions[linux.number - 1].extents[0].physical / 512 + 8);
        assert!(Layout::from_inspect(&moved).unwrap_err().message.contains("lies elsewhere"));
        let layout = Layout::from_inspect(&inspect).unwrap();
        assert!(layout.free.is_empty());
        let target = choose(&layout, PY_FLOOR).unwrap();
        assert!(matches!(&target.kind, Kind::Replace(part) if part.partuuid == linux_id));

        // A release's minimum need not be a whole LwVM block: Minimal
        // Alpine's 1.5 GB, Omarchy A's 6 GB (arm64) and 5 GB (armv7).
        for minimum in [PY_FLOOR, 1_500_000_000, 5_000_000_000, 6_000_000_000] {
            let made = plan(
                &layout,
                &target,
                Sizes { image_expanded: 1 << 30, layer_expanded: 1 << 20, minimum_bytes: minimum },
                json!({"bytes": 1}),
                json!({"path": "/run/orchard/layer"}),
                entry("Minimal", None, "s5l8942x-p105"),
                None,
                None,
                &mut uuids(),
            )
            .unwrap();
            let chunk = snapshot.chunk_bytes / 4096;
            let partial = snapshot.chunk_bytes / 2 / 4096;
            let boot_chunks = LWVM_BOOT_BYTES / snapshot.chunk_bytes;
            assert_eq!(
                made["root"],
                json!({"number": linux.number, "start": first * chunk,
                       "blocks": (chunks - boot_chunks) * chunk - partial, "partuuid": linux_id,
                       "create": false, "split": true,
                       "fs_uuid": "00000003-0000-4000-8000-000000000000", "fs": "ext4", "label": "minimal"})
            );
            assert_eq!(
                made["boot"],
                json!({"create": true, "number": 4, "start": (first + chunks - boot_chunks) * chunk,
                       "blocks": boot_chunks * chunk, "partuuid": "00000001-0000-4000-8000-000000000000",
                       "fs_uuid": "00000002"})
            );
            let hex = made["disk"]["header"].as_str().unwrap();
            let header: Vec<u8> = (0..lwvm::HEADER_BYTES)
                .map(|index| u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).unwrap())
                .collect();
            let after = lwvm::parse(&header, &header, Some(64_000_000_000)).unwrap();
            assert_eq!(after.partitions[..2], initial.partitions[..]);
            assert_eq!(after.partitions[2].partuuid, linux_id);
            assert_eq!(after.partitions[2].bytes, (chunks - boot_chunks) * snapshot.chunk_bytes - snapshot.chunk_bytes / 2);
            assert_eq!((after.partitions[3].kind.as_str(), after.partitions[3].bytes), (XBOOTLDR, LWVM_BOOT_BYTES));
        }
    }

    /// An iPhone 5 (N42, 16 GB, 16 MiB chunks) after the iOS resize step has
    /// cut Data to 4 GiB (256 chunks; made-up identifiers, the phone's
    /// geometry): Data's released tail frees physical chunks 144..179 apart
    /// from the long run 436..952 (517 chunks, 8.08 GiB). The long run cannot
    /// hold a 512 MiB boot partition and an 8 GiB root, so the boot partition
    /// goes to the short run and the root takes the long one.
    /// The layout and the plan for an iPhone 5 header (N42, 16 GB, 16 MiB
    /// chunks; made-up identifiers, the phone's geometry) after the iOS
    /// resize step released Data's tail: Data's last 36 logical chunks lie
    /// before the rest of it, so the release frees physical chunks 144..179
    /// apart from the long run behind Data.
    fn iphone_5(header: &[u8]) -> (Layout, Target, Result<Value>) {
        let snapshot = lwvm::parse(header, header, Some(16_000_000_000)).unwrap();
        let kernel: Vec<Value> = snapshot
            .partitions
            .iter()
            .map(|p| json!({"number": p.number, "start": p.extents[0].physical / 512, "sectors": p.bytes / 512, "fs": null, "fs_uuid": null, "label": null}))
            .collect();
        let inspect = json!({
            "disk": {"path": "/dev/applesftl0", "sector": 4096, "bytes": 16_000_000_000u64, "table": "lwvm", "table_sha256": "t",
                     "chunk_bytes": snapshot.chunk_bytes, "header": header.iter().map(|b| format!("{b:02x}")).collect::<String>()},
            "kernel": kernel,
        });
        let layout = Layout::from_inspect(&inspect).unwrap();
        let target = choose(&layout, PY_FLOOR).unwrap();
        let sizes = Sizes { image_expanded: 3 << 30, layer_expanded: 1 << 20, minimum_bytes: PY_FLOOR };
        let made = plan(&layout, &target, sizes, json!({"bytes": 1}), json!({"path": "/run/orchard/layer"}), entry("Minimal", None, "s5l8950x-n42"), None, None, &mut uuids());
        (layout, target, made)
    }

    const N42_CHUNK: u64 = (16 << 20) / 4096;

    /// The new header of `made`: the old entries as they were, then the boot
    /// partition and the root, each in one piece.
    fn check_n42_header(made: &Value, before: &[u8]) {
        let hex = made["disk"]["header"].as_str().unwrap();
        let after: Vec<u8> = (0..4096).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap()).collect();
        let snapshot = lwvm::parse(&after, &after, Some(16_000_000_000)).unwrap();
        // iOS rejects a header with a partition past its limit and then
        // waits for its root device (2026-11-30).
        assert!(snapshot.partitions.iter().all(|p| p.end <= lwvm::virtual_end(&snapshot)));
        let parts = snapshot.partitions;
        assert_eq!(parts[..2], lwvm::parse(before, before, None).unwrap().partitions[..]);
        assert_eq!((parts[2].kind.as_str(), parts[2].extents.len(), parts[3].kind.as_str(), parts[3].extents.len()), (XBOOTLDR, 1, LINUX_DATA, 1));
    }

    fn placed(part: &Value) -> (Option<u64>, Option<u64>, Option<u64>) {
        (part["number"].as_u64(), part["start"].as_u64(), part["blocks"].as_u64())
    }

    /// Data cut to 1.5 GiB (96 chunks), the default dual boot: the boot
    /// partition takes the short run, and the root the long run 276..952
    /// up to the virtual space iOS allows (674 of its 677 chunks) rather
    /// than what is left of it after the boot
    /// partition.
    #[test]
    fn an_iphone_5_root_keeps_the_whole_long_run() {
        let header = include_bytes!("testdata-lwvm-n42-mode-a.bin");
        let (layout, target, made) = iphone_5(header);
        let c = N42_CHUNK;
        assert_eq!(layout.free, vec![Free { start: 144 * c, blocks: 36 * c }, Free { start: 276 * c, blocks: 677 * c }]);
        assert_eq!((target.start, target.blocks), (276 * c, 677 * c));
        let made = made.unwrap();
        assert_eq!(placed(&made["boot"]), (Some(3), Some(144 * c), Some(32 * c)));
        assert_eq!(placed(&made["root"]), (Some(4), Some(276 * c), Some(674 * c)));
        check_n42_header(&made, header);
    }

    /// Data cut to 4 GiB (256 chunks): the long run 436..952 (517 chunks,
    /// 8.08 GiB) holds the root but not the boot partition too, which goes
    /// to the short run; the root keeps 514 chunks, what the virtual space
    /// iOS allows holds beside the boot partition.
    #[test]
    fn an_iphone_5_gets_its_boot_partition_in_the_released_data_tail() {
        let header = include_bytes!("testdata-lwvm-n42-released.bin");
        let (layout, target, made) = iphone_5(header);
        let c = N42_CHUNK;
        assert_eq!(layout.free, vec![Free { start: 144 * c, blocks: 36 * c }, Free { start: 436 * c, blocks: 517 * c }]);
        assert_eq!((target.kind.clone(), target.start, target.blocks), (Kind::Free, 436 * c, 517 * c));
        let made = made.unwrap();
        assert_eq!(placed(&made["boot"]), (Some(3), Some(144 * c), Some(32 * c)));
        assert_eq!(placed(&made["root"]), (Some(4), Some(436 * c), Some(514 * c)));
        check_n42_header(&made, header);
    }

    /// As above, with Data's virtual range 10 chunks further on: the
    /// virtual space left (545 chunks) holds the root over the long run but
    /// not the boot partition beside it. Without a boot partition m1n1 has
    /// nothing to start, so the install stops before anything is written,
    /// rather than leave a header that cannot be made or a system that
    /// cannot be started.
    #[test]
    fn an_iphone_5_install_stops_where_the_virtual_space_leaves_no_boot_partition() {
        let (layout, target, made) = iphone_5(include_bytes!("testdata-lwvm-n42-crowded.bin"));
        let c = N42_CHUNK;
        assert_eq!(layout.free, vec![Free { start: 144 * c, blocks: 36 * c }, Free { start: 436 * c, blocks: 517 * c }]);
        assert_eq!(target.blocks, 517 * c);
        let error = made.unwrap_err();
        assert!(error.to_string().contains("no room for the boot partition"), "{error}");
    }

    #[test]
    fn an_lwvm_partition_the_kernel_shows_elsewhere_stops_the_install() {
        let mut inspect = lwvm_inspect();
        inspect["kernel"][1]["start"] = json!(8);
        assert!(Layout::from_inspect(&inspect).unwrap_err().message.contains("lies elsewhere"));
    }

    #[test]
    fn an_encrypted_or_foreign_lwvm_partition_is_no_target() {
        let cases: Value = serde_json::from_str(include_str!("testdata-lwvm-plans.json")).unwrap();
        let mut layout = Layout::from_inspect(&cases["replace"]["layout"]).unwrap();
        for part in &mut layout.partitions {
            part.attributes = 0x1000_0000_0000;
        }
        assert!(targets(&layout, PY_FLOOR).unwrap().is_empty());
        // All eight entries taken: free space cannot get one.
        let mut full = Layout::from_inspect(&cases["free"]["layout"]).unwrap();
        full.disk.entries = Some(8);
        assert!(targets(&full, PY_FLOOR).unwrap().is_empty());
    }

    fn make(l: &Layout, t: &Target) -> Result<Value> {
        let e = entry("Omarchy A", None, "t8010-j71b");
        plan(l, t, sizes(), json!({"bytes": 1}), json!({"path": "/run/orchard/layer"}), e, None, None, &mut uuids())
    }

    #[test]
    fn fresh_split_installs_into_the_free_space_and_makes_boot() {
        let l = layout(vec![part(1, 6, 96 * G, APFS)], vec![Free { start: 96 * G + 6, blocks: 32 * G - 6 }]);
        let t = choose(&l, FLOOR).unwrap();
        assert_eq!(t.kind, Kind::Free);
        let p = make(&l, &t).unwrap();
        assert_eq!(p["boot"]["create"], true);
        assert_eq!(p["boot"]["fs_uuid"], "00000001");
        assert_eq!(p["remove"], Value::Null);
        assert_eq!(p["root"]["label"], "omarchy-a");
        assert_eq!(p["root"]["start"].as_u64().unwrap() % (MIB / SECTOR), 0, "aligned");
    }

    /// A disk whose APFS container was deleted by hand: an empty table is
    /// free from its first usable block to its last, and the system takes
    /// all of it.
    #[test]
    fn a_disk_without_apples_container_is_installed_from_its_first_block() {
        let l = layout(vec![], vec![Free { start: 6, blocks: 128 * G - 12 }]);
        let t = choose(&l, FLOOR).unwrap();
        let align = MIB / SECTOR;
        assert_eq!((&t.kind, t.start, t.creates_boot), (&Kind::Free, align, true));
        assert_eq!(t.start + t.blocks, (128 * G - 6) / align * align);
        let p = make(&l, &t).unwrap();
        assert_eq!((&p["remove"], &p["boot"]["create"], &p["boot"]["start"]), (&Value::Null, &json!(true), &json!(align)));
        assert_eq!(p["root"]["start"].as_u64().unwrap() + p["root"]["blocks"].as_u64().unwrap(), t.start + t.blocks);
    }

    /// The container deleted after an install beside it: ours are still
    /// there, and whichever target is taken keeps the one boot partition.
    #[test]
    fn a_disk_with_only_our_partitions_keeps_its_boot_partition() {
        let l = layout(
            vec![part(2, 64 * G + 6, G, XBOOTLDR), part(3, 65 * G + 6, 63 * G - 12, ROOT_ARM64)],
            vec![Free { start: 6, blocks: 64 * G }],
        );
        let all = targets(&l, FLOOR).unwrap();
        assert_eq!(all.len(), 2);
        assert!(all.iter().all(|t| !t.creates_boot));
        for t in &all {
            assert_eq!(make(&l, t).unwrap()["boot"], json!({"create": false, "partuuid": "p2", "number": 2}));
        }
        assert_eq!(choose(&l, FLOOR).unwrap().kind, Kind::Free);
    }

    #[test]
    fn reinstall_replaces_the_root_and_reuses_boot() {
        let l = layout(
            vec![part(1, 6, 64 * G, APFS), part(2, 64 * G + 6, G, XBOOTLDR), part(3, 65 * G + 6, 63 * G - 6, ROOT_ARM64)],
            vec![],
        );
        let t = choose(&l, FLOOR).unwrap();
        assert!(matches!(&t.kind, Kind::Replace(p) if p.number == 3));
        let p = make(&l, &t).unwrap();
        assert_eq!(p["boot"], json!({"create": false, "partuuid": "p2", "number": 2}));
        assert_eq!(p["remove"]["number"], 3);
    }

    #[test]
    fn apfs_and_other_partitions_are_never_targets() {
        let l = layout(vec![part(1, 6, 128 * G, APFS)], vec![]);
        assert!(choose(&l, FLOOR).unwrap_err().to_string().contains("no room"));
    }

    #[test]
    fn two_boot_partitions_are_refused() {
        let l = layout(vec![part(1, 6, G, XBOOTLDR), part(2, G + 6, G, XBOOTLDR)], vec![Free { start: 2 * G + 6, blocks: 20 * G }]);
        assert!(targets(&l, FLOOR).is_err());
    }

    #[test]
    fn a_target_too_small_for_the_system_is_refused() {
        let l = layout(vec![part(1, 6, 100 * G, APFS)], vec![Free { start: 100 * G + 6, blocks: 10 * G }]);
        let t = choose(&l, FLOOR).unwrap();
        let big = Sizes { image_expanded: 8 * GIB, layer_expanded: 0, minimum_bytes: FLOOR };
        let e = entry("Omarchy A", None, "x");
        let err = plan(&l, &t, big, json!({}), json!({}), e, None, None, &mut uuids()).unwrap_err();
        assert!(err.to_string().contains("too small"));
    }

    /// A 16 GB iPad that iPadOS gave 8 GB: Omarchy A's release needs a 6 GB
    /// root; a release that declares nothing, 10 GB with the boot partition.
    #[test]
    fn the_release_minimum_decides_what_fits() {
        let l = layout(vec![part(1, 6, 8 * G, APFS)], vec![Free { start: 8 * G + 6, blocks: 8_000_000_000 / SECTOR }]);
        assert!(choose(&l, FLOOR).unwrap_err().to_string().contains("no room"));
        let t = choose(&l, root_floor(Some(6_000_000_000))).unwrap();
        let sizes = Sizes { minimum_bytes: 6_000_000_000, ..sizes() };
        let e = entry("Omarchy A", None, "t8010-j71b");
        let p = plan(&l, &t, sizes, json!({}), json!({}), e, None, None, &mut uuids()).unwrap();
        // A new boot partition is 512 MiB; the root takes the rest.
        assert_eq!(p["boot"]["blocks"].as_u64().unwrap() * SECTOR, 512 * MIB);
        assert!(p["root"]["blocks"].as_u64().unwrap() * SECTOR > 7_400_000_000);
        // Less than the minimum is refused, whatever the system unpacks to.
        let tight = Sizes { minimum_bytes: 7_600_000_000, ..sizes };
        let e = entry("Omarchy A", None, "t8010-j71b");
        assert!(plan(&l, &t, tight, json!({}), json!({}), e, None, None, &mut uuids()).unwrap_err().to_string().contains("too small"));
        // Nothing declared: 10 GB in all.
        assert_eq!(root_floor(None) + BOOT_BYTES, 10_000_000_000);
    }

    #[test]
    fn entry_ids_are_slugs() {
        assert_eq!(entry("Omarchy A", None, "d")["id"], "omarchy-a");
        assert_eq!(entry("!!!", Some("quiet"), "d")["options"], "quiet fbcon=map:9 vt.global_cursor_default=0");
        assert_eq!(entry("!!!", None, "d")["id"], "linux");
    }

    /// The Galaxy S5's eMMC as it reads it (512-byte sectors): Samsung's
    /// firmware partitions, boot with lk2nd, cache and userdata.
    fn galaxy() -> Layout {
        const BASIC: &str = "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7";
        let mut parts = vec![
            part(1, 8192, 131072, BASIC),
            part(15, 2_000_000, 26624, BASIC),
            part(24, 7_000_000, 409_600, BASIC),
            part(26, 7_500_000, 24_727_520, BASIC),
        ];
        for (p, name) in parts
            .iter_mut()
            .zip(["apnhlos", "boot", "CACHE", "userdata"])
        {
            p.name = name.into();
        }
        Layout {
            disk: Disk {
                path: "/dev/mmcblk0".into(),
                sector: 512,
                bytes: 15_758_000_128,
                table_sha256: "t".into(),
                table: None,
                entries: None,
                chunk_bytes: None,
                header: None,
            },
            partitions: parts,
            free: Vec::new(),
            unusable: Vec::new(),
        }
    }

    fn klte() -> InstallData {
        InstallData {
            schema: 1,
            root: "userdata".into(),
            boot: Some("cache".into()),
            boot_fs: Some("ext2".into()),
            loader: Some("extlinux".into()),
            boot_image: None,
            source: "test".into(),
        }
    }

    fn in_place(layout: &Layout, data: &InstallData, minimum_bytes: u64) -> Result<Value> {
        let mut n = 0;
        let mut uuid = || {
            n += 1;
            format!("00000000-0000-4000-8000-{n:012}")
        };
        let sizes = Sizes {
            image_expanded: 3_000_000_000,
            layer_expanded: 300_000_000,
            minimum_bytes,
        };
        let entry = entry(
            "Omarchy A",
            Some("rootwait"),
            "qcom-msm8974pro-samsung-klte.dtb",
        );
        in_place_plan(
            layout,
            data,
            sizes,
            json!({}),
            json!({}),
            entry,
            None,
            None,
            &mut uuid,
        )
    }

    #[test]
    fn a_system_in_partitions_that_stay_names_them_as_inspected() {
        let layout = galaxy();
        let plan = in_place(&layout, &klte(), 8_000_000_000).unwrap();
        assert_eq!(plan["remove"], Value::Null);
        assert_eq!(
            plan["root"],
            json!({"create": false, "number": 26, "name": "userdata", "start": 7_500_000,
                   "blocks": 24_727_520, "partuuid": "p26", "fs_uuid": "00000000-0000-4000-8000-000000000002",
                   "fs": "ext4", "label": "omarchy-a"})
        );
        // The name as the table has it, whatever case the board data uses.
        assert_eq!(
            plan["boot"],
            json!({"create": false, "number": 24, "name": "CACHE", "start": 7_000_000,
                   "blocks": 409_600, "partuuid": "p24", "fs": "ext2",
                   "fs_uuid": "00000000-0000-4000-8000-000000000001"})
        );
        assert_eq!(plan["entry"]["loader"], "extlinux");
        assert_eq!(plan["disk"]["sector"], 512);
        assert!(plan.get("erase").is_none());
        // U-Boot's phone: the entry names the partition its kernel goes into.
        let uboot = InstallData {
            boot: None,
            boot_fs: None,
            loader: Some("u-boot".into()),
            boot_image: Some("cache".into()),
            ..klte()
        };
        let plan = in_place(&layout, &uboot, 8_000_000_000).unwrap();
        assert_eq!(plan["boot"], Value::Null);
        assert_eq!(plan["entry"]["loader"], "u-boot");
        assert_eq!(plan["entry"]["boot_image"], json!({"partition": "CACHE"}));
        // Without a boot partition the boot files stay in the root.
        let bare = InstallData {
            boot: None,
            boot_fs: None,
            loader: None,
            ..klte()
        };
        let plan = in_place(&layout, &bare, 8_000_000_000).unwrap();
        assert_eq!(plan["boot"], Value::Null);
        assert!(plan["entry"].get("loader").is_none());
    }

    #[test]
    fn partitions_that_stay_must_be_there_once_large_enough() {
        let layout = galaxy();
        // 12.7 GB of userdata is less than a 13 GB minimum.
        let error = in_place(&layout, &klte(), 13_000_000_000).unwrap_err();
        assert!(error.message.contains("smaller than"), "{}", error.message);
        let missing = InstallData {
            root: "data".into(),
            ..klte()
        };
        assert_eq!(
            in_place(&layout, &missing, 1).unwrap_err().code,
            Code::NotFound
        );
        let mut twice = galaxy();
        twice.partitions[0].name = "userdata".into();
        assert_eq!(in_place(&twice, &klte(), 1).unwrap_err().code, Code::Format);
        // lk2nd looks into no partition under 16 MiB but one named boot*.
        let mut small = galaxy();
        small.partitions[2].blocks = 30_000;
        let error = in_place(&small, &klte(), 1).unwrap_err();
        assert!(error.message.contains("16 MiB"), "{}", error.message);
        let mut lwvm = galaxy();
        lwvm.disk.table = Some("lwvm".into());
        assert!(in_place(&lwvm, &klte(), 1).is_err());
    }
}
