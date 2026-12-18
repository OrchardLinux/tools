//! usbmux without the usbmuxd daemon: orchard talks to a device running
//! iOS over USB from its own process, on Linux computers where usbmuxd is
//! not installed or not running. Nothing to install, no root, no service.
//!
//! Written from the behaviour of libimobiledevice's usbmuxd (device.c,
//! usb.c, client.c) and what devices expect, not from its code:
//! - [`usb`]: finds devices running iOS, picks the configuration with the
//!   usbmux interface and opens its bulk pipes (nusb);
//! - [`wire`] and [`conn`]: the mux packets and the TCP-like connections
//!   in them, without I/O;
//! - [`mux`]: a device's session, connections as streams;
//! - [`server`]: a usbmuxd of orchard's own on a private socket, so every
//!   orchard process (and ssh's `usbmux-proxy`) uses the same client code,
//!   and one process holds the USB interface;
//! - [`store`]: pair records and the SystemBUID in the user's own files.
//!
//! [`serve`] starts it once per process, or finds another orchard
//! process's.
pub mod conn;
pub mod mux;
pub mod server;
pub mod store;
pub mod usb;
pub mod wire;

use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The private socket: `$XDG_RUNTIME_DIR/orchard-usbmuxd`, else in the
/// temporary directory with the user's id in its name.
pub fn socket_path() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_absolute() && d.is_dir()) {
        Some(dir) => dir.join("orchard-usbmuxd"),
        None => std::env::temp_dir().join(format!("orchard-usbmuxd-{}", unsafe { libc::getuid() })),
    }
}

/// Who serves the private socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Served {
    /// This process, from now or from before.
    Here,
    /// Another orchard process of this user.
    Elsewhere,
}

static SERVING: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The private socket, served by this process or another one: started here
/// when nobody answers on it.
pub fn serve() -> io::Result<(PathBuf, Served)> {
    let mut serving = SERVING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(path) = serving.as_ref() {
        return Ok((path.clone(), Served::Here));
    }
    let path = socket_path();
    if UnixStream::connect(&path).is_ok() {
        return Ok((path, Served::Elsewhere));
    }
    let listener = bind(&path)?;
    let store = store::Store::new(store::default_dir().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home directory for the pair records"))?);
    server::Server::new(Box::new(server::UsbBus), store).spawn(listener)?;
    *serving = Some(path.clone());
    Ok((path, Served::Here))
}

/// Binds `path`, taking the place of a socket of this user's that nobody
/// answers on any more (left by an orchard that ended).
fn bind(path: &Path) -> io::Result<UnixListener> {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if !meta.file_type().is_socket() || meta.uid() != unsafe { libc::getuid() } {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} is in the way", path.display())));
        }
        std::fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stale_socket_of_ours_is_replaced_and_anything_else_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("orchard-usbmuxd");
        drop(UnixListener::bind(&path).unwrap());
        assert!(path.exists() && UnixStream::connect(&path).is_err(), "left behind");
        let listener = bind(&path).unwrap();
        assert!(UnixStream::connect(&path).is_ok());
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        drop(listener);
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(bind(&file).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "x");
    }

    #[test]
    fn the_socket_is_the_users_own() {
        let p = socket_path();
        assert!(p.file_name().unwrap().to_string_lossy().starts_with("orchard-usbmuxd"));
    }
}
