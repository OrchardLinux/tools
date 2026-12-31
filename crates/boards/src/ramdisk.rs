//! Experimental, not offered to users: Apple's own update ramdisk and
//! restore kernel, started through the patched iBSS route in place of m1n1.
//!
//! The question it answers is whether Apple's restore environment (its
//! kernel, the Secure Enclave firmware it starts and the APFS code it
//! carries) can run on our route, so that the data volume can be resized
//! without a jailbroken iOS. The ramdisk's own restore daemon waits for a
//! computer to drive a restore and changes nothing on its own.
//!
//! Every file comes from the board's firmware (the IPSW its boot recipe
//! names), from its update identity, and is wrapped with the route's
//! manifest as the patched iBoot takes any manifest. A real restore sends
//! the same components in the same order (idevicerestore).
use crate::catalog::{Board, Ipsw};
use crate::data::apfs::Container;
use crate::data::firmware::Firmware;
use orchard_cache::store::{Key, Store};
use orchard_cache::{Code, Context, Error, Result};
use orchard_formats::{codesign, decmpfs, hfs_edit, img4, trustcache};
use sha2::{Digest, Sha256};

/// The Apple program in the update ramdisk whose place a probe takes:
/// PurpleReverseProxy, which launchd starts only when the computer connects
/// to the ramdisk's port 1082 over USB. Taking its place leaves the file
/// system's structure as it is: the probe is written over its compressed
/// data ([`with_probe`]), and launchd hands the probe the connection instead.
pub const PROBE_IN_PLACE_OF: &str = "usr/libexec/PurpleReverseProxy";
/// The port launchd listens on for it (its `ctrl` socket).
pub const PROBE_PORT: u16 = 1082;

/// The ramdisk is the largest; real ones are about 180 MiB.
const MAX_COMPONENT: u64 = 512 << 20;

/// The update identity's components the boot takes, by their manifest name,
/// with the IMG4 type iBoot expects for each.
const COMPONENTS: [(&str, &[u8; 4]); 4] = [
    ("RestoreDeviceTree", b"rdtr"),
    ("RestoreRamDisk", b"rdsk"),
    ("RestoreTrustCache", b"rtsc"),
    ("RestoreKernelCache", b"rkrn"),
];

/// What the patched iBoot is sent, in this order: the device tree
/// (`devicetree`), the ramdisk (`ramdisk`), the ramdisk's trust cache
/// (`firmware`) and the kernel (`bootx`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RamdiskBoot {
    pub devicetree: Vec<u8>,
    pub ramdisk: Vec<u8>,
    pub trustcache: Vec<u8>,
    pub kernelcache: Vec<u8>,
    /// The firmware iBoot loads for the kernel in a restore (such as the
    /// AOP's and SmartIO's), each under its own type, by component name.
    pub firmware: Vec<(String, Vec<u8>)>,
}

/// The components as Apple ships them (IM4P), from the cache where they
/// were fetched before, else from `ipsw` (only the members read).
pub fn fetch(store: &Store, board: &Board, ipsw: &Ipsw) -> Result<Vec<Vec<u8>>> {
    fetch_from(store, board, &ipsw.sha256, || Firmware::open_ipsw(ipsw), &mut |_, _| {})
}

/// The same from another firmware, by URL (such as an older iOS's restore
/// ramdisk and kernel, while the patched iBoot stays the board's).
pub fn fetch_url(store: &Store, board: &Board, url: &str) -> Result<Vec<Vec<u8>>> {
    fetch_url_heard(store, board, url, &mut |_, _| {})
}

/// As [`fetch_url`]; `heard` gets the bytes in so far and all there are to
/// download, from 0 on. Nothing where everything is on this computer.
pub fn fetch_url_heard(store: &Store, board: &Board, url: &str, heard: &mut dyn FnMut(u64, u64)) -> Result<Vec<Vec<u8>>> {
    fetch_from(store, board, url, || Firmware::open(url), heard)
}

/// As [`fetch_url_heard`], for as long as `go` says it is still needed: a
/// fetch ahead that another choice replaced ends within a moment
/// (`orchard_cache::http::stopped` knows its error). The components that
/// were whole by then stay in the store; the one under way is read again.
pub fn fetch_url_while(store: &Store, board: &Board, url: &str, heard: &mut dyn FnMut(u64, u64), go: &orchard_cache::http::Go) -> Result<Vec<Vec<u8>>> {
    orchard_cache::http::while_needed(go.clone(), || fetch_url_heard(store, board, url, heard))
}

/// The lines of a download: its size, then each quarter that is in.
pub fn download_lines<'a>(what: String, say: &'a dyn Fn(&str)) -> impl FnMut(u64, u64) + 'a {
    let mut quarter = None;
    move |done, total| {
        let mb = |bytes: u64| (bytes + 500_000) / 1_000_000;
        let now = (done * 4).checked_div(total).unwrap_or(4);
        match quarter {
            None => say(&format!("Downloading {what} ({} MB), kept on this computer for the next time", mb(total))),
            Some(before) if now > before => say(&format!("Downloaded {} of {} MB", mb(done), mb(total))),
            _ => return,
        }
        quarter = Some(now);
    }
}

fn fetch_from(
    store: &Store,
    board: &Board,
    origin: &str,
    open: impl FnOnce() -> Result<Firmware>,
    heard: &mut dyn FnMut(u64, u64),
) -> Result<Vec<Vec<u8>>> {
    let (mut done, mut total) = (0, 0);
    let mut open = Some(open);
    let mut firmware: Option<Firmware> = None;
    let mut paths = None;
    let mut out = Vec::new();
    for (name, _) in COMPONENTS {
        // The manifest is read only when something is not cached yet; the
        // cache key names the component, whose path the manifest gives.
        let key = Key::Origin(format!(
            "ipsw {origin}, update {name}, board {:x}:{:x}",
            board.chip, board.board
        ));
        if let Some(bytes) = store.get(&key)? {
            out.push(bytes);
            continue;
        }
        if firmware.is_none() {
            let opened = (open.take().expect("opened once"))()?;
            let identity = opened
                .manifest()
                .update_identity_for(board.chip, board.board)
                .map_err(Error::from)
                .context(origin)?;
            // What is still missing from here on.
            let missing = COMPONENTS.iter().skip_while(|(known, _)| *known != name);
            total = missing.filter_map(|(name, _)| identity.components.get(*name)).filter_map(|path| opened.member_size(path).ok()).sum();
            heard(0, total);
            paths = Some(identity.components.clone());
            firmware = Some(opened);
        }
        let path = paths
            .as_ref()
            .and_then(|p| p.get(name))
            .ok_or_else(|| {
                Error::new(
                    Code::NotFound,
                    format!("the firmware's update identity has no {name}"),
                )
            })?
            .clone();
        let bytes = firmware
            .as_mut()
            .expect("opened above")
            .member_heard(&path, MAX_COMPONENT, &mut |more| {
                done += more;
                heard(done.min(total), total);
            })
            .context(&path)?;
        store.put(&key, &bytes)?;
        out.push(bytes);
    }
    // Then the firmware iBoot loads for the kernel in a restore, under
    // one cache entry with their names (the list is the manifest's).
    let key = Key::Origin(format!("ipsw {origin}, update firmware iBoot loads, board {:x}:{:x}", board.chip, board.board));
    let packed = match store.get(&key)? {
        Some(packed) => packed,
        None => {
            let mut opened = match firmware {
                Some(opened) => opened,
                None => (open.take().expect("opened once"))()?,
            };
            let identity = opened.manifest().update_identity_for(board.chip, board.board).map_err(Error::from).context(origin)?.clone();
            let mut packed = Vec::new();
            for name in identity.loaded_by_iboot.iter().filter(|name| COMPONENTS.iter().all(|(known, _)| known != name)) {
                let Some(path) = identity.components.get(name) else { continue };
                let bytes = opened.member(path, MAX_COMPONENT).context(path)?;
                packed.extend((name.len() as u32).to_le_bytes());
                packed.extend(name.as_bytes());
                packed.extend((bytes.len() as u32).to_le_bytes());
                packed.extend(bytes);
            }
            store.put(&key, &packed)?;
            packed
        }
    };
    out.push(packed);
    Ok(out)
}

/// The firmware files of [`fetch`]'s last entry, by component name.
fn unpack(packed: &[u8]) -> Result<Vec<(String, Vec<u8>)>> {
    let bad = || Error::new(Code::Format, "the cached firmware list is cut short");
    let mut out = Vec::new();
    let mut rest = packed;
    let take = |rest: &mut &[u8]| -> Result<Vec<u8>> {
        let len = u32::from_le_bytes(rest.get(..4).ok_or_else(bad)?.try_into().unwrap()) as usize;
        let bytes = rest.get(4..4 + len).ok_or_else(bad)?.to_vec();
        *rest = &rest[4 + len..];
        Ok(bytes)
    };
    while !rest.is_empty() {
        let name = String::from_utf8(take(&mut rest)?).map_err(|_| bad())?;
        out.push((name, take(&mut rest)?));
    }
    Ok(out)
}

/// Wraps the fetched components with `im4m`, under the types iBoot
/// expects. Apple ships the device tree and kernel LZFSE-compressed, which
/// the IM4P records in a field of its own: the device tree goes
/// decompressed (as the route sends its own), the kernel as Apple's IM4P
/// with that field, under the restore kernel's type. With a `probe` (a
/// signed arm64 Mach-O), the ramdisk carries it in place of
/// [`PROBE_IN_PLACE_OF`] and its trust cache lists it. The trust cache goes
/// with `trust_im4m` where `im4m` names none
/// ([`crate::boot_firmware::trust_cache_manifest`]).
pub fn wrap(fetched: &[Vec<u8>], im4m: &[u8], trust_im4m: Option<&[u8]>, probe: Option<&Program>) -> Result<RamdiskBoot> {
    let (devicetree, ramdisk, trustcache, kernelcache, loaded) = match fetched {
        [d, r, t, k] => (d, r, t, k, Vec::new()),
        [d, r, t, k, packed] => (d, r, t, k, unpack(packed)?),
        _ => return Err(Error::new(Code::InvalidInput, "expected four restore components")),
    };
    let plain = |name: &str, bytes: &[u8]| -> Result<Vec<u8>> {
        img4::decode(bytes, None, MAX_COMPONENT as usize).map_err(Error::from).context(name.to_owned())
    };
    let trust_im4m = trust_im4m.filter(|_| !img4::names(im4m, COMPONENTS[2].1)).unwrap_or(im4m);
    let disk = disk(ramdisk, probe)?;
    let mut trusted = plain(COMPONENTS[2].0, trustcache)?;
    if let Some(program) = probe {
        let mut hashes = vec![cdhash(program.binary)?];
        for other in program.trusted {
            hashes.push(cdhash(other)?);
        }
        trusted = trustcache::with(&trusted, &hashes).map_err(Error::from).context("RestoreTrustCache")?;
    }

    let wrap = |(name, kind): (&str, &[u8; 4]), payload: &[u8]| -> Result<Vec<u8>> {
        img4::wrap(kind, payload, im4m).map_err(Error::from).context(name)
    };
    // As the IPSW's own container types each (`siof`, `aopf`, …).
    let firmware = loaded
        .iter()
        .map(|(name, im4p)| {
            let kind = orchard_formats::im4p::kind(im4p).map_err(Error::from).context(name.clone())?;
            Ok((name.clone(), img4::wrap(&kind, &plain(name, im4p)?, im4m).map_err(Error::from).context(name.clone())?))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(RamdiskBoot {
        firmware,
        devicetree: wrap(COMPONENTS[0], &plain(COMPONENTS[0].0, devicetree)?)?,
        ramdisk: wrap(COMPONENTS[1], &disk)?,
        trustcache: img4::wrap(COMPONENTS[2].1, &trusted, trust_im4m).map_err(Error::from).context(COMPONENTS[2].0)?,
        // As Apple ships it, LZFSE with its compression field, typed as a
        // restore kernel. A complzss kernel is first copied into iBoot's
        // heap, which a kernel this size overflows (an iBoot panic at
        // bootx on the J71b, 2026-12-03).
        kernelcache: img4::wrap_im4p(kernelcache, b"rkrn", im4m).map_err(Error::from).context("RestoreKernelCache")?,
    })
}

/// The ramdisk alone, raw (its file system), with the `probe` in it: what
/// a loader that hands the kernel its ramdisk itself takes, such as Pongo.
/// No manifest goes with it, and no trust cache: that boot's kernel patcher
/// has the kernel trust every program.
pub fn raw(fetched: &[Vec<u8>], probe: Option<&Program>) -> Result<Vec<u8>> {
    let [_, ramdisk, _, _, ..] = fetched else {
        return Err(Error::new(Code::InvalidInput, "expected four restore components"));
    };
    disk(ramdisk, probe)
}

fn disk(ramdisk: &[u8], probe: Option<&Program>) -> Result<Vec<u8>> {
    let disk = img4::decode(ramdisk, None, MAX_COMPONENT as usize).map_err(Error::from).context(COMPONENTS[1].0.to_owned())?;
    match probe {
        Some(program) => {
            let with = |binary: &[u8]| with_probe(&disk, &[binary, b"ORCHARD-TOKEN=", program.token.as_bytes()].concat());
            match program.whole.filter(|_| hfs_edit::is_volume(&disk)) {
                Some(whole) => with(whole).or_else(|_| with(program.binary)),
                None => with(program.binary),
            }
        }
        None => Ok(disk),
    }
}

/// The program the ramdisk carries (ramdisk/orchard-ramdisk) and the token
/// the installer proves to it, written after the program in the same file
/// (outside its signature), where the program reads it.
pub struct Program<'a> {
    pub binary: &'a [u8],
    /// 64 hex digits.
    pub token: &'a str,
    /// Further signed programs the trust cache lists, to be put into the
    /// running ramdisk later (such as a shell).
    pub trusted: &'a [Vec<u8>],
    /// The program that needs nothing put beside it later, for a ramdisk
    /// that has room for it: an HFS+ one (iOS 12 to 15), whose root takes
    /// no files once it runs. It is one of `trusted`.
    pub whole: Option<&'a [u8]>,
}

/// The SHA-256 CDHash of a signed Mach-O, as a trust cache lists it.
pub fn cdhash(macho: &[u8]) -> Result<[u8; 20]> {
    let directory = codesign::code_directory(macho).map_err(Error::from).context("the probe")?;
    Ok(Sha256::digest(directory)[..20].try_into().unwrap())
}

/// The raw ramdisk with `probe` as the contents of [`PROBE_IN_PLACE_OF`],
/// read back before it is returned. The ramdisk is an APFS container from
/// iOS 16 on and an HFS+ volume before; in both the program stays a file
/// zlib-compressed into its resource fork, and nothing of the file system's
/// structure changes.
pub fn with_probe(raw: &[u8], probe: &[u8]) -> Result<Vec<u8>> {
    match hfs_edit::is_volume(raw) {
        true => with_probe_hfs(raw, probe),
        false => with_probe_apfs(raw, probe),
    }
}

/// In an HFS+ volume (iOS 12 to 15): the program compressed into the
/// file's resource fork, at its own length. Where that takes more blocks
/// than the fork has (an older ramdisk's PurpleReverseProxy is smaller than
/// the program), the fork is given free blocks of the volume, which has
/// many; the image keeps its size.
fn with_probe_hfs(raw: &[u8], probe: &[u8]) -> Result<Vec<u8>> {
    let mut disk = raw.to_vec();
    hfs_edit::replace(&mut disk, PROBE_IN_PLACE_OF, probe).map_err(|refusal| match refusal {
        hfs_edit::Refusal::Format(e) => Error::from(e).context(PROBE_IN_PLACE_OF).context("the ramdisk"),
        hfs_edit::Refusal::TooLarge { needs, has, free } => Error::new(
            Code::TooLarge,
            format!("the probe takes {needs} bytes in the ramdisk; the fork it goes into has {has}, and the volume's {free} free bytes have no run of blocks for the rest"),
        ),
    })?;
    let back = orchard_formats::hfs::Volume::open(&disk[..], 0).and_then(|mut volume| volume.read(PROBE_IN_PLACE_OF)).map_err(Error::from).context(PROBE_IN_PLACE_OF)?;
    if back != probe {
        return Err(Error::new(Code::Format, "does not read back as the probe").context(PROBE_IN_PLACE_OF));
    }
    Ok(disk)
}

/// In an APFS container (iOS 16 on): `probe` written over the compressed
/// data of [`PROBE_IN_PLACE_OF`], in the same zlib resource fork layout,
/// the program padded with zeros to the size its header records, in the
/// fork's own blocks.
fn with_probe_apfs(raw: &[u8], probe: &[u8]) -> Result<Vec<u8>> {
    let mut disk = raw.to_vec();
    let fork = {
        let mut container = Container::open(&mut disk).context("the ramdisk")?;
        let mut volume = container.volume(0)?;
        volume.fork_runs(PROBE_IN_PLACE_OF)?
    };
    let context = |message: &str| Error::new(Code::Format, message.to_owned()).context(PROBE_IN_PLACE_OF);
    if fork.header.codec != decmpfs::Codec::Zlib {
        return Err(context("is not zlib-compressed, which is the one form written here"));
    }
    if probe.len() as u64 > fork.header.size {
        return Err(Error::new(
            Code::TooLarge,
            format!("the probe is {} bytes; the program it replaces is {}", probe.len(), fork.header.size),
        ));
    }
    let read = |disk: &[u8]| -> Vec<u8> {
        fork.runs.iter().flat_map(|&(at, len)| disk[at as usize..(at + len) as usize].to_vec()).collect()
    };
    let old = read(&disk);
    let mut padded = probe.to_vec();
    padded.resize(fork.header.size as usize, 0);
    let map = decmpfs::fork_map(&old).map_err(Error::from)?;
    // Exactly the fork's size: the decompressor wants the map at its end.
    let new = decmpfs::zlib_fork(&padded, map, Some(fork.size as usize)).ok_or_else(|| {
        let takes = decmpfs::zlib_fork(&padded, map, None).map_or(0, |f| f.len());
        Error::new(Code::TooLarge, format!("the compressed probe takes {takes} bytes; the fork it goes into has {}", fork.size))
    })?;
    let mut written = 0;
    for &(at, len) in &fork.runs {
        disk[at as usize..(at + len) as usize].copy_from_slice(&new[written..written + len as usize]);
        written += len as usize;
    }
    let back = Container::open(&mut disk)?.volume(0)?.read(PROBE_IN_PLACE_OF, fork.header.size)?;
    if back != padded {
        return Err(context("does not read back as the probe"));
    }
    Ok(disk)
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_formats::der::{self, IA5_STRING, OCTET_STRING, SEQUENCE};

    #[test]
    fn a_download_says_its_size_and_each_quarter() {
        let said = std::cell::RefCell::new(Vec::new());
        let say = |line: &str| said.borrow_mut().push(line.to_owned());
        let mut heard = super::download_lines("Apple's restore system".into(), &say);
        for done in [0, 10, 49, 50, 60, 100, 199, 200] {
            heard(done * 1_000_000, 200_000_000);
        }
        drop(heard);
        assert_eq!(
            said.into_inner(),
            ["Downloading Apple's restore system (200 MB), kept on this computer for the next time", "Downloaded 50 of 200 MB", "Downloaded 100 of 200 MB", "Downloaded 199 of 200 MB", "Downloaded 200 of 200 MB"]
        );
    }

    fn im4p(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut body = der::write(IA5_STRING, b"IM4P");
        body.extend(der::write(IA5_STRING, kind));
        body.extend(der::write(IA5_STRING, b"test"));
        body.extend(der::write(OCTET_STRING, payload));
        der::write(SEQUENCE, &body)
    }

    /// By hand, with ORCHARD_RAMDISK_CHECK_BOARD (a board name) and
    /// ORCHARD_RAMDISK_CHECK_PROGRAM (the signed program): fetches that
    /// board's real restore components and puts the program in, as a boot
    /// would, without a device.
    #[test]
    fn a_boards_real_components_take_the_program() {
        let (Some(board), Some(program)) = (std::env::var_os("ORCHARD_RAMDISK_CHECK_BOARD"), std::env::var_os("ORCHARD_RAMDISK_CHECK_PROGRAM")) else {
            return;
        };
        let store = Store::open(None).unwrap();
        let data = crate::data::board_data::resolve(None, &store).unwrap().dir;
        let catalog = crate::catalog::Catalog::open(&data).unwrap();
        let board = catalog.board(board.to_str().unwrap()).unwrap();
        let plan = crate::boot_firmware::Plan::new(&catalog, &board, Some("iboot")).unwrap();
        eprintln!("firmware: {}", plan.firmware().url);
        // With ORCHARD_RAMDISK_CHECK_DUMP (a folder): the named members
        // (ORCHARD_RAMDISK_CHECK_MEMBERS, comma-separated) as they are.
        if let Some(dir) = std::env::var_os("ORCHARD_RAMDISK_CHECK_DUMP") {
            let mut firmware = match std::env::var("ORCHARD_RAMDISK_CHECK_IPSW") {
                Ok(url) => Firmware::open(&url).unwrap(),
                Err(_) => Firmware::open_ipsw(plan.firmware()).unwrap(),
            };
            for member in std::env::var("ORCHARD_RAMDISK_CHECK_MEMBERS").unwrap_or_default().split(',').filter(|m| !m.is_empty()) {
                let bytes = firmware.member(member, MAX_COMPONENT).unwrap();
                std::fs::write(std::path::Path::new(&dir).join(member.replace('/', "_")), bytes).unwrap();
            }
            return;
        }
        // With ORCHARD_RAMDISK_CHECK_IPSW (a URL): that firmware's components.
        let fetched = match std::env::var("ORCHARD_RAMDISK_CHECK_IPSW") {
            Ok(url) => fetch_url(&store, &board, &url).unwrap(),
            Err(_) => fetch(&store, &board, plan.firmware()).unwrap(),
        };
        let binary = std::fs::read(program).unwrap();
        let im4m = der::write(SEQUENCE, &der::write(IA5_STRING, b"IM4M"));
        // As incompressible as a real token.
        let token = "3f9a1c7e5b2d8046e1a9c3f7052b6d84a7e0c19f3b5d2684f0a1c3e5972b4d68".to_owned();
        // With ORCHARD_RAMDISK_CHECK_WRITE (a folder): the raw ramdisk as
        // Apple's and with the program, and the plain trust cache, to look
        // at with other tools.
        if let Some(dir) = std::env::var_os("ORCHARD_RAMDISK_CHECK_WRITE") {
            let dir = std::path::Path::new(&dir);
            std::fs::write(dir.join("ramdisk.raw"), raw(&fetched, None).unwrap()).unwrap();
            std::fs::write(dir.join("trustcache.raw"), img4::decode(&fetched[2], None, MAX_COMPONENT as usize).unwrap()).unwrap();
            match raw(&fetched, Some(&Program { binary: &binary, token: &token, trusted: &[], whole: None })) {
                Ok(disk) => std::fs::write(dir.join("ramdisk-with-program.raw"), disk).unwrap(),
                Err(e) => eprintln!("the program does not go in: {e:?}"),
            }
        }
        // An HFS+ ramdisk (before iOS 16): what the program takes there.
        let plain = raw(&fetched, None).unwrap();
        if hfs_edit::is_volume(&plain) {
            let file = [&binary[..], b"ORCHARD-TOKEN=", token.as_bytes()].concat();
            let was = orchard_formats::hfs::Volume::open(&plain[..], 0).unwrap().file_size(PROBE_IN_PLACE_OF).unwrap();
            eprintln!("HFS+ ramdisk: {PROBE_IN_PLACE_OF} was {was} bytes, the program with its token is {}: {:?}", file.len(), hfs_edit::replace(&mut plain.clone(), PROBE_IN_PLACE_OF, &file));
        }
        let boot = wrap(&fetched, &im4m, None, Some(&Program { binary: &binary, token: &token, trusted: &[], whole: None })).unwrap();
        eprintln!("device tree {} bytes, ramdisk {}, trust cache {}, kernel {}", boot.devicetree.len(), boot.ramdisk.len(), boot.trustcache.len(), boot.kernelcache.len());
        for (name, image) in &boot.firmware {
            eprintln!("iBoot loads {name}: {} bytes, type {}", image.len(), String::from_utf8_lossy(&orchard_formats::im4p::kind(&fetched_kind(&fetched, name)).unwrap()));
        }
    }

    fn fetched_kind(fetched: &[Vec<u8>], name: &str) -> Vec<u8> {
        unpack(&fetched[4]).unwrap().into_iter().find(|(n, _)| n == name).unwrap().1
    }

    #[test]
    fn an_hfs_ramdisk_takes_the_probe_too() {
        use orchard_formats::hfs::{Entry, Kind, Meta};
        let meta = Meta { mode: 0o755, ..Meta::default() };
        let entry = |path: &str, kind| Entry { path: path.into(), meta, kind };
        let entries = [
            entry("/", Kind::Folder),
            entry("/usr", Kind::Folder),
            entry("/usr/libexec", Kind::Folder),
            entry("/usr/libexec/PurpleReverseProxy", Kind::File(vec![1; 5000])),
        ];
        let options = orchard_formats::hfs_write::Options { name: "Ramdisk".into(), block_size: 4096, created: 1, modified: 2, finder: [0; 32], min_size: 0, slack: 64 << 10 };
        let disk = orchard_formats::hfs_write::write(&entries, &options).unwrap();
        // Longer than the program it replaces: free blocks of the volume hold the rest.
        let probe: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
        let with = with_probe(&disk, &probe).unwrap();
        assert_eq!(with.len(), disk.len());
        assert_eq!(orchard_formats::hfs::Volume::open(&with[..], 0).unwrap().read(PROBE_IN_PLACE_OF).unwrap(), probe);
        // The same through the ramdisk as it is fetched.
        let fetched = vec![im4p(b"dtre", b"tree"), im4p(b"rdsk", &disk), im4p(b"rtsc", b"trust"), im4p(b"krnl", b"kernel")];
        let program = Program { binary: &probe, token: "ab", trusted: &[], whole: None };
        let file = orchard_formats::hfs::Volume::open(&raw(&fetched, Some(&program)).unwrap()[..], 0).unwrap().read(PROBE_IN_PLACE_OF).unwrap();
        assert_eq!(file, [&probe[..], b"ORCHARD-TOKEN=ab"].concat());
        // An HFS+ ramdisk takes the whole program where one is given, and
        // the small one where the whole has no room.
        let whole: Vec<u8> = (0..30_000u32).map(|i| (i % 241) as u8).collect();
        let program = Program { binary: &probe, token: "ab", trusted: &[], whole: Some(&whole) };
        let file = orchard_formats::hfs::Volume::open(&raw(&fetched, Some(&program)).unwrap()[..], 0).unwrap().read(PROBE_IN_PLACE_OF).unwrap();
        assert_eq!(file, [&whole[..], b"ORCHARD-TOKEN=ab"].concat());
        let large = vec![7; 1 << 20];
        let program = Program { binary: &probe, token: "ab", trusted: &[], whole: Some(&large) };
        let file = orchard_formats::hfs::Volume::open(&raw(&fetched, Some(&program)).unwrap()[..], 0).unwrap().read(PROBE_IN_PLACE_OF).unwrap();
        assert_eq!(file, [&probe[..], b"ORCHARD-TOKEN=ab"].concat());
        // More than the volume has free.
        assert_eq!(with_probe(&disk, &vec![7; 1 << 20]).unwrap_err().code, Code::TooLarge);
        // Neither file system.
        assert!(with_probe(&[0; 8192], &probe).is_err());
    }

    #[test]
    fn each_component_goes_under_the_type_iboot_expects() {
        let im4m = der::write(SEQUENCE, &der::write(IA5_STRING, b"IM4M"));
        // A thin arm64 Mach-O header, compressed as Apple's kernels are.
        let mut macho = 0xfeed_facfu32.to_le_bytes().to_vec();
        macho.extend(0x0100_000cu32.to_le_bytes());
        macho.resize(32, 0);
        let kernel = orchard_formats::lzss::compress(&macho).unwrap();
        let fetched = vec![
            im4p(b"dtre", b"tree"),
            im4p(b"rdsk", b"disk"),
            im4p(b"rtsc", b"trust"),
            im4p(b"krnl", &kernel),
        ];
        let boot = wrap(&fetched, &im4m, None, None).unwrap();
        for (image, kind, payload) in [
            (&boot.devicetree, b"rdtr", &b"tree"[..]),
            (&boot.ramdisk, b"rdsk", b"disk"),
            (&boot.trustcache, b"rtsc", b"trust"),
        ] {
            assert_eq!(image, &img4::wrap(kind, payload, &im4m).unwrap());
        }
        assert_eq!(boot.kernelcache, img4::wrap_im4p(&fetched[3], b"rkrn", &im4m).unwrap());
        // Another manifest is for the trust cache alone, and only where the
        // board's own names none.
        let manifest = |kind: &[u8]| der::write(SEQUENCE, &[der::write(IA5_STRING, b"IM4M"), der::write(IA5_STRING, kind)].concat());
        let other = manifest(b"rtsc");
        let lent = wrap(&fetched, &im4m, Some(&other), None).unwrap();
        assert_eq!(lent.trustcache, img4::wrap(b"rtsc", b"trust", &other).unwrap());
        assert_eq!((lent.devicetree, lent.ramdisk, lent.kernelcache), (boot.devicetree, boot.ramdisk, boot.kernelcache));
        let own = wrap(&fetched, &other, Some(&im4m), None).unwrap();
        assert_eq!(own.trustcache, lent.trustcache);
        assert!(wrap(&fetched[..3], &im4m, None, None).is_err());
        // For a loader that hands the kernel its ramdisk itself: the ramdisk alone, unwrapped.
        assert_eq!(raw(&fetched, None).unwrap(), b"disk");
        assert!(raw(&fetched[..3], None).is_err());
    }
}





