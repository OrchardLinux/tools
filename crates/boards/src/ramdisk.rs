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
use crate::data::firmware::Firmware;
use orchard_cache::store::{Key, Store};
use orchard_cache::{Code, Context, Error, Result};
use orchard_formats::{im4p, img4};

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
}

/// The components as Apple ships them (IM4P), from the cache where they
/// were fetched before, else from `ipsw` (only the members read).
pub fn fetch(store: &Store, board: &Board, ipsw: &Ipsw) -> Result<Vec<Vec<u8>>> {
    let mut firmware: Option<Firmware> = None;
    let mut paths = None;
    let mut out = Vec::new();
    for (name, _) in COMPONENTS {
        // The manifest is read only when something is not cached yet; the
        // cache key names the component, whose path the manifest gives.
        let key = Key::Origin(format!(
            "ipsw {}, update {name}, board {:x}:{:x}",
            ipsw.sha256, board.chip, board.board
        ));
        if let Some(bytes) = store.get(&key)? {
            out.push(bytes);
            continue;
        }
        if firmware.is_none() {
            let opened = Firmware::open_ipsw(ipsw)?;
            let identity = opened
                .manifest()
                .update_identity_for(board.chip, board.board)
                .map_err(Error::from)
                .context(&ipsw.url)?;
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
            .member(&path, MAX_COMPONENT)
            .context(&path)?;
        store.put(&key, &bytes)?;
        out.push(bytes);
    }
    Ok(out)
}

/// Wraps the fetched components with `im4m`: each payload as Apple ships
/// it (the kernel stays compressed), under the type iBoot expects.
pub fn wrap(fetched: &[Vec<u8>], im4m: &[u8]) -> Result<RamdiskBoot> {
    let [devicetree, ramdisk, trustcache, kernelcache] = fetched else {
        return Err(Error::new(
            Code::InvalidInput,
            "expected four restore components",
        ));
    };
    let one = |(name, kind): (&str, &[u8; 4]), bytes: &[u8]| -> Result<Vec<u8>> {
        let payload = im4p::payload(bytes).map_err(Error::from).context(name)?;
        img4::wrap(kind, payload, im4m)
            .map_err(Error::from)
            .context(name)
    };
    Ok(RamdiskBoot {
        devicetree: one(COMPONENTS[0], devicetree)?,
        ramdisk: one(COMPONENTS[1], ramdisk)?,
        trustcache: one(COMPONENTS[2], trustcache)?,
        kernelcache: one(COMPONENTS[3], kernelcache)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchard_formats::der::{self, IA5_STRING, OCTET_STRING, SEQUENCE};

    fn im4p(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut body = der::write(IA5_STRING, b"IM4P");
        body.extend(der::write(IA5_STRING, kind));
        body.extend(der::write(IA5_STRING, b"test"));
        body.extend(der::write(OCTET_STRING, payload));
        der::write(SEQUENCE, &body)
    }

    #[test]
    fn each_component_keeps_its_payload_under_the_type_iboot_expects() {
        let im4m = der::write(SEQUENCE, &der::write(IA5_STRING, b"IM4M"));
        let fetched = vec![
            im4p(b"dtre", b"tree"),
            im4p(b"rdsk", b"disk"),
            im4p(b"rtsc", b"trust"),
            im4p(b"rkrn", b"bvx2kernel"),
        ];
        let boot = wrap(&fetched, &im4m).unwrap();
        for (image, kind, payload) in [
            (&boot.devicetree, b"rdtr", &b"tree"[..]),
            (&boot.ramdisk, b"rdsk", b"disk"),
            (&boot.trustcache, b"rtsc", b"trust"),
            (&boot.kernelcache, b"rkrn", b"bvx2kernel"),
        ] {
            let expected = img4::wrap(kind, payload, &im4m).unwrap();
            assert_eq!(image, &expected);
        }
        assert!(wrap(&fetched[..3], &im4m).is_err());
    }
}
