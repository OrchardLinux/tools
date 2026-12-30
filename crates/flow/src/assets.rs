//! The asset lane: what the installer fetches or builds, when it may start,
//! and whether Install can write yet. Names and states only; the app's
//! executors do the fetching.
//!
//! Triggers, as early as each asset's inputs allow:
//! - app start: the root image (one per root architecture; every current
//!   target is arm64);
//! - board known (Found): the platform layer, the peripheral firmware and
//!   the kernel package (an install's); and by the route in effect, for
//!   an install and a launch alike (`crate::step`): the
//!   tools of the helper and the start, the start's boot files (`Chain`),
//!   and the ramdisk route's files where it is the helper;
//! - a round into DFU mode for the split: the overlay for the iPadOS branch.
//!
//! What is fetched for a route is fetched again when the route changes
//! (another helper, another start, another Palera1n release), and what was
//! under way for the one before is stopped by the runtime.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Asset {
    /// The distro's root, per root architecture.
    RootImage,
    /// Kernel, DTBs and modules for the board's platform.
    PlatformLayer,
    /// Peripheral firmware built from the board's recipe (byte ranges of the IPSW).
    Firmware,
    /// The tools that start this device: what the helper and the way of
    /// starting in effect run (palera1n, checkra1n, gaster, Dopamine),
    /// fetched once the device is known and again when the Options change.
    Palera1n,
    /// What the start in effect sends the board (`Flow::chain`): Pongo
    /// and the plain m1n1 for palera1n and checkra1n; for the iBSS route
    /// m1n1's Mach-O build and the boot files Apple publishes in the
    /// board's firmware; with either, the install tools and the logo.
    Chain,
    /// The iPadOS overlay with the storage companion.
    Overlay,
    /// The root's kernel package for the board's layer, when one is published
    /// for exactly that layer.
    KernelPackage,
    /// What the ramdisk route starts with: its programs, Apple's restore
    /// system for the board and, by the chip, Pongo's kernel patcher or the
    /// boot files for the patched iBSS. Fetched once the device is known
    /// and the ramdisk is the helper in effect; another helper drops it.
    Ramdisk,
}

/// A tool that starts a device, fetched ahead of its use ([`Asset::Palera1n`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Palera1n { two: bool },
    Checkra1n,
    /// The iBSS route's way into the boot ROM.
    Gaster,
    /// The apps the helper app is put into.
    Dopamine,
    Amethyst,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AssetState {
    #[default]
    NotStarted,
    Fetching,
    Ready,
    /// Failed for good: why, and the error itself.
    Failed(Cause, String),
}

/// Why an asset failed, as far as the user can act on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// The network kept failing, for minutes: the connection may be down.
    Network,
    /// The installer can't use what it got, such as a firmware recipe it
    /// doesn't understand or a file that doesn't match its hash. The
    /// connection is fine; a newer installer may be needed.
    Data,
    /// Anything else, such as a release that doesn't cover the board yet.
    Other,
}

impl Asset {
    /// What the install says while it waits for the asset: what really
    /// downloads, not the system whichever file it is.
    pub fn downloading(self) -> String {
        match self {
            Asset::RootImage => format!("Downloading {}", crate::system_name()),
            Asset::Firmware => crate::for_device("Downloading iPad firmware").to_owned(),
            Asset::PlatformLayer | Asset::KernelPackage => "Downloading the kernel".to_owned(),
            Asset::Palera1n | Asset::Chain | Asset::Overlay | Asset::Ramdisk => crate::for_device("Downloading what starts your iPad").to_owned(),
        }
    }

    /// Whether a start waits for the asset: the tools, Pongo and m1n1 (or
    /// the boot files), the kernel, the overlay, the ramdisk route's files.
    /// While one of these downloads, the rest (the root, the firmware, the
    /// kernel package) waits: the install needs them minutes later.
    pub fn urgent(self) -> bool {
        matches!(self, Asset::Palera1n | Asset::Chain | Asset::PlatformLayer | Asset::Overlay | Asset::Ramdisk)
    }

    /// How a failure names the asset to the user, for [`Cause::copy`].
    pub fn what(self) -> String {
        match self {
            Asset::RootImage => format!("{} itself", crate::system_name()),
            Asset::Palera1n => crate::for_device("the tool that starts your iPad").to_owned(),
            _ => format!("part of {}", crate::system_name()),
        }
    }
}

impl Cause {
    /// The failure dialog's title and text; `what` names the asset, such as
    /// "part of Omarchy".
    pub fn copy(self, what: &str) -> (&'static str, String) {
        match self {
            Cause::Network => (
                "A download didn't work",
                format!("The installer couldn't download {what}. Check the internet connection, then try again."),
            ),
            Cause::Data => (
                "The installer can't prepare this device",
                format!(
                    "The installer couldn't prepare {what}: it can't use the files it got for this device. \
                     A newer installer may be needed."
                ),
            ),
            Cause::Other => (
                "Something didn't work",
                format!("The installer couldn't prepare {what}. Try again; the details below say what went wrong."),
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Assets {
    pub root_image: AssetState,
    pub platform_layer: AssetState,
    pub firmware: AssetState,
    pub palera1n: AssetState,
    pub chain: AssetState,
    pub overlay: AssetState,
    pub kernel_package: AssetState,
    pub ramdisk: AssetState,
    /// The board the board's assets were started for.
    pub board: Option<String>,
    /// The tools the tools' fetch was started for (`Flow::tools`).
    pub tools_for: Option<Vec<Tool>>,
    /// The start the boot files' fetch was started for (`Flow::chain`).
    pub chain_for: Option<Option<crate::Start>>,
    /// No system is chosen yet (the one app): what comes from its release
    /// waits.
    pub held: bool,
    /// How often each asset was asked for (`Effect::Fetch`), in [`ALL`]'s
    /// order: what a fetch reports counts only for the asking it was
    /// started by ([`Assets::asked`]).
    pub asked_times: [u32; ALL.len()],
}

impl Assets {
    /// The number of the latest `Effect::Fetch` of `asset`: the runtime
    /// hands it back with what came of that fetch
    /// (`Event::AssetReadyAt`, `Event::AssetFailedAt`), and an answer to
    /// an earlier asking (the root of the system chosen before) is dropped.
    pub fn asked(&self, asset: Asset) -> u32 {
        ALL.iter().position(|a| *a == asset).map_or(0, |at| self.asked_times[at])
    }

    /// `asset` is asked for once more.
    pub(crate) fn ask(&mut self, asset: Asset) {
        if let Some(at) = ALL.iter().position(|a| *a == asset) {
            self.asked_times[at] += 1;
        }
    }

    pub fn get(&self, asset: Asset) -> &AssetState {
        match asset {
            Asset::RootImage => &self.root_image,
            Asset::PlatformLayer => &self.platform_layer,
            Asset::Firmware => &self.firmware,
            Asset::Palera1n => &self.palera1n,
            Asset::Chain => &self.chain,
            Asset::Overlay => &self.overlay,
            Asset::KernelPackage => &self.kernel_package,
            Asset::Ramdisk => &self.ramdisk,
        }
    }

    pub fn set(&mut self, asset: Asset, state: AssetState) {
        let slot = match asset {
            Asset::RootImage => &mut self.root_image,
            Asset::PlatformLayer => &mut self.platform_layer,
            Asset::Firmware => &mut self.firmware,
            Asset::Palera1n => &mut self.palera1n,
            Asset::Chain => &mut self.chain,
            Asset::Overlay => &mut self.overlay,
            Asset::KernelPackage => &mut self.kernel_package,
            Asset::Ramdisk => &mut self.ramdisk,
        };
        *slot = state;
    }

    /// Marks the assets as fetching and returns the ones that were not yet
    /// started, so a trigger that fires twice starts nothing twice.
    pub fn start(&mut self, assets: &[Asset]) -> Vec<Asset> {
        let mut started = Vec::new();
        for &asset in assets {
            if self.held && FROM_SYSTEM.contains(&asset) {
                continue;
            }
            if *self.get(asset) == AssetState::NotStarted {
                self.set(asset, AssetState::Fetching);
                started.push(asset);
            }
        }
        started
    }

    /// What the install writes: the system and the board's files.
    pub fn ready_to_write(&self) -> bool {
        [&self.root_image, &self.platform_layer, &self.firmware, &self.kernel_package]
            .iter()
            .all(|s| **s == AssetState::Ready)
    }

    /// What booting iPadOS with the overlay needs: palera1n and the overlay.
    pub fn ready_to_boot_ipados(&self) -> bool {
        self.palera1n == AssetState::Ready && self.overlay == AssetState::Ready
    }

    /// The board's assets again for another board: iOS names one model
    /// for two boards (the iPhone 6s: N71 and N71m), DFU mode tells them
    /// apart by the chip. Returns whether they start over.
    pub fn for_board(&mut self, board: &str) -> bool {
        let other = self.board.as_deref().is_some_and(|b| b != board);
        if other {
            for asset in WITH_BOARD {
                self.set(asset, AssetState::NotStarted);
            }
            // (The ramdisk route's files are the board's too.)
            self.set(Asset::Ramdisk, AssetState::NotStarted);
        }
        self.board = Some(board.to_owned());
        other
    }

    /// The first failed asset, for an error the app can show with Try again.
    pub fn failed(&self) -> Option<(Asset, Cause, &str)> {
        ALL.iter().find_map(|&a| match self.get(a) {
            AssetState::Failed(cause, reason) => Some((a, *cause, reason.as_str())),
            _ => None,
        })
    }
}

pub const ALL: [Asset; 8] = [
    Asset::RootImage,
    Asset::PlatformLayer,
    Asset::Firmware,
    Asset::Palera1n,
    Asset::Chain,
    Asset::Overlay,
    Asset::KernelPackage,
    Asset::Ramdisk,
];
pub const AT_START: [Asset; 1] = [Asset::RootImage];
/// What comes from the system's release and its channel: its root and its
/// kernel package. The board's layer and firmware are orchard's, the same
/// whichever system and channel.
pub const FROM_SYSTEM: [Asset; 2] = [Asset::RootImage, Asset::KernelPackage];
pub const WITH_BOARD: [Asset; 4] = [Asset::PlatformLayer, Asset::Firmware, Asset::Chain, Asset::KernelPackage];

/// How a release file packages the executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Package {
    Dmg,
    TarGz,
    /// The release file is the executable itself.
    Bare,
}

/// A release file of a tool for one host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pin {
    pub os: &'static str,
    pub arch: &'static str,
    pub asset: &'static str,
    pub size: u64,
    pub sha256: &'static str,
    pub package: Package,
    /// The executable's path inside the package. On macOS the DMG holds an
    /// HFS+ volume with an app bundle whose binary is the CLI (universal).
    pub member: Option<&'static str>,
    /// SHA-256 of the executable itself, checked after unpacking, where it
    /// has been recorded from the release file. The package hash always is.
    pub executable_sha256: Option<&'static str>,
    /// Files the executable loads from its own folder, taken out of the
    /// package from beside `member` and put next to it.
    pub beside: &'static [&'static str],
}

pub const PALERA1N_RELEASE: &str = "https://github.com/palera1n/palera1n/releases/download/v3.0.0-beta.4";

/// palera1n v3.0.0-beta.4, from the release's published asset digests. macOS
/// has one universal build. Executable hashes were taken by unpacking each
/// build here (macOS through formats::udif + formats::hfs).
pub const PALERA1N_PINS: &[Pin] = &[
    Pin {
        os: "macos",
        arch: "aarch64",
        asset: "palera1n-macos-universal.dmg",
        size: 17_602_201,
        sha256: "f61de50eea582c2647c55602c70251e8b20b867436a1a299a53a946f52bda296",
        package: Package::Dmg,
        member: Some("palera1n.app/Contents/MacOS/palera1n"),
        executable_sha256: Some("b7e5d082e7bd5dbd03d47bc4ad7b1438a98d4cf4185c7f9599fa10df06f7020e"),
        beside: &[],
    },
    Pin {
        os: "macos",
        arch: "x86_64",
        asset: "palera1n-macos-universal.dmg",
        size: 17_602_201,
        sha256: "f61de50eea582c2647c55602c70251e8b20b867436a1a299a53a946f52bda296",
        package: Package::Dmg,
        member: Some("palera1n.app/Contents/MacOS/palera1n"),
        executable_sha256: Some("b7e5d082e7bd5dbd03d47bc4ad7b1438a98d4cf4185c7f9599fa10df06f7020e"),
        beside: &[],
    },
    Pin {
        os: "linux",
        arch: "aarch64",
        asset: "palera1n-linux-arm64.tar.gz",
        size: 5_285_880,
        sha256: "29f308fcfa5f2aa831b475fd9bba1318e4dc5de4ac4e2bc9516314b9232c56a0",
        package: Package::TarGz,
        member: Some("bin/palera1n"),
        executable_sha256: Some("edf1f4a98865c4326d71b3ed975cd050076082c0da4787bce4ea535c7c8d9b2b"),
        beside: &[],
    },
    Pin {
        os: "linux",
        arch: "x86_64",
        asset: "palera1n-linux-x86_64.tar.gz",
        size: 5_345_769,
        sha256: "eb636e5f84c49804a4d34f6d2a7be22210aaaaefeaf6a463345644e60e26b084",
        package: Package::TarGz,
        member: Some("bin/palera1n"),
        executable_sha256: Some("6aac0aee825cea96656d8d873944065a7b6ab89b5fa97582b8d0d5c23a14f1b9"),
        beside: &[],
    },
];

pub const PALERA1N_2_RELEASE: &str = "https://github.com/palera1n/palera1n/releases/download/v2.4";

/// palera1n v2.4, the stable release orchard's Python CLI pins (same sizes
/// and SHA-256): bare executables. Run instead of the beta only when a tester
/// turns the beta off (ORCHARD_PALERA1N_BETA=0); the overlay is still built
/// from the beta's binpack.
pub const PALERA1N_2_PINS: &[Pin] = &[
    Pin {
        os: "macos",
        arch: "aarch64",
        asset: "palera1n-macos-universal",
        size: 9_757_024,
        sha256: "dcf2f827e89a12215685c55f0462cd7d0cbc0551e3acd340bf0216c274c2e83e",
        package: Package::Bare,
        member: None,
        executable_sha256: None,
        beside: &[],
    },
    Pin {
        os: "macos",
        arch: "x86_64",
        asset: "palera1n-macos-universal",
        size: 9_757_024,
        sha256: "dcf2f827e89a12215685c55f0462cd7d0cbc0551e3acd340bf0216c274c2e83e",
        package: Package::Bare,
        member: None,
        executable_sha256: None,
        beside: &[],
    },
    Pin {
        os: "linux",
        arch: "aarch64",
        asset: "palera1n-linux-arm64",
        size: 5_059_168,
        sha256: "0ddcc3e703709f9cf9a85eb7c598f7500e2028fc4c60f3085eecb0b2bcbb138b",
        package: Package::Bare,
        member: None,
        executable_sha256: None,
        beside: &[],
    },
    Pin {
        os: "linux",
        arch: "x86_64",
        asset: "palera1n-linux-x86_64",
        size: 5_042_624,
        sha256: "ea531df933c0c8edab25ecb8f43faedd010177484482bb3744eaa4cf1cd48658",
        package: Package::Bare,
        member: None,
        executable_sha256: None,
        beside: &[],
    },
];

pub const CHECKRA1N_RELEASE: &str = "https://assets.checkra.in/downloads/preview/0.1337.3";

/// checkra1n 0.1337.3, the unpatched official build (palera1n embeds the
/// same version with patches of its own): bare executables, with the sizes
/// and SHA-256 orchard's Python CLI pins. Run for the exploit and Pongo
/// only when asked for (ORCHARD_CHECKRA1N=1). It boots no jailbreak: the
/// checkra1n access route runs [`CHECKRA1N_JAILBREAK_PINS`].
pub const CHECKRA1N_PINS: &[Pin] = &[
    Pin {
        os: "macos",
        arch: "aarch64",
        asset: "checkra1n-macos",
        size: 1_161_528,
        sha256: "3bc1a0247dd9782b18de8945e3bb3b2dc740208b8c78f78634b80a7804a9f9be",
        package: Package::Bare,
        member: None,
        executable_sha256: None,
        beside: &[],
    },
    Pin {
        os: "macos",
        arch: "x86_64",
        asset: "checkra1n-macos",
        size: 1_161_528,
        sha256: "3bc1a0247dd9782b18de8945e3bb3b2dc740208b8c78f78634b80a7804a9f9be",
        package: Package::Bare,
        member: None,
        executable_sha256: None,
        beside: &[],
    },
    Pin {
        os: "linux",
        arch: "aarch64",
        asset: "checkra1n-linux-arm64",
        size: 550_664,
        sha256: "078053c11e9a301f0e71b87b6b854e6c8a69c87972325dd0c90deeeba1c3cb70",
        package: Package::Bare,
        member: None,
        executable_sha256: None,
        beside: &[],
    },
    Pin {
        os: "linux",
        arch: "x86_64",
        asset: "checkra1n-linux-x86_64",
        size: 554_232,
        sha256: "53154d87594cf67c56659f24547f1b5bb5336f84ea58c2d42f25a7b2df81a964",
        package: Package::Bare,
        member: None,
        executable_sha256: None,
        beside: &[],
    },
];

/// The checkra1n pin for a host.
pub fn checkra1n_pin(os: &str, arch: &str) -> Option<&'static Pin> {
    CHECKRA1N_PINS.iter().find(|p| p.os == os && p.arch == arch)
}

/// Where checkra1n 0.12.4's files are: each URL carries the file's SHA-256.
pub const CHECKRA1N_JAILBREAK_RELEASE: &str = "https://assets.checkra.in/downloads";

/// checkra1n 0.12.4 beta, its last full release (iOS 12.0 to 14.8.1), for
/// the checkra1n access route, as resize-apfs's scripts/tools.py pins it.
/// It carries what that route needs in iOS: a ramdisk and an overlay with
/// checkra1n's loader and its SSH server (dropbear, port 44). 0.1337.3 (above)
/// has neither: it patches the kernel and boots iOS as it is, so iOS comes up
/// without the loader and port 44 refused. The macOS build is an Intel app
/// (Rosetta on Apple silicon) that loads libfatman.dylib from beside it.
/// Its own notes: A7 devices do not work with its Linux build.
pub const CHECKRA1N_JAILBREAK_PINS: &[Pin] = &[
    Pin {
        os: "macos",
        arch: "aarch64",
        asset: "macos/754bb6ec4747b2e700f01307315da8c9c32c8b5816d0fe1e91d1bdfc298fe07b/checkra1n%20beta%200.12.4.dmg",
        size: 7_408_832,
        sha256: "754bb6ec4747b2e700f01307315da8c9c32c8b5816d0fe1e91d1bdfc298fe07b",
        package: Package::Dmg,
        member: Some("checkra1n.app/Contents/MacOS/checkra1n"),
        executable_sha256: Some("97aa3bdf24d54d071422e10b070502a2a36fc5b519cb5e728c512c1f2fda53b8"),
        beside: &["libfatman.dylib"],
    },
    Pin {
        os: "macos",
        arch: "x86_64",
        asset: "macos/754bb6ec4747b2e700f01307315da8c9c32c8b5816d0fe1e91d1bdfc298fe07b/checkra1n%20beta%200.12.4.dmg",
        size: 7_408_832,
        sha256: "754bb6ec4747b2e700f01307315da8c9c32c8b5816d0fe1e91d1bdfc298fe07b",
        package: Package::Dmg,
        member: Some("checkra1n.app/Contents/MacOS/checkra1n"),
        executable_sha256: Some("97aa3bdf24d54d071422e10b070502a2a36fc5b519cb5e728c512c1f2fda53b8"),
        beside: &["libfatman.dylib"],
    },
    Pin {
        os: "linux",
        arch: "aarch64",
        asset: "linux/cli/arm64/43019a573ab1c866fe88edb1f2dd5bb38b0caf135533ee0d6e3ed720256b89d0/checkra1n",
        size: 10_659_208,
        sha256: "43019a573ab1c866fe88edb1f2dd5bb38b0caf135533ee0d6e3ed720256b89d0",
        package: Package::Bare,
        member: None,
        executable_sha256: None,
        beside: &[],
    },
    Pin {
        os: "linux",
        arch: "x86_64",
        asset: "linux/cli/x86_64/dac9968939ea6e6bfbdedeb41d7e2579c4711dc2c5083f91dced66ca397dc51d/checkra1n",
        size: 10_360_264,
        sha256: "dac9968939ea6e6bfbdedeb41d7e2579c4711dc2c5083f91dced66ca397dc51d",
        package: Package::Bare,
        member: None,
        executable_sha256: None,
        beside: &[],
    },
];

/// The checkra1n 0.12.4 pin for a host.
pub fn checkra1n_jailbreak_pin(os: &str, arch: &str) -> Option<&'static Pin> {
    CHECKRA1N_JAILBREAK_PINS.iter().find(|p| p.os == os && p.arch == arch)
}

/// The v2.4 pin for a host.
pub fn palera1n_2_pin(os: &str, arch: &str) -> Option<&'static Pin> {
    PALERA1N_2_PINS.iter().find(|p| p.os == os && p.arch == arch)
}

/// The pin for a host, if palera1n publishes one.
pub fn palera1n_pin(os: &str, arch: &str) -> Option<&'static Pin> {
    PALERA1N_PINS.iter().find(|p| p.os == os && p.arch == arch)
}
