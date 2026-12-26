//! The boot routes that end in the platform's `zimage` loader: the kernel,
//! its device tree and initramfs go to the device as they are, by the route
//! the board takes (routes.toml). One entry for `run`, the install system
//! and `launch --disk`; each route brings its own start.
use orchard_boards::catalog::Catalog;
use orchard_cache::store::Store;
use orchard_cache::{Code, Error, Result};
use orchard_device::session::Session;
use orchard_usb::Host;

pub use crate::mediatek::Linux;

/// Starts `linux` on the session's device, a `board`, by the route `route`.
pub fn boot(route: &str, catalog: &Catalog, store: &Store, board: &str, session: &mut Session<Host>, linux: &Linux, say: &mut dyn FnMut(&str)) -> Result<()> {
    match route {
        "mediatek-brom" => crate::mediatek::boot(catalog, store, board, session, linux, say),
        "lk2nd" => crate::lk2nd::boot(catalog, board, session, linux, say),
        "u-boot" => crate::lk2nd::boot_uboot(catalog, board, session, linux, say),
        other => Err(Error::new(Code::Unsupported, format!("the {other} route has no start of a zImage yet"))),
    }
}
