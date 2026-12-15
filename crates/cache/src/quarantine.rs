//! macOS's quarantine flag on programs Orchard downloads itself.
//!
//! Files a quarantined process writes inherit its quarantine flag: an
//! Orchard app the person downloaded with a browser and opened anyway marks
//! every tool it unpacks. Gatekeeper then refuses to start any of them that
//! is not notarized (palera1n, checkra1n, our own helpers), as "damaged" or
//! "could not be verified". Orchard checks each download against its pinned
//! SHA-256 before it unpacks it: that check is the trust Gatekeeper would
//! otherwise ask the person for, so the flag comes off what passed it.
use std::path::Path;

/// Removes the quarantine flag from `path` and, for a folder, from
/// everything in it. Symbolic links are not followed. Does nothing off macOS.
pub fn clear(path: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let meta = std::fs::symlink_metadata(path)?;
        remove(path)?;
        if meta.is_dir() {
            for entry in std::fs::read_dir(path)? {
                clear(&entry?.path())?;
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = path;
    Ok(())
}

#[cfg(target_os = "macos")]
fn remove(path: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let path =
        std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(std::io::Error::other)?;
    let name = c"com.apple.quarantine";
    if unsafe { libc::removexattr(path.as_ptr(), name.as_ptr(), libc::XATTR_NOFOLLOW) } == 0 {
        return Ok(());
    }
    match std::io::Error::last_os_error() {
        e if e.raw_os_error() == Some(libc::ENOATTR) => Ok(()),
        e => Err(e),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn flagged(path: &Path) -> bool {
        std::process::Command::new("/usr/bin/xattr")
            .arg("-s")
            .arg("-p")
            .arg("com.apple.quarantine")
            .arg(path)
            .output()
            .unwrap()
            .status
            .success()
    }

    fn flag(path: &Path) {
        // Set only, never run: a flagged program would bring up Gatekeeper.
        let ok = std::process::Command::new("/usr/bin/xattr")
            .args(["-s", "-w", "com.apple.quarantine", "0081;00000000;Safari;"])
            .arg(path)
            .status()
            .unwrap();
        assert!(ok.success());
    }

    #[test]
    fn clears_a_tree_without_following_links() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::write(&outside, b"x").unwrap();
        let tree = dir.path().join("tool.app");
        std::fs::create_dir_all(tree.join("Contents/MacOS")).unwrap();
        let program = tree.join("Contents/MacOS/tool");
        std::fs::write(&program, b"x").unwrap();
        std::os::unix::fs::symlink(&outside, tree.join("link")).unwrap();
        for path in [&outside, &tree, &program] {
            flag(path);
        }
        clear(&tree).unwrap();
        assert!(!flagged(&tree));
        assert!(!flagged(&program));
        assert!(
            flagged(&outside),
            "a link's target outside the tree keeps its flag"
        );
        clear(&program).unwrap();
    }
}
