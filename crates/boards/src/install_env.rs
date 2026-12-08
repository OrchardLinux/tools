//! The install environment: the one image Pongo starts so the host can
//! install a system over USB. m1n1, with the platform layer's kernel, the
//! board's device tree and an initramfs: the layer's initrd plus an add-on
//! with the release's install tools and what belongs to this one device.
//!
//! Everything the device runs comes from the release: the kernel, initrd and
//! device tree from the platform layer, and the install hook (`run`), its
//! DHCP configuration and the static programs from `install-tools.tar.gz`.
//! The add-on only adds the device's ECID. The host talks to the device over
//! the install environment's raw USB channel, so it needs no keys.
//! Mirrors orchard's `install_direct.py` (`layer_boot_files`, `add_on`,
//! `payload`).
use crate::pack::{self, Linux};
use orchard_cache::{Code, Context, Error, Result};
use orchard_formats::cpio::{self, Node};
use orchard_formats::tar;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::Read;

/// The kernel command line of the install environment.
pub const BOOT_ARGS: &str = "fbcon=map:9 vt.global_cursor_default=0";

/// What `install-tools.tar.gz` must hold, and the mode each gets on the
/// device (orchard's `install_direct.add_on`: the start script and DHCP
/// setup, PROGRAMS, the USB RECEIVER and what it runs to FINISH an install).
/// The graphical installer installs only over the receiver, so it and its
/// finishing files are required here (orchard's Python falls back to its
/// checkout's copies; this has none).
const TOOLS: [(&str, u32); 9] = [
    ("run", 0o644),
    ("udhcpd.conf", 0o644),
    ("orchard-write", 0o755),
    ("dropbear", 0o755),
    ("resize2fs", 0o755),
    ("tune2fs", 0o755),
    ("orchard-install-usb", 0o755),
    ("install_device.py", 0o644),
    ("boot-entries", 0o644),
];

/// Unpacked archives larger than this are refused. Layers are about 26 MB.
const MAX_UNPACKED: u64 = 512 << 20;

/// The files the install environment boots, out of the platform layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootFiles {
    pub kernel: Vec<u8>,
    pub initrd: Vec<u8>,
    pub tree: Vec<u8>,
}

/// The P105-specific add-on and the two security-sensitive members copied
/// into it. A retained recovery route checks these exact bytes before boot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct P105ResizeAddOn {
    pub archive: Vec<u8>,
    pub storage_fence: Vec<u8>,
    pub authorized_keys: Vec<u8>,
}

/// What the add-on carries for this one device.
#[derive(Debug, Clone, Copy)]
pub struct Device {
    pub ecid: u64,
    /// The install goes into a disk file on this computer: the add-on
    /// carries `orchard-disk-usb` and `install/disk`, which tell the install
    /// system to attach that disk over USB and install onto it.
    pub disk_file: bool,
}

/// The architecture of the install system. The 32-bit recovery archive
/// carries one extra guard that prevents its USB gadget from exposing the
/// device's storage before the installer has fenced it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Architecture {
    Arm,
    Arm64,
}

fn gunzip(gz: &[u8], what: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(gz)
        .take(MAX_UNPACKED + 1)
        .read_to_end(&mut out)
        .map_err(|e| Error::new(Code::Format, format!("{what} is not a gzip file: {e}")))?;
    if out.len() as u64 > MAX_UNPACKED {
        return Err(Error::new(Code::Format, format!("{what} unpacks to more than {} MB", MAX_UNPACKED >> 20)));
    }
    Ok(out)
}

/// The kernel, initrd and the board's device tree from a platform layer
/// (`platform-*.tar.gz`): `usr/lib/modules/RELEASE/{vmlinuz,initrd,dtb/DTB}`.
pub fn boot_files(layer: &[u8], devicetree: &str) -> Result<BootFiles> {
    let tar = gunzip(layer, "the platform layer")?;
    let archive = tar::read(&tar).context("the platform layer")?;
    let (mut kernel, mut initrd, mut tree) = (None, None, None);
    for file in &archive.files {
        let name = file.path.trim_start_matches("./");
        let parts: Vec<&str> = name.split('/').collect();
        if parts.len() < 5 || parts[..3] != ["usr", "lib", "modules"] {
            continue;
        }
        if name.ends_with("/vmlinuz") {
            kernel = Some(file.data.to_vec());
        } else if name.ends_with("/initrd") {
            initrd = Some(file.data.to_vec());
        } else if name.ends_with(&format!("/dtb/{devicetree}")) {
            tree = Some(file.data.to_vec());
        }
    }
    let missing: Vec<&str> = [("kernel", kernel.is_none()), ("initrd", initrd.is_none()), (devicetree, tree.is_none())]
        .into_iter()
        .filter_map(|(n, m)| m.then_some(n))
        .collect();
    if !missing.is_empty() {
        return Err(Error::new(Code::NotFound, format!("the platform layer lacks {}", missing.join(", "))));
    }
    Ok(BootFiles { kernel: kernel.unwrap(), initrd: initrd.unwrap(), tree: tree.unwrap() })
}

/// The add-on initramfs: the install tools under `/install`, with this
/// device's ECID beside them. ARM recovery also requires `storage-fence`.
pub fn add_on(install_tools: &[u8], device: &Device, architecture: Architecture) -> Result<Vec<u8>> {
    add_on_with_key(install_tools, device, architecture, None)
}

/// The P105 Linux resize recovery add-on. Its transaction public key is the
/// only additional file; the private key remains in the host's private state.
pub fn p105_resize_add_on(
    install_tools: &[u8],
    device: &Device,
    authorized_key: &str,
) -> Result<Vec<u8>> {
    Ok(p105_resize_add_on_evidence(install_tools, device, authorized_key)?.archive)
}

/// Verifies the complete ARM recovery tools archive and returns the exact
/// storage guard it would place in a P105 add-on. This public-only gate lets
/// a caller authenticate the release before it creates transaction keys.
pub fn p105_resize_storage_fence(install_tools: &[u8]) -> Result<Vec<u8>> {
    let built = build_add_on_with_key(
        install_tools,
        &Device { ecid: 0, disk_file: false },
        Architecture::Arm,
        None,
    )?;
    Ok(built.storage_fence.expect("ARM add-ons always carry the checked storage fence"))
}

/// Source record inside the distribution-pinned ARMv7 install-tools archive.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Armv7PlatformSource {
    pub schema: u32,
    pub orchard_revision: String,
    pub m1n1: LoaderSource,
    pub layers: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoaderSource {
    pub revision: String,
    pub key: String,
    pub sha256: String,
}

/// Authenticate the public archive's inventory and read its host-only build
/// record. Ordinary installs do not require or install this record.
pub fn p105_resize_tools(install_tools: &[u8]) -> Result<(Vec<u8>, Armv7PlatformSource)> {
    let tar = gunzip(install_tools, "install-tools.tar.gz")?;
    let archive = tar::read(&tar).context("install-tools.tar.gz")?;
    let mut records = archive.files.iter()
        .filter(|f| f.path.trim_start_matches("./") == "armv7-platform-source.json");
    let record = records.next().ok_or_else(|| Error::new(Code::NotFound, "missing ARMv7 platform source record"))?;
    if records.next().is_some() || record.data.len() > 64 << 10 {
        return Err(Error::new(Code::Format, "ambiguous or oversized ARMv7 platform source record"));
    }
    let source = serde_json::from_slice(record.data)
        .map_err(|e| Error::new(Code::Format, format!("invalid ARMv7 platform source record: {e}")))?;
    let built = add_on_from_archive(&archive, &Device { ecid: 0, disk_file: false }, Architecture::Arm, None)?;
    Ok((built.storage_fence.expect("ARM add-ons carry the storage fence"), source))
}

/// Builds the P105 resize add-on and returns the exact guarded members beside
/// it. Receipt checks therefore use bytes from the same archive parse as the
/// packed add-on.
pub fn p105_resize_add_on_evidence(
    install_tools: &[u8],
    device: &Device,
    authorized_key: &str,
) -> Result<P105ResizeAddOn> {
    if device.disk_file {
        return Err(Error::new(
            Code::InvalidInput,
            "P105 resize recovery cannot target a host disk file",
        ));
    }
    let authorized_keys = recovery_authorized_key(authorized_key)?.to_vec();
    let built = build_add_on_with_key(
        install_tools,
        device,
        Architecture::Arm,
        Some(&authorized_keys),
    )?;
    Ok(P105ResizeAddOn {
        archive: built.archive,
        storage_fence: built.storage_fence.expect("ARM add-ons always carry the checked storage fence"),
        authorized_keys,
    })
}

fn add_on_with_key(
    install_tools: &[u8],
    device: &Device,
    architecture: Architecture,
    authorized_key: Option<&[u8]>,
) -> Result<Vec<u8>> {
    Ok(build_add_on_with_key(install_tools, device, architecture, authorized_key)?.archive)
}

struct BuiltAddOn {
    archive: Vec<u8>,
    storage_fence: Option<Vec<u8>>,
}

fn build_add_on_with_key(
    install_tools: &[u8],
    device: &Device,
    architecture: Architecture,
    authorized_key: Option<&[u8]>,
) -> Result<BuiltAddOn> {
    let tar = gunzip(install_tools, "install-tools.tar.gz")?;
    let archive = tar::read(&tar).context("install-tools.tar.gz")?;
    add_on_from_archive(&archive, device, architecture, authorized_key)
}

fn add_on_from_archive(
    archive: &tar::Archive<'_>,
    device: &Device,
    architecture: Architecture,
    authorized_key: Option<&[u8]>,
) -> Result<BuiltAddOn> {
    let find = |name: &str| archive.files.iter().find(|f| f.path.trim_start_matches("./") == name).map(|f| f.data);
    if find("run").is_none() {
        return Err(Error::new(
            Code::NotFound,
            "this release predates the graphical installer: its install tools have no install hook",
        ));
    }
    let mut paths = Vec::new();
    for (name, mode) in TOOLS {
        let data = find(name).ok_or_else(|| {
            let what = if name == "orchard-install-usb" { " (the USB receiver the graphical installer installs through)" } else { "" };
            Error::new(Code::NotFound, format!("install-tools.tar.gz lacks {name}{what}"))
        })?;
        paths.push((format!("install/{name}"), mode, data));
    }
    let storage_fence = if architecture == Architecture::Arm {
        let data = find("storage-fence")
            .ok_or_else(|| Error::new(Code::NotFound, "install-tools.tar.gz lacks storage-fence (the 32-bit recovery storage guard)"))?;
        paths.push(("install/storage-fence".into(), 0o755, data));
        Some(data.to_vec())
    } else {
        None
    };
    if device.disk_file {
        let data = find("orchard-disk-usb").ok_or_else(|| {
            Error::new(Code::NotFound, "install-tools.tar.gz lacks orchard-disk-usb (the device side of an install into a disk file)")
        })?;
        paths.push(("install/orchard-disk-usb".into(), 0o755, data));
    }
    let ecid = format!("{:x}\n", device.ecid);
    // Dropbear looks root up. Every Orchard boot keeps SSH and serial for
    // debugging. The install system starts in the background with a generated
    // host key; ordinary install add-ons carry no authorized key.
    let mut nodes = vec![
        Node::Directory { path: "install", mode: 0o755 },
        Node::Directory { path: "root", mode: 0o700 },
        Node::Directory { path: "etc", mode: 0o755 },
        Node::File { path: "etc/passwd", mode: 0o644, data: b"root:x:0:0:root:/root:/bin/sh\n" },
    ];
    nodes.extend(paths.iter().map(|(p, mode, data)| Node::File { path: p, mode: *mode, data }));
    nodes.push(Node::File { path: "install/ecid", mode: 0o644, data: ecid.as_bytes() });
    if let Some(key) = authorized_key {
        nodes.push(Node::File {
            path: "install/authorized_keys",
            mode: 0o600,
            data: key,
        });
    }
    if device.disk_file {
        nodes.push(Node::File { path: "install/disk", mode: 0o644, data: b"usb\n" });
    }
    Ok(BuiltAddOn { archive: cpio::write_nodes(&nodes)?, storage_fence })
}

fn recovery_authorized_key(key: &str) -> Result<&[u8]> {
    let Some(line) = key.strip_suffix('\n') else {
        return Err(Error::new(
            Code::Format,
            "the recovery SSH public key is not newline-terminated",
        ));
    };
    let Some(data) = line.strip_prefix("ssh-ed25519 ") else {
        return Err(Error::new(
            Code::Format,
            "the recovery SSH public key is not ed25519",
        ));
    };
    if data.len() != 68
        || !data
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+/".contains(&byte))
    {
        return Err(Error::new(
            Code::Format,
            "the recovery SSH public key has an invalid ed25519 blob",
        ));
    }
    Ok(key.as_bytes())
}

/// The add-on that starts a system from a disk file on the computer
/// (`launch --disk`), appended to the entry's own initrd (orchard's stage
/// 1): its hook `disk/run` (install-tools' `disk-root`), `orchard-disk-usb`
/// and the device's ECID, by which the computer finds the device again.
pub fn disk_add_on(install_tools: &[u8], ecid: u64) -> Result<Vec<u8>> {
    let tar = gunzip(install_tools, "install-tools.tar.gz")?;
    let archive = tar::read(&tar).context("install-tools.tar.gz")?;
    let find = |name: &str| {
        archive.files.iter().find(|f| f.path.trim_start_matches("./") == name).map(|f| f.data).ok_or_else(|| {
            Error::new(Code::NotFound, format!("orchard's install-tools.tar.gz lacks {name}: starting from a disk file needs a newer orchard release"))
        })
    };
    let (hook, program) = (find("disk-root")?, find("orchard-disk-usb")?);
    let ecid = format!("{ecid:x}\n");
    Ok(cpio::write_nodes(&[
        Node::Directory { path: "disk", mode: 0o755 },
        Node::File { path: "disk/run", mode: 0o644, data: hook },
        Node::File { path: "disk/orchard-disk-usb", mode: 0o755, data: program },
        Node::File { path: "disk/ecid", mode: 0o644, data: ecid.as_bytes() },
    ])?)
}

/// The device's peripheral firmware as the install takes it (orchard's
/// "private mixin", `firmware.pack_mixin`): a gzipped tar of
/// `lib/firmware/…` files, mode 0600, and `mixin.json` naming each with its
/// size and SHA-256. `files` are (destination, bytes); destinations must be
/// plain paths below `lib/firmware/`.
pub fn firmware_mixin(profile: &str, files: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    use sha2::{Digest, Sha256};
    let mut listed = serde_json::Map::new();
    for (dest, data) in files {
        let plain = dest.starts_with("lib/firmware/")
            && !dest.contains('\\')
            && dest.split('/').all(|p| !p.is_empty() && p != "." && p != "..");
        if !plain {
            return Err(Error::new(Code::Format, format!("not a firmware data path: {dest}")));
        }
        let sha: String = Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect();
        listed.insert(dest.clone(), serde_json::json!({"bytes": data.len(), "sha256": sha}));
    }
    // Sorted keys, as Python's json.dumps(sort_keys=True).
    let metadata = serde_json::json!({"files": listed, "profile": profile, "schema": 1}).to_string();
    let mut entries: Vec<(&str, &[u8])> = files.iter().map(|(d, b)| (d.as_str(), b.as_slice())).collect();
    entries.push(("mixin.json", metadata.as_bytes()));
    entries.sort_by(|a, b| a.0.cmp(b.0));
    let tar_entries: Vec<tar::Entry> = entries.iter().map(|(p, d)| tar::Entry { path: p, mode: 0o600, data: d }).collect();
    let tarball = tar::write(&tar_entries)?;
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut gz, &tarball)?;
    Ok(gz.finish()?)
}

/// The image Pongo starts: m1n1 with the logo, the kernel command line, the
/// board's device tree, the kernel and the initrd with the add-on behind it.
pub fn payload(m1n1: &[u8], logo: Option<&[u8]>, boot: &BootFiles, add_on: &[u8]) -> Result<Vec<u8>> {
    let mut initramfs = boot.initrd.clone();
    initramfs.resize(initramfs.len().next_multiple_of(4), 0);
    initramfs.extend_from_slice(add_on);
    let dtbs = [boot.tree.as_slice()];
    // ORCHARD_EXTRA_BOOTARGS: more of the kernel's command line for the install
    // system, for debugging a device (e.g. earlycon=pram for a log that
    // outlives a watchdog reset).
    let bootargs = match std::env::var("ORCHARD_EXTRA_BOOTARGS") {
        Ok(extra) if !extra.trim().is_empty() => format!("{BOOT_ARGS} {}", extra.trim()),
        _ => BOOT_ARGS.to_owned(),
    };
    let linux = Linux { kernel: &boot.kernel, dtbs: &dtbs, initramfs: Some(&initramfs), bootargs: Some(&bootargs), logo };
    pack::m1n1(m1n1, Some(&linux))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A gzipped ustar archive of `files`, enough for `formats::tar::read`.
    fn targz(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = Vec::new();
        for (name, data) in files {
            let mut h = [0u8; 512];
            h[..name.len()].copy_from_slice(name.as_bytes());
            h[100..107].copy_from_slice(b"0000755");
            h[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
            h[136..147].copy_from_slice(b"00000000000");
            h[156] = b'0';
            h[257..263].copy_from_slice(b"ustar\0");
            h[263..265].copy_from_slice(b"00");
            h[148..156].copy_from_slice(b"        ");
            let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
            h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
            tar.extend_from_slice(&h);
            tar.extend_from_slice(data);
            tar.resize(tar.len().next_multiple_of(512), 0);
        }
        tar.extend_from_slice(&[0u8; 1024]);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&tar).unwrap();
        gz.finish().unwrap()
    }

    fn tools(with_run: bool) -> Vec<u8> {
        let mut files: Vec<(&str, &[u8])> =
            vec![
                ("udhcpd.conf", b"start 172.16.42.2\n"),
                ("orchard-write", b"W"),
                ("dropbear", b"D"),
                ("resize2fs", b"R"),
                ("tune2fs", b"T"),
                ("orchard-install-usb", b"U"),
                ("install_device.py", b"# finish\n"),
                ("boot-entries", b"# entries\n"),
            ];
        if with_run {
            files.push(("run", b"# install hook\n"));
        }
        targz(&files)
    }

    #[derive(Debug, PartialEq, Eq)]
    struct CpioEntry {
        mode: u32,
        name: String,
        data: Vec<u8>,
    }

    fn cpio_entries(archive: &[u8]) -> Vec<CpioEntry> {
        let mut entries = Vec::new();
        let mut at = 0;
        loop {
            let header = &archive[at..at + 110];
            assert_eq!(&header[..6], b"070701");
            let field = |n: usize| {
                let hex = std::str::from_utf8(&header[6 + n * 8..14 + n * 8]).unwrap();
                u32::from_str_radix(hex, 16).unwrap()
            };
            let (size, name_size) = (field(6) as usize, field(11) as usize);
            let name_end = at + 110 + name_size;
            let name = std::str::from_utf8(&archive[at + 110..name_end - 1]).unwrap();
            let data_at = name_end.next_multiple_of(4);
            let next = (data_at + size).next_multiple_of(4);
            if name == "TRAILER!!!" {
                assert_eq!(next, archive.len());
                return entries;
            }
            entries.push(CpioEntry {
                mode: field(1),
                name: name.to_owned(),
                data: archive[data_at..data_at + size].to_vec(),
            });
            at = next;
        }
    }

    fn device() -> Device {
        Device { ecid: 0x0011_2233_4455_6677, disk_file: false }
    }

    #[test]
    fn boot_files_come_from_the_layers_modules_directory() {
        let layer = targz(&[
            ("usr/lib/modules/7.3.0/vmlinuz", b"KERNEL"),
            ("usr/lib/modules/7.3.0/initrd", b"INITRD"),
            ("usr/lib/modules/7.3.0/dtb/j71b.dtb", b"TREE"),
            ("usr/lib/modules/7.3.0/dtb/j72b.dtb", b"OTHER"),
        ]);
        let files = boot_files(&layer, "j71b.dtb").unwrap();
        assert_eq!((files.kernel.as_slice(), files.initrd.as_slice(), files.tree.as_slice()), (&b"KERNEL"[..], &b"INITRD"[..], &b"TREE"[..]));
        let err = boot_files(&layer, "n71.dtb").unwrap_err().to_string();
        assert!(err.contains("n71.dtb"), "{err}");
    }

    #[test]
    fn add_on_carries_the_tools_and_this_devices_data() {
        let cpio = add_on(&tools(true), &device(), Architecture::Arm64).unwrap();
        let text = String::from_utf8_lossy(&cpio);
        for name in [
            "install/run",
            "install/udhcpd.conf",
            "install/orchard-write",
            "install/dropbear",
            "install/orchard-install-usb",
            "install/install_device.py",
            "install/boot-entries",
            "install/ecid",
        ] {
            assert!(text.contains(name), "{name}");
        }
        assert!(text.contains("etc/passwd") && text.contains("root:x:0:0:root:/root:/bin/sh\n"), "dropbear looks root up");
        for name in ["authorized_keys", "host_key"] {
            assert!(!text.contains(name), "no keys from the host: {name}");
        }
        assert!(text.contains("11223344556677\n"), "the ECID without leading zeros, as the hook reads it");
        assert!(!text.contains("install/disk"), "the device's own storage unless asked");
    }

    #[test]
    fn arm_add_on_requires_and_installs_the_storage_fence() {
        let mut names: Vec<(&str, &[u8])> = TOOLS.iter().map(|(name, _)| (*name, &b"X"[..])).collect();
        let err = add_on(&targz(&names), &device(), Architecture::Arm).unwrap_err().to_string();
        assert!(err.contains("storage-fence") && err.contains("32-bit recovery storage guard"), "{err}");

        names.push(("storage-fence", b"fence bytes\n"));
        let cpio = add_on(&targz(&names), &device(), Architecture::Arm).unwrap();
        let entry = cpio_entries(&cpio)
            .into_iter()
            .find(|entry| entry.name == "install/storage-fence")
            .expect("ARM recovery storage fence");
        assert_eq!(entry.mode, 0o100755);
        assert_eq!(entry.data, b"fence bytes\n");
        assert_eq!(p105_resize_storage_fence(&targz(&names)).unwrap(), b"fence bytes\n");
    }

    #[test]
    fn p105_resize_add_on_carries_only_its_transaction_public_key() {
        let mut names: Vec<(&str, &[u8])> =
            TOOLS.iter().map(|(name, _)| (*name, &b"X"[..])).collect();
        names.push(("storage-fence", b"fence bytes\n"));
        let install_tools = targz(&names);
        let ordinary = add_on(&install_tools, &device(), Architecture::Arm).unwrap();
        assert!(cpio_entries(&ordinary)
            .iter()
            .all(|entry| entry.name != "install/authorized_keys"));

        let key = format!("ssh-ed25519 {}\n", "A".repeat(68));
        let recovery = p105_resize_add_on_evidence(&install_tools, &device(), &key).unwrap();
        assert_eq!(recovery.storage_fence, b"fence bytes\n");
        assert_eq!(recovery.authorized_keys, key.as_bytes());
        assert_eq!(p105_resize_add_on(&install_tools, &device(), &key).unwrap(), recovery.archive);
        let entries = cpio_entries(&recovery.archive);
        let authorized = entries
            .iter()
            .find(|entry| entry.name == "install/authorized_keys")
            .expect("transaction recovery key");
        assert_eq!(authorized.mode, 0o100600);
        assert_eq!(authorized.data, key.as_bytes());
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry.name.contains("authorized_keys"))
                .count(),
            1
        );
    }

    #[test]
    fn p105_resize_add_on_requires_one_canonical_ed25519_line() {
        let mut names: Vec<(&str, &[u8])> =
            TOOLS.iter().map(|(name, _)| (*name, &b"X"[..])).collect();
        names.push(("storage-fence", b"fence bytes\n"));
        let install_tools = targz(&names);
        for invalid in [
            format!("ssh-ed25519 {}", "A".repeat(68)),
            format!("ssh-rsa {}\n", "A".repeat(68)),
            format!("ssh-ed25519 {} comment\n", "A".repeat(68)),
            format!("ssh-ed25519 {}\n", "A".repeat(67)),
            format!("ssh-ed25519 {}=\n", "A".repeat(67)),
        ] {
            assert!(
                p105_resize_add_on(&install_tools, &device(), &invalid).is_err(),
                "{invalid:?}"
            );
        }

        let disk = Device {
            ecid: device().ecid,
            disk_file: true,
        };
        let key = format!("ssh-ed25519 {}\n", "A".repeat(68));
        assert!(p105_resize_add_on(&install_tools, &disk, &key).is_err());
    }

    #[test]
    fn arm64_add_on_does_not_require_or_install_the_storage_fence() {
        let mut names: Vec<(&str, &[u8])> = TOOLS.iter().map(|(name, _)| (*name, &b"X"[..])).collect();
        names.push(("storage-fence", b"ARM only"));
        let cpio = add_on(&targz(&names), &device(), Architecture::Arm64).unwrap();
        assert!(cpio_entries(&cpio).iter().all(|entry| entry.name != "install/storage-fence"));
    }

    #[test]
    fn an_install_into_a_disk_file_carries_the_disk_program_and_says_so() {
        let disk = Device { disk_file: true, ..device() };
        let err = add_on(&tools(true), &disk, Architecture::Arm64).unwrap_err().to_string();
        assert!(err.contains("orchard-disk-usb"), "{err}");
        let names = ["run", "udhcpd.conf", "orchard-write", "dropbear", "resize2fs", "tune2fs", "orchard-install-usb", "install_device.py", "boot-entries", "orchard-disk-usb"];
        let files: Vec<(&str, &[u8])> = names.iter().map(|n| (*n, &b"X"[..])).collect();
        let text = String::from_utf8_lossy(&add_on(&targz(&files), &disk, Architecture::Arm64).unwrap()).into_owned();
        assert!(text.contains("install/orchard-disk-usb") && text.contains("install/disk"), "{text}");
    }

    #[test]
    fn the_disk_add_on_carries_the_hook_the_program_and_the_ecid() {
        let files: Vec<(&str, &[u8])> = vec![("disk-root", b"# hook\n"), ("orchard-disk-usb", b"P")];
        let text = String::from_utf8_lossy(&disk_add_on(&targz(&files), 0x0011_2233_4455_6677).unwrap()).into_owned();
        for name in ["disk/run", "disk/orchard-disk-usb", "disk/ecid", "11223344556677\n"] {
            assert!(text.contains(name), "{name}");
        }
        let err = disk_add_on(&tools(true), 1).unwrap_err().to_string();
        assert!(err.contains("disk-root") && err.contains("newer orchard"), "{err}");
    }

    #[test]
    fn an_older_release_without_the_install_hook_is_refused() {
        let err = add_on(&tools(false), &device(), Architecture::Arm64).unwrap_err().to_string();
        assert!(err.contains("predates the graphical installer"), "{err}");
    }

    #[test]
    fn firmware_mixin_lists_every_file_and_refuses_other_paths() {
        let files = vec![("lib/firmware/brcm/a.bin".to_string(), b"AA".to_vec())];
        let gz = firmware_mixin("j71b", &files).unwrap();
        let tar = gunzip(&gz, "mixin").unwrap();
        let archive = tar::read(&tar).unwrap();
        let names: Vec<&str> = archive.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(names, ["lib/firmware/brcm/a.bin", "mixin.json"]);
        let meta: serde_json::Value = serde_json::from_slice(archive.files[1].data).unwrap();
        assert_eq!(meta["files"]["lib/firmware/brcm/a.bin"]["bytes"], 2);
        assert_eq!(meta["profile"], "j71b");
        assert!(firmware_mixin("j71b", &[("etc/passwd".into(), vec![])]).is_err());
        assert!(firmware_mixin("j71b", &[("lib/firmware/../x".into(), vec![])]).is_err());
    }

    #[test]
    fn payload_puts_the_add_on_behind_the_aligned_initrd() {
        // The smallest device tree header the packer accepts.
        let mut tree = vec![0xd0, 0x0d, 0xfe, 0xed];
        tree.extend_from_slice(&40u32.to_be_bytes());
        tree.resize(40, 0);
        let boot = BootFiles { kernel: b"KERNEL".to_vec(), initrd: b"INI".to_vec(), tree };
        let image = payload(b"M1N1", None, &boot, b"ADDON").unwrap();
        let tag = b"m1n1_initramfs";
        let at = image.windows(tag.len()).position(|w| w == tag).expect("initramfs tag") + tag.len();
        let len = u32::from_le_bytes(image[at..at + 4].try_into().unwrap()) as usize;
        assert_eq!(&image[at + 4..at + 4 + len], b"INI\0ADDON");
        assert!(String::from_utf8_lossy(&image).contains(BOOT_ARGS));
    }
}
