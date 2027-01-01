//! The installer's and launcher's state: one statechart, one update function.
//!
//! [`update`] is the only way the state changes. It never does I/O: it returns
//! [`Effect`]s for the app to carry out, and the results come back as
//! [`Event`]s. [`view`] derives everything the window shows from the state.
//! See the README for the non-goals.

pub mod agreed;
pub mod assets;
pub mod progress;
pub mod recovery;
pub mod resume;
pub mod rules;
mod view;
pub use assets::{Asset, AssetState, Assets, Cause};
pub use progress::SplitProgress;
pub use resume::{CopyRoute, Resume, SplitCheck, SplitRecord};
pub use rules::{Options, Orchard, Palera1n};

pub use view::{view, view_flow, view_with, DeviceView, Glyph, Screen, ScreenKind, Tint};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod resume_tests;
#[cfg(test)]
mod review_tests;
#[cfg(test)]
mod storage_tests;
#[cfg(test)]
mod picker_tests;
#[cfg(test)]
mod start_tests;

/// Which app runs the flow. They share Connect; the installer prepares and
/// installs, the launcher lists and starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum App {
    Installer,
    Launcher,
}

/// The device's identity as USB reports it: stable across modes and replugs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(pub String);

/// One drawing per button layout, not per device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    IpadHome,
    IpadNoHome,
    IphoneHome,
    IphoneNoHome,
    /// iPod touch: named as such, drawn as the iPad with a Home button,
    /// whose buttons (Home and Top) it has.
    Ipod,
    /// Apple TV HD: named as such, with tvOS. Drawn as the box with the
    /// Siri Remote, whose Menu and Play/Pause take it into DFU mode.
    AppleTvRemote,
    /// Apple TV 4K (1st generation): drawn as the box with the cable at its
    /// hidden diagnostics port (its only USB), and the power cord.
    AppleTvCable,
    /// Amazon's Fire TV Stick: no screen and no buttons of its own; it is
    /// started from its boot ROM's download mode.
    FireTvStick,
    /// A Samsung Galaxy phone with lk2nd in its boot partition: started from
    /// lk2nd's fastboot; Android no longer starts.
    Galaxy,
}

impl Model {
    /// Whether this is an Apple TV, which has no screen of its own: its
    /// drawing carries no screen and no glyph.
    pub fn is_apple_tv(self) -> bool {
        matches!(self, Model::AppleTvRemote | Model::AppleTvCable)
    }

    /// Whether the device has a screen of its own: an Apple TV and a Fire
    /// TV Stick have none, so their drawings carry no screen and no glyph.
    pub fn has_screen(self) -> bool {
        !self.is_apple_tv() && self != Model::FireTvStick
    }

    /// Whether the device is started from its boot ROM's download mode,
    /// which it leaves again when no host answers soon: nothing may wait
    /// for the user once it is there (the Fire TV Stick).
    pub fn download_mode(self) -> bool {
        self == Model::FireTvStick
    }
}

/// The DFU button sequence; the tabs on the waiting screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sequence {
    /// Home + Power: iPads with a Home button, iPhone 6s and earlier.
    HomePower,
    /// Volume Down + Side: iPhone 7 and 7 Plus.
    VolumeDownSide,
    /// Volume Up, Volume Down, Side: no Home button, iPhone 8 and later.
    VolumeSequence,
    /// Menu and Play/Pause on the Siri Remote, held while the installer
    /// restarts it from recovery mode: Apple TV HD.
    MenuPlayPause,
    /// No buttons: the installer restarts it from recovery mode and it comes
    /// back in DFU mode by itself, through the diagnostics cable (whose
    /// button, if it has one, is pressed): Apple TV 4K (1st generation).
    Cable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    Supported,
    Unsupported,
}

/// A version of iOS or iPadOS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u16, pub u16, pub u16);

impl Version {
    /// "17.7.1", "16.5" or "15".
    pub fn parse(text: &str) -> Option<Version> {
        let mut parts = text.trim().split('.').map(|p| p.parse::<u16>().ok());
        let major = parts.next()??;
        let minor = parts.next().unwrap_or(Some(0))?;
        let patch = parts.next().unwrap_or(Some(0))?;
        parts.next().is_none().then_some(Version(major, minor, patch))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.2 {
            0 => write!(f, "{}.{}", self.0, self.1),
            patch => write!(f, "{}.{}.{patch}", self.0, self.1),
        }
    }
}

/// What is known of the version a device runs. It says so itself only
/// while iOS runs; in DFU and recovery mode the user is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsVersion {
    Exact(Version),
    /// The user's answer "15 or later".
    AtLeast15,
    /// The user's answer "12 to 14".
    Below15,
    Unknown,
}

/// What gets our helper app running inside iOS, to split the storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Helper {
    Palera1n,
    Checkra1n,
    Dopamine,
    /// As Dopamine, with the Amethyst app (where it fits: the data's routes).
    Amethyst,
    /// Apple's restore ramdisk with our program, started from DFU mode:
    /// iOS itself never starts. Experimental, taken only when named.
    Ramdisk,
}

impl Helper {
    /// Whether the helper is an app signed and installed on the device
    /// while iOS runs (Dopamine, Amethyst), with no round into DFU mode.
    pub fn is_app(self) -> bool {
        matches!(self, Helper::Dopamine | Helper::Amethyst)
    }
}

/// What takes a device from DFU mode to a loader that starts Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    Palera1n,
    Checkra1n,
    Ibss,
}

/// Where one helper works on a device's chip: the version ranges, both
/// ends included; an open end is None.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    /// Taken on this chip only when asked for by name (routes.toml: `named`).
    pub named: bool,
    pub helper: Helper,
    pub versions: Vec<(Version, Option<Version>)>,
}

/// The routes that fit a device's chip, in the data's order of preference
/// (orchard's `routes.toml`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Routes {
    pub access: Vec<Access>,
    pub boot: Vec<Start>,
    /// The device enters kDFU from its own jailbroken iOS: kloader starts a
    /// patched iBSS there (the board data's `[boot] entries` has `kdfu`).
    pub kdfu: bool,
    /// On a board with `kdfu`: a tool of ours starts it from plain DFU mode
    /// as well, with no board of the person's.
    pub from_dfu: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub id: DeviceId,
    /// The catalog's board name, such as `j71b`.
    pub board: String,
    pub name: String,
    pub model: Model,
    pub sequence: Sequence,
    pub support: Support,
    pub os: OsVersion,
    pub routes: Routes,
    /// A 32-bit board (armv7): a system without a 32-bit version is shown
    /// as not available on it, with its reason.
    pub arm: bool,
    /// A11 chip (`t8015`: iPhone 8, 8 Plus, X): palera1n has no SEP exploit
    /// here, so a passcode keeps it from starting the helper (tools#129).
    pub a11: bool,
    /// Whether lockdown reported a passcode (`PasswordProtected`) while the
    /// device ran iOS; `None` when not yet read.
    pub passcode: Option<bool>,
    /// The system takes the whole storage and nothing of the device's own
    /// system is kept (board data `[install] whole_device`): no split, and
    /// the install erases everything after a backup.
    pub whole_device: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbMode {
    Dfu,
    /// DFU mode with the boot ROM already entered (by a board of the
    /// user's, or an earlier tool).
    PwnedDfu,
    Recovery,
    Pongo,
    M1n1,
    Normal,
    /// The install system's receiver (`05ac:4146`).
    Install,
    /// The installed system, booted after the install finished (`05ac:4145`).
    Installed,
}

/// A device seen on USB, and the mode it is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub device: Device,
    pub mode: UsbMode,
}

/// A partition outside iPadOS that the install would erase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partition {
    pub name: String,
    pub filesystem: String,
    pub gb: u32,
}

/// A partition after iPadOS as a screen names it ([`Flow::shown`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionShown {
    /// The system's name where its label is a system orchard's list or
    /// the release names ("omarchy-a": Omarchy A); else the label as it is.
    pub name: String,
    /// The name is a system's, not a label.
    pub system: bool,
    /// A partition that belongs to a system beside its root, such as the
    /// boot partition every install of ours makes (labelled BOOT): no
    /// system of its own, and marked as such.
    pub helper: bool,
}

impl Partition {
    /// The label of the boot partition an install of ours makes beside
    /// the system's root (the install plan's name for it).
    pub const BOOT: &'static str = "BOOT";

    /// Whether this is a system's boot partition, by that label.
    pub fn is_boot(&self) -> bool {
        self.name.trim().eq_ignore_ascii_case(Self::BOOT)
    }
}

/// A system snapshot of iPadOS 12-14 (its update snapshot, or checkra1n's
/// orig-fs), as the companion reports it. Its blocks stay where they are, so
/// it can keep APFS from shrinking. Whenever the companion reports one, the
/// split screens show it: nothing is derived to hide it, and APFS's minimum
/// without it is measured after its removal, never estimated before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldSnapshot {
    pub name: String,
    /// At least what removing it frees, in whole GB (rounded down): the
    /// blocks only it uses, as resize-apfs's engine counted them. None where
    /// the engine didn't count them, or they are under 1 GB: the box then
    /// names no number.
    pub frees_gb: Option<u32>,
    /// It may be removed now (iPadOS neither runs from it nor reverts to it).
    pub removable: bool,
    /// iPadOS runs from it (a stock checkra1n boot): it is renamed and the
    /// device restarted before it can go, which resize-apfs's app does.
    pub runs_from: bool,
    /// Why it can't be removed, in the engine's words, where it can't.
    pub reason: Option<String>,
}

/// Where an install goes on the storage as it is: the largest free space or
/// Linux partition after iPadOS. Every other partition stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Goes {
    /// What the system's own partition gets.
    pub bytes: u64,
    /// The partition it replaces, by its place in [`Layout::outside`].
    pub replaces: Option<usize>,
    /// The boot partition that is there and is used on, likewise; None: a
    /// new one is made.
    pub boot: Option<usize>,
}

/// A layout's figures in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exact {
    /// What iPadOS and the space after it share.
    pub total: u64,
    /// iPadOS's partition now.
    pub ipados: u64,
    /// What iPadOS uses.
    pub used: u64,
    /// What it can't shrink below now: APFS's own minimum.
    pub floor: u64,
}

/// The storage as iPadOS (split) or the install environment (install) reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub total_gb: u32,
    pub ipados_gb: u32,
    /// What iPadOS really uses (APFS's allocated blocks).
    pub ipados_used_gb: u32,
    /// What iPadOS can't shrink below right now (APFS's own minimum), when
    /// that is more than it uses: a snapshot can hold it up. 0 where only
    /// the used space limits it.
    pub ipados_floor_gb: u32,
    /// The same in bytes, where the device told them.
    pub exact: Option<Exact>,
    /// The system snapshot that holds space, if there is one.
    pub snapshot: Option<HeldSnapshot>,
    /// Everything after iPadOS; overwritten by the install.
    pub outside: Vec<Partition>,
    /// The bytes after iPadOS, where they were read off the disk; 0 where
    /// only whole GB are known.
    pub outside_bytes: u64,
    /// What an install does with that space as it is, where it was read off
    /// the disk and there is a place for a system.
    pub goes: Option<Goes>,
    /// The partitions after that space, which no split touches (tvOS's
    /// recovery container): name and bytes.
    pub stays: Vec<(String, u64)>,
}

impl Layout {
    /// What an install on the storage as it is erases: the partition the
    /// system replaces, and no other. Where nothing says where it goes, or
    /// the system takes its partitions in place (a Galaxy), all of them.
    /// A split erases everything in `outside` instead.
    pub fn erased(&self) -> Vec<&Partition> {
        match &self.goes {
            Some(goes) => goes.replaces.and_then(|i| self.outside.get(i)).into_iter().collect(),
            None => self.outside.iter().collect(),
        }
    }
    /// What iPadOS keeps at least: what it uses, or more where APFS can't
    /// shrink that far.
    pub fn ipados_kept_gb(&self) -> u32 {
        self.ipados_used_gb.max(self.ipados_floor_gb)
    }
    /// The figures in bytes; from the whole GB where only those are known.
    pub fn bytes(&self) -> Exact {
        self.exact.unwrap_or_else(|| {
            let gb = |gb: u32| u64::from(gb) * 1_000_000_000;
            Exact { total: gb(self.total_gb), ipados: gb(self.ipados_gb), used: gb(self.ipados_used_gb), floor: gb(self.ipados_kept_gb()) }
        })
    }
    /// The most iPadOS can give up, in whole GB: all but its smallest size
    /// ([`smallest_ipados`]).
    pub fn max_omarchy_gb(&self) -> u32 {
        let exact = self.bytes();
        // The disk's own size is a few blocks short of whole GB.
        ((exact.total + 50_000_000).saturating_sub(smallest_ipados(exact.floor)) / 1_000_000_000) as u32
    }
    /// The smallest size iPadOS can be resized to, in bytes: what it can't
    /// go below now and room to run in ([`smallest_ipados`]); the size it
    /// has always fits. `removing`: its system snapshot goes first. The
    /// floor with a snapshot is where the snapshot's blocks lie and says
    /// nothing of the size without it; what is used without it does, and
    /// the device is asked again once it is gone.
    pub fn least_ipados(&self, removing: bool) -> u64 {
        let exact = self.bytes();
        let held = self.snapshot.as_ref().and_then(|s| s.frees_gb).map_or(0, |gb| u64::from(gb) * GB);
        let needs = if removing { exact.used.saturating_sub(held) } else { exact.floor };
        smallest_ipados(needs).min(exact.ipados)
    }
    /// What the split screens show about the system snapshot, whatever the
    /// room, whenever the companion reports one: remove it now, or (iPadOS
    /// runs from it) restart without it and remove it then, or (neither) why
    /// it stays. None only without a snapshot.
    pub fn snapshot_offer(&self) -> Option<(&HeldSnapshot, SnapshotOffer)> {
        let snapshot = self.snapshot.as_ref()?;
        let offer = if snapshot.removable {
            SnapshotOffer::Remove
        } else if snapshot.runs_from {
            SnapshotOffer::RestartAndRemove
        } else {
            SnapshotOffer::Kept
        };
        Some((snapshot, offer))
    }
    /// Whether the snapshot box offers a way to remove the snapshot (now, or
    /// after a restart without it).
    pub fn offers_snapshot_removal(&self) -> bool {
        matches!(self.snapshot_offer(), Some((_, SnapshotOffer::Remove | SnapshotOffer::RestartAndRemove)))
    }
    pub fn outside_gb(&self) -> u32 {
        self.total_gb - self.ipados_gb
    }
    /// Whether the place an install takes holds the system as it is; where
    /// the space is in several pieces, all of it may and no piece does.
    pub fn goes_in(&self, space: &Space) -> bool {
        self.goes.is_some_and(|goes| goes.bytes >= space.minimum_bytes)
    }
    /// Whether the space after iPadOS, as it is, holds the system, as its
    /// release states the space it needs. In real bytes where they are
    /// known: 9.5 GB reads as 10 GB and is too little for 10 GB.
    pub fn has_room(&self, space: &Space) -> bool {
        match self.outside_bytes {
            0 => self.outside_gb() >= space.minimum_gb(),
            bytes => bytes >= space.needed_bytes(),
        }
    }
}

/// What the installer says when the space outside iPadOS is too small
/// (`State::NotPrepared`): a title and what to do, with the numbers where
/// the install system reported the disk. `name` is the system's name;
/// `lwvm`, a 32-bit device, whose iOS partitions its flash with LwVM.
///
/// On LwVM, iOS takes space that no partition holds back into its Data
/// partition when it restarts (linux#333: an iPad mini 1 on iOS 9.3.6 grew
/// Data and its file system back over 32 GB left free), while a Linux
/// partition survives restarts. So there the room has to be one Linux
/// partition, which the installer splits its boot partition off; in one
/// piece or in several, as iOS makes it.
pub fn no_room_text(env: Option<&Layout>, space: &Space, name: &str, lwvm: bool) -> (String, String) {
    let gb = |bytes: u64| bytes as f64 / GB as f64;
    match env.map(|l| l.outside_bytes).filter(|bytes| *bytes > 0) {
        Some(have) => {
            let (needed, total) = (gb(space.needed_bytes()), env.map(|l| l.total_gb).unwrap_or(0));
            let what = if lwvm {
                format!(
                    "{name} needs {needed:.1} GB outside iPadOS, and iPadOS's partitions leave {:.1} GB of the {total} GB. \
                     iOS takes space that no partition holds back into its Data partition when it restarts, so keep \
                     the room as one Linux partition: shrink Data in iOS, then right away, before iOS restarts, create \
                     one Linux partition over all of the freed space (gptfdisk /dev/rdisk0s1: n, the defaults, type 8300, w). \
                     The installer makes its boot partition from it. Then run again.",
                    gb(have)
                )
            } else {
                format!(
                    "{name} needs {needed:.1} GB outside iPadOS, and iPadOS's partitions leave {:.1} GB of the {total} GB. \
                     Make at least {needed:.1} GB free in iPadOS and leave it unpartitioned: the installer makes its own \
                     partitions there. Then run again (or split the storage with --split, where the installer can).",
                    gb(have)
                )
            };
            ("There isn't enough room outside iPadOS".to_owned(), what)
        }
        None => (
            "Your iPad's storage isn't split yet".to_owned(),
            format!("{name} goes into storage split off from iPadOS. Run again and split the storage first (choose it, or --split)."),
        ),
    }
}

/// What the split screens offer about a system snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotOffer {
    /// iPadOS doesn't run from it: it goes now, without a restart.
    Remove,
    /// iPadOS runs from it: renamed, the iPad restarts without it, and it
    /// goes once the installer's app runs again.
    RestartAndRemove,
    /// It can't go (iPadOS boots or would revert to it, or its metadata
    /// couldn't be read): the box says why, with nothing to press.
    Kept,
}

/// The snapshot box's title (both apps and the terminal installer): with
/// the space it holds at least, where the engine counted it.
pub fn snapshot_title(layout: &Layout) -> String {
    match layout.snapshot.as_ref().and_then(|s| s.frees_gb) {
        Some(gb) => format!("A system snapshot holds at least {gb} GB"),
        None => "A system snapshot holds space".to_owned(),
    }
}

/// The snapshot box's text (both apps).
pub fn snapshot_body(layout: &Layout, offer: SnapshotOffer) -> String {
    match offer {
        SnapshotOffer::Remove => for_device("iPadOS doesn't run from it, so the installer can remove it now, without a restart.").to_owned(),
        SnapshotOffer::RestartAndRemove => {
            for_device("iPadOS runs from it, so it can't be removed while iPadOS is running. The installer can restart your iPad without it, then remove it.").to_owned()
        }
        // The engine's own reason (there is always one for a kept snapshot).
        SnapshotOffer::Kept => layout.snapshot.as_ref().and_then(|s| s.reason.as_deref()).map(str::trim).unwrap_or_default().to_owned(),
    }
}

/// The confirmation before the snapshot goes: title and text (both apps).
/// It promises nothing about the space: APFS's minimum without the snapshot
/// is measured once it is gone.
pub fn snapshot_confirm(offer: SnapshotOffer) -> (&'static str, String) {
    match offer {
        SnapshotOffer::Remove | SnapshotOffer::Kept => ("Remove system snapshot?", for_device("iPadOS then starts without it. It can't be brought back.").to_owned()),
        SnapshotOffer::RestartAndRemove => (
            "Restart and remove the snapshot?",
            for_device("Your iPad restarts without the snapshot, and the installer walks you through starting it again. Then it removes the snapshot. It can't be brought back.").to_owned(),
        ),
    }
}

/// The snapshot box when the iPad refused (both apps): title and text.
pub fn snapshot_failure(layout: &Layout, offer: SnapshotOffer, reason: &str) -> (&'static str, String) {
    let title = match offer {
        SnapshotOffer::Remove | SnapshotOffer::Kept => for_device("Your iPad didn't remove the snapshot"),
        SnapshotOffer::RestartAndRemove => for_device("Your iPad didn't restart"),
    };
    let reason = reason.trim().trim_end_matches('.');
    let body = match layout.snapshot.as_ref().and_then(|s| s.frees_gb) {
        Some(gb) => format!("{reason}. The snapshot still holds {gb} GB."),
        None => format!("{reason}."),
    };
    (title, body)
}

/// 8.21's title and text (the app): what erasing iPadOS means. The
/// terminal (T.16) says the same with its own command for later starts.
pub fn whole_ipad_confirm(layout: &Layout) -> (&'static str, String) {
    (for_device("Use the whole iPad?"), whole_ipad_body(layout, "Orchard Launcher"))
}

/// What erasing iPadOS means, with how later starts go (`launcher`: Orchard
/// Launcher in the app, `orchard launch` in the terminal).
pub fn whole_ipad_body(layout: &Layout, launcher: &str) -> String {
    let total = layout.total_gb;
    let system = system_name();
    for_device(&format!(
        "iPadOS, your apps and your data are erased, and {system} takes all {total} GB. Your iPad then starts only with a computer, through {launcher}. This can't be undone here: to get iPadOS back, restore your iPad with Finder or iTunes."
    ))
    .to_owned()
}

/// The red list's title in 8.21: "iPadOS (16 GB) will be erased".
pub fn whole_ipad_alert_title(layout: &Layout) -> String {
    for_device(&format!("iPadOS ({} GB) will be erased", layout.ipados_gb)).to_owned()
}

/// The device's own word: "iPad", "iPhone", "iPod touch", "Apple TV",
/// "Fire TV Stick" or "Galaxy".
pub fn model_word(model: Model) -> &'static str {
    match model {
        Model::IpadHome | Model::IpadNoHome => "iPad",
        Model::IphoneHome | Model::IphoneNoHome => "iPhone",
        Model::Ipod => "iPod touch",
        Model::AppleTvRemote | Model::AppleTvCable => "Apple TV",
        Model::FireTvStick => "Fire TV Stick",
        Model::Galaxy => "Galaxy",
    }
}

/// The device's own system: "iPadOS", "iOS", "tvOS", "Fire OS" or "Android".
pub fn model_os(model: Model) -> &'static str {
    match model {
        Model::IpadHome | Model::IpadNoHome => "iPadOS",
        Model::IphoneHome | Model::IphoneNoHome | Model::Ipod => "iOS",
        Model::AppleTvRemote | Model::AppleTvCable => "tvOS",
        Model::FireTvStick => "Fire OS",
        Model::Galaxy => "Android",
    }
}

/// What the copy about taking all of a device calls it: "the whole stick".
pub fn whole_word(model: Model) -> &'static str {
    match model {
        Model::FireTvStick => "stick",
        other => model_word(other),
    }
}

/// The storage a whole-device install erases, as its erase list names it
/// ("eMMC" on the Fire TV Stick, whose storage is an eMMC on mtk-sd).
pub fn storage_word(model: Model) -> &'static str {
    match model {
        Model::FireTvStick => "eMMC",
        _ => "storage",
    }
}

/// 11.8f's text: what installing on a device whose own system isn't kept
/// does ([`Device::whole_device`]), the backup first. `system`: the
/// system's name.
pub fn whole_device_body(device: &Device, system: &str) -> String {
    let (os, whole) = (model_os(device.model), whole_word(device.model));
    format!("{os} and its data are erased, and {system} takes the whole {whole}. A backup of the {whole} goes to this computer first.")
}

/// 11.8f's red list's title: "Fire OS (8 GB) will be erased", the size
/// as the install system read it off the device.
pub fn whole_device_alert_title(device: &Device, layout: &Layout) -> String {
    format!("{} ({} GB) will be erased", model_os(device.model), layout.total_gb)
}

/// 11.8f's one row: the device's system, its storage and its size.
pub fn whole_device_row(device: &Device, layout: &Layout) -> (&'static str, &'static str, u32) {
    (model_os(device.model), storage_word(device.model), layout.total_gb)
}

/// 11.8f's approval: the backup is the installer's own, so nothing asks
/// for one.
pub const WHOLE_DEVICE_APPROVE: &str = "I approve these changes.";

/// Why `orchard resize` does nothing on a device whose system takes all of
/// its storage: "Nothing on the Fire TV Stick to resize: Omarchy A takes
/// the whole stick." `system`: the system's name.
pub fn resize_refusal(model: Model, system: &str) -> String {
    format!("Nothing on the {} to resize: {system} takes the whole {}.", model_word(model), whole_word(model))
}

/// The line on the end screen of a device that starts by itself once it
/// is where it belongs (12.3f): "Plug the stick into your TV."
pub fn after_install(model: Model) -> Option<&'static str> {
    match model {
        Model::FireTvStick => Some("Plug the stick into your TV."),
        _ => None,
    }
}

/// Whether the install puts the system where the device's own system had
/// its data, with no backup and no split: a Galaxy's Android data partition.
pub fn replaces_data(model: Model) -> bool {
    matches!(model, Model::Galaxy)
}

/// Whether the install takes the device's own system with it whatever is
/// chosen: all of its storage ([`Device::whole_device`]), or where that
/// system had its data ([`replaces_data`]). Nothing is split on such a
/// device and nothing is left as it is: erasing is its one way onto it.
pub fn takes_own_system(device: &Device) -> bool {
    device.whole_device || replaces_data(device.model)
}

/// What stands over the partitions an install erases, for the device on the
/// cable.
pub fn erases_text() -> &'static str {
    // 6: a Galaxy, whose data partition the system takes (`replaces_data`).
    match device_kind() {
        6 => "Installing erases Android and its data.",
        _ => for_device("Installing erases these partitions. iPadOS and its data stay as they are."),
    }
}

/// What a restart does once `system` is installed, where the device then
/// starts it without the computer; `None` where it has to be started.
pub fn starts_by_itself(model: Model, system: &str) -> Option<String> {
    replaces_data(model).then(|| format!("After a restart your {} starts {system} by itself.", model_word(model)))
}

/// 1.2's muted link for a board that USB shows only in download mode:
/// "Installing on a Fire TV Stick?"
pub fn download_link(device: &Device) -> String {
    format!("Installing on a {}?", model_word(device.model))
}

/// The Found screen's text under "Linux is running": how a device running
/// Linux gets back to where an install starts. A board started from its
/// boot ROM's download mode has no normal start: it is unplugged and
/// plugged back in.
pub fn linux_running_text(model: Model) -> String {
    let word = model_word(model);
    if model.download_mode() {
        format!("To install again, unplug your {word} and plug it back in.")
    } else {
        format!("To install again, shut down Linux and start your {word} normally.")
    }
}

/// 5.23's title: "Put your Fire TV Stick in download mode".
pub fn download_title(device: &Device) -> String {
    format!("Put your {} in download mode", model_word(device.model))
}

/// 5.23's warning in the header, where the way into download mode can
/// harm the device: its title and text.
pub fn download_notice(model: Model) -> Option<(&'static str, &'static str)> {
    match model {
        // The stick's CLK test point is a bare pad: the bring-up unit's
        // tore off, and its eMMC no longer starts (devices/tank).
        Model::FireTvStick => Some(("Protect the CLK pad", "Touch it lightly: if it tears off, the stick won't start again.")),
        _ => None,
    }
}

/// Where an install writes: the one thing about storage the pipeline asks,
/// for every device alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Next to the device's own system, in room a split made (iPads, iPhones).
    Split,
    /// All of the device's storage, its own system erased after a backup
    /// (board data `[install] whole_device`: the Fire TV Stick).
    WholeDevice,
    /// A disk file on this computer (`--disk`): nothing of the device's is written.
    DiskFile,
}

/// The target of an install on `device`; `disk`: into a disk file.
pub fn target(device: &Device, disk: bool) -> Target {
    match (disk, device.whole_device) {
        (true, _) => Target::DiskFile,
        (false, true) => Target::WholeDevice,
        (false, false) => Target::Split,
    }
}

/// 3.9's text under "… couldn't be installed", by what the failed install
/// did to the device. A device whose own system the install erases
/// ([`Device::whole_device`]): installing into a disk file (`disk`), which
/// makes no backup and writes nothing to it, nothing on it was changed;
/// `untouched`, nothing was written; else its backup is on this computer.
/// Every other device: its own system and data weren't touched (the
/// install writes only outside them).
pub fn install_failed_text(device: Option<&Device>, untouched: bool, disk: bool) -> String {
    match device.map(|d| (d, target(d, disk))) {
        Some((d, Target::DiskFile)) if d.whole_device => format!("Nothing on the {} was changed.", model_word(d.model)),
        Some((d, Target::WholeDevice)) if untouched => format!("Nothing was written to the {}.", model_word(d.model)),
        Some((d, Target::WholeDevice)) => format!(
            "Something went wrong while writing it. The backup of the {} is on this computer.",
            whole_word(d.model)
        ),
        Some((d, Target::Split)) if replaces_data(d.model) => {
            "Something went wrong while writing it. Android's data may be erased. Run the install again.".to_owned()
        }
        _ => for_device("Something went wrong while writing it. iPadOS and your data weren't touched.").to_owned(),
    }
}

/// 12.3's words on a restart once the system has the whole iPad
/// ([`Flow::whole_ipad`]), in both apps: no iPadOS is left to start.
pub const RESTART_WITHOUT_IPADOS: &str = "Without iPadOS, your iPad comes up in recovery mode after a restart.";

/// What to do when iPadOS can't spare enough (both apps), where no snapshot
/// box offers its removal already: free space. Only the companion's report
/// decides whether there is a snapshot; nothing is guessed from the numbers.
pub fn no_room_hint(layout: &Layout) -> Option<String> {
    if layout.offers_snapshot_removal() {
        return None;
    }
    Some(for_device("Delete some apps or files on your iPad, then check again.").to_owned())
}

/// Space iPadOS keeps on top of what it needs, to start and run in. The one
/// rule for its smallest size, in every program ([`smallest_ipados`]).
pub const HEADROOM_BYTES: u64 = 500_000_000;

/// The smallest size iPadOS gets where it needs `floor` bytes.
pub fn smallest_ipados(floor: u64) -> u64 {
    floor + HEADROOM_BYTES
}

/// Below this much room the split screen says there is little room (a
/// screen of its own); the system's own recommendation is [`Space`]'s.
pub const RECOMMENDED_OMARCHY_GB: u32 = 32;
/// The boot partition an install makes where there is none (orchard
/// docs/boot-contract.md); the same as `install_plan::BOOT_BYTES`.
pub const BOOT_BYTES: u64 = 512 << 20;
/// What a release that declares no `minimum_bytes` needs in all, the boot
/// partition included (orchard docs/distribution-contract.md).
pub const DEFAULT_NEEDED_BYTES: u64 = 10_000_000_000;
const GB: u64 = 1_000_000_000;

/// The space the chosen system needs, as its release states it (`[install]`
/// `minimum_bytes` and `recommended_bytes`; orchard
/// docs/distribution-contract.md, Space a system needs). Less than the
/// minimum is refused; between the minimum and the recommendation the
/// installer asks before it goes on, and never refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    /// The least the system's root partition can be (the boot partition
    /// comes on top).
    pub minimum_bytes: u64,
    /// The space recommended for the system in all.
    pub recommended_bytes: u64,
}

impl Default for Space {
    /// Until the release is read, and for one that declares nothing: 10 GB
    /// in all, and no recommendation beyond it.
    fn default() -> Space {
        Space::of(None, None)
    }
}

impl Space {
    /// From the release's `minimum_bytes` and `recommended_bytes`, either
    /// of which it may leave out.
    pub fn of(minimum_bytes: Option<u64>, recommended_bytes: Option<u64>) -> Space {
        let minimum_bytes = minimum_bytes.unwrap_or(DEFAULT_NEEDED_BYTES - BOOT_BYTES);
        Space { minimum_bytes, recommended_bytes: recommended_bytes.unwrap_or(0).max(minimum_bytes + BOOT_BYTES) }
    }
    /// What the space after iPadOS must hold: the root and a new boot partition.
    pub fn needed_bytes(&self) -> u64 {
        self.minimum_bytes + BOOT_BYTES
    }
    /// The smallest split, in whole GB (rounded up).
    pub fn minimum_gb(&self) -> u32 {
        self.needed_bytes().div_ceil(GB) as u32
    }
    /// The recommended split, in whole GB (rounded up), never below the minimum.
    pub fn recommended_gb(&self) -> u32 {
        (self.recommended_bytes.div_ceil(GB) as u32).max(self.minimum_gb())
    }
    /// Whether a split of `gb` is below the recommendation: allowed, after
    /// asking.
    pub fn below_recommended(&self, gb: u32) -> bool {
        gb < self.recommended_gb()
    }
}

/// What the screens say of the chosen system's release, once it is read
/// ([`Event::Release`]): no frontend reads the release itself. What else a
/// release states for the screens (that it has no account to set, what
/// "allow this computer in" means for it, that it finishes its own install)
/// belongs here too, each with the rule that reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub name: String,
    pub version: String,
    /// The account user the release creates; the account step asks for its
    /// password. None: the release names none.
    pub account_user: Option<String>,
    /// Whether the release asks for a lock screen PIN.
    pub account_pin: bool,
    /// The started system says when it is ready (the release's ready file):
    /// the end waits for [`Event::SystemReady`].
    pub ready: bool,
    /// The boards the root is for, where it isn't for every board of its
    /// architecture (an image with one device's own kernel). Empty: every
    /// board.
    pub boards: Vec<String>,
    /// The system has no account for the installer to set (`account =
    /// false` under `[install]`): the account's step has no form, and the
    /// flow's account is [`Account::none`].
    pub no_account: bool,
    /// How this computer is let in, where the person allows it.
    pub access: WayIn,
    /// The system brings its own kernel (`base = "none"`): the install
    /// writes it and the device restarts; nothing starts it here.
    pub own_kernel: bool,
}

/// How a system lets this computer in ([`Account::ssh`] allows it).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WayIn {
    /// With this computer's SSH keys.
    #[default]
    Ssh,
    /// By USB debugging, with this computer's adb key.
    Adb,
}

/// Why a system with its own kernel doesn't go into a disk file.
pub fn no_disk_text(system: &str) -> String {
    format!("{system} brings its own kernel, which a disk file on this computer can't start. Install it on the device.")
}

impl ReleaseInfo {
    /// Whether the root is for `board`, as far as `boards` says.
    pub fn has_board(&self, board: &str) -> bool {
        self.boards.is_empty() || self.boards.iter().any(|b| b == board)
    }
}

/// The split chosen against the space the system needs: what a screen
/// shows when it asks before a split below the recommendation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpaceCheck {
    pub chosen_gb: u32,
    pub minimum_gb: u32,
    pub recommended_gb: u32,
    /// Allowed, but the installer asks first ("less than the recommended …").
    pub below_recommended: bool,
}
/// Room iPadOS keeps beyond what it uses, in the suggested split (the hard
/// limit is [`HEADROOM_BYTES`]).
pub const SUGGESTED_BUFFER_GB: u32 = 10;

/// A boot entry, as the launcher lists it; grouped by system, newest kernel first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub kernel: String,
    pub default: bool,
}

/// What must never be shown or written: an Apple ID, a password, a code.
/// Its `{:?}` is `(hidden)`, so a state, event or effect formatted for a
/// log carries none of it; [`Secret::expose`] gives it to where it goes.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Secret {
        Secret(value.into())
    }

    /// The value itself, for the one place it goes (Apple, the device).
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for Secret {
    fn from(value: String) -> Secret {
        Secret(value)
    }
}

impl From<&str> for Secret {
    fn from(value: &str) -> Secret {
        Secret(value.to_owned())
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("(hidden)")
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Account {
    pub username: String,
    pub password: String,
    pub password_again: String,
    pub pin: String,
    pub pin_again: String,
    /// "Allow SSH from this computer": import this computer's keys. For a
    /// system whose way in is USB debugging (`access = "adb"`), that.
    pub ssh: bool,
    /// The release asks for a lock screen PIN (`pin` under `[install.account]`).
    pub pin_asked: bool,
    /// The system has no account for the installer to set (`account = false`
    /// under `[install]`): nothing is asked, and nothing above counts.
    pub none: bool,
}

/// The password and the PIN as `(hidden)`: an account formatted for a log
/// carries neither.
impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hidden = |value: &str| if value.is_empty() { "" } else { "(hidden)" };
        f.debug_struct("Account")
            .field("username", &self.username)
            .field("password", &format_args!("{}", hidden(&self.password)))
            .field("password_again", &format_args!("{}", hidden(&self.password_again)))
            .field("pin", &format_args!("{}", hidden(&self.pin)))
            .field("pin_again", &format_args!("{}", hidden(&self.pin_again)))
            .field("ssh", &self.ssh)
            .field("pin_asked", &self.pin_asked)
            .field("none", &self.none)
            .finish()
    }
}

impl Account {
    /// Ready to install: the PIN counts only where the release asks for one,
    /// and nothing where the system has no account here.
    pub fn valid(&self) -> bool {
        self.none
            || (!self.username.is_empty()
                && self.username.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
                && self.password.chars().count() >= 8
                && self.password == self.password_again
                && (!self.pin_asked || (self.pin.len() == 6 && self.pin.chars().all(|c| c.is_ascii_digit()) && self.pin == self.pin_again)))
    }
}

/// Whether the device's link is up while work runs on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Up,
    /// Unplugged or silent. The work goes on on the device; a replug of the same
    /// device re-attaches without starting over.
    Lost,
}

/// What a round into DFU mode is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Again {
    /// The first split, from Found.
    Prepare,
    /// After a split: install from DFU.
    Install,
    /// The storage is not split yet (skipped by mistake): split it first.
    Split,
    /// The device restarted while splitting; DFU lets the installer look.
    CheckSplit,
    /// The install failed; retry from DFU.
    Retry,
    /// Booting iPadOS with the overlay failed; retry from DFU.
    RetryPrepare,
}

impl Again {
    /// Whether the round ends in the install system (or, in the launcher,
    /// an installed system) rather than in iOS with the helper.
    pub fn installs(self) -> bool {
        matches!(self, Again::Install | Again::Retry)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    // Connect
    /// Nothing is connected yet ("Connect your device").
    Connect,
    Several { devices: Vec<Seen> },
    /// The device isn't supported, or (`not_for`) the system to install
    /// isn't available for it: its name and the list's reason.
    Unsupported { device: Device, not_for: Option<NotFor> },
    /// One device, in `mode`: what comes next follows from the mode, the
    /// device and the Options ([`rules::found`]).
    /// `restart`: the user was asked to restart it normally, for a step
    /// that needs iOS running; the flow goes on by itself once it does.
    Found { device: Device, mode: UsbMode, confirm_skip: bool, restart: bool },
    UsbAccessNeeded,
    // Prepare: split the storage in iPadOS
    /// The restart out of recovery mode, for a helper that needs iOS running.
    Restarting { device: Device, slow: bool },
    /// The helper app is signed and installed (Dopamine, Amethyst): the first try
    /// finds out whether an Apple sign-in is needed.
    HelperInstalling { device: Device },
    HelperSignIn { device: Device, apple_id: Secret, password: Secret, problem: Option<String>, busy: bool },
    HelperCode { device: Device, code: Secret, problem: Option<String>, busy: bool },
    HelperInstallFailed { device: Device, reason: String },
    /// The helper app is on the device: the user turns on Developer Mode,
    /// trusts it and opens it. No time limit; the device restarts in between.
    HelperSteps { device: Device },
    WaitingForIpados { device: Device, slow: bool },
    ChooseSplit { device: Device, layout: Layout, omarchy_gb: u32, approved: bool },
    /// `progress`: how far the shrink has got, once the companion said.
    Splitting { device: Device, omarchy_gb: u32, link: Link, reopened: bool, progress: Option<SplitProgress> },
    SplitDone { device: Device, omarchy_gb: u32 },
    /// The iPad restarted while the storage was being split and no helper
    /// runs on it (8.16 through DFU mode, 8.17 with the helper app, by the
    /// helper in effect): the split continues at the approved size once the
    /// helper is back (`Flow::resume`).
    SplitInterrupted { device: Device, record: SplitRecord },
    /// It restarted at the same step again: the installer stopped (8.19, or
    /// 8.19b with the install offered in the space already free).
    SplitStopped { device: Device, record: SplitRecord },
    // A round into DFU mode
    /// `seen`: the mode the device was last seen in. `recovery`: it is in
    /// recovery mode, with the guided run from there. `again`: an attempt
    /// ended with the device back in iOS. `awaits_start`: it runs iOS (or
    /// Orchard Linux) and nothing pressed sent it on yet (a start that
    /// failed, iOS again mid-round, the command line): Start (Enter) sends
    /// it into recovery mode, and DFU mode entered by hand meanwhile is
    /// taken. `by_hand`: "Skip recovery" was chosen in the Options of the
    /// screen that led here: the device is never sent into recovery mode in
    /// this round, and the screen shows how to enter DFU mode with the
    /// buttons straight from iOS. `started`: Start was pressed with the
    /// device in iOS: in recovery mode its steps wait for Start again
    /// (a press each, so the steps can be read before the countdown).
    DfuAgain { device: Device, why: Again, seen: Option<UsbMode>, recovery: Option<recovery::Run>, again: bool, awaits_start: bool, by_hand: bool, started: bool },
    /// 5.23: the steps into a boot ROM's download mode, for a device that
    /// USB doesn't show before (the Fire TV Stick, opened, its test points
    /// connected). `device` is its board as the data describes it, not seen
    /// yet. Nothing is pressed: once it is there in download mode its
    /// install system starts at once, since the boot ROM leaves download
    /// mode when no host answers soon.
    DownloadSteps { device: Device },
    /// The user brings the device into pwned DFU mode with a board of their
    /// own. `failed`: how often it came back in iOS instead. `left`: it has
    /// left iOS since.
    /// `restarting`: the installer restarts the device normally first, out
    /// of the helper's iOS, where a board can't take it.
    WaitPwned { device: Device, why: Again, failed: u32, left: bool, restarting: bool },
    /// The device runs its own jailbroken iOS and enters kDFU from there:
    /// the installer signs in over the cable as root, copies kloader and the
    /// patched iBSS, and runs kloader. `left`: it has left iOS since.
    /// `problem`: why the last try didn't get there (Retry tries again).
    EnteringKdfu { device: Device, why: Again, left: bool, problem: Option<String> },
    /// iOS's root password, for the sign-in over the cable ("alpine" unless
    /// it was changed). `problem`: why the last one was not taken.
    KdfuPassword { device: Device, why: Again, password: Secret, problem: Option<String> },
    // Install
    CreateAccount {
        device: Device,
        account: Account,
        env: Option<Layout>,
        erase_approved: bool,
        /// The install environment is taking longer than usual.
        slow: bool,
    },
    ConfirmErase { device: Device, account: Account, layout: Layout, approved: bool },
    /// The space outside iPadOS is too small for the system: `env` is the
    /// disk as the install system found it, to say how much there is.
    NotPrepared { device: Device, env: Option<Layout> },
    Installing {
        device: Device,
        percent: u8,
        link: Link,
        /// The image verified: the device finishes by itself, cable or not.
        streamed: bool,
        /// The finishing step the device reported last.
        step: Option<String>,
    },
    InstallFailed { device: Device },
    Starting { device: Device, title: String },
    // Launcher
    /// The user pressed Start: the device is started and what's installed
    /// is read.
    Launching { device: Device },
    ChooseEntry { device: Device, entries: Vec<Entry>, selected: usize },
    NothingInstalled { device: Device },
    // The one app
    /// "Choose a system": which system of orchard's list to install, and
    /// its channel. `mode`: the device's, for Found after it.
    ChooseSystem { device: Device, mode: UsbMode, selected: usize, channel: Channel },
}

/// Starting usbmuxd from the notice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsbmuxdFix {
    /// Asked for; the password prompt is up or it runs.
    Running,
    /// It failed or was cancelled, and why.
    Failed(String),
}

/// usbmuxd not answering while a device running iOS is on USB: the
/// installers say so, with the command that fixes it on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usbmuxd {
    /// Installed but not running; else not installed.
    pub installed: bool,
    /// The command that starts or installs it here, where one is known.
    pub command: Option<String>,
}

impl Usbmuxd {
    /// The notice's title and text.
    pub fn text(&self) -> (&'static str, String) {
        let title = if self.installed { "usbmuxd isn't running" } else { "usbmuxd isn't installed" };
        let body = format!(
            "Orchard reaches your iPad through usbmuxd while it runs iPadOS.{}",
            match &self.command {
                Some(command) => format!(" Run this in a terminal: {command}"),
                None => " Install the usbmuxd package for this computer.".to_owned(),
            }
        );
        (title, body)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The program's own mark behind an answer it sent, counted up: a flow
    /// that has it ([`Flow::told`]) is one the answer has reached. It
    /// changes nothing else.
    Told(u64),
    // User
    /// The launcher never starts an entry by itself (see `Flow::ask_entry`).
    AskEntry,
    Continue,
    /// Found (one app), the launcher's list, Nothing installed: install a
    /// system ("Choose a system" next).
    Install,
    /// Found (one app): start the system installed on the device.
    StartSystem,
    /// orchard's list of systems, read.
    Systems(Vec<System>),
    /// The chosen system's release, read: the space it needs.
    Space(Space),
    /// The chosen system's release, read: what the screens say of it.
    Release(ReleaseInfo),
    /// A release, read for this choice of system and channel: the space it
    /// needs and what the screens say of it, as [`Event::Space`] and
    /// [`Event::Release`] together. Taken only while that is still the
    /// choice: one read for a system or channel chosen before is dropped.
    /// What the runtime sends wherever the system was chosen from the list.
    ReleaseOf { system: Chosen, space: Space, release: ReleaseInfo },
    /// orchard's list couldn't be read (the runtime tries again).
    SystemsFailed(String),
    /// "Choose a system": the system at this place of the list.
    SelectSystem(usize),
    /// "Choose a system": Stable or Dev.
    SetChannel(Channel),
    /// The installer's window shows Welcome first (the terminal doesn't).
    Welcome,
    Skip,
    ConfirmSkip,
    CancelSkip,
    /// The answer to "Which iPadOS is on it?".
    SelectVersion(OsVersion),
    /// "Make room first", in pwned DFU mode.
    MakeRoom,
    /// 1.2's "Installing on a Fire TV Stick?": the steps into download mode
    /// (5.23) for the board of this name, one of [`Flow::download_boards`].
    DownloadSteps(String),
    /// The Options as the dialog leaves them.
    SetOptions(Options),
    /// The Options dialog was closed with Done: what was chosen is fetched.
    OptionsDone,
    EditSignIn { apple_id: Secret, password: Secret },
    EditCode(Secret),
    SetOmarchySize(u32),
    /// The split screen's mark, in bytes: iPadOS is resized to exactly
    /// this ([`Effect::Resize`]). The split in whole GB follows from it,
    /// for every rule on it.
    SetIpadosBytes(u64),
    /// The split screen: the layout's system snapshot goes with the resize
    /// (true), or stays (false). Continue then removes it first (or
    /// restarts without it), and the size approved holds if it still fits.
    MarkSnapshot(bool),
    /// Stop the resize under way (the command line's second Ctrl-C). Only
    /// the ramdisk route can: APFS puts iPadOS back as it was and the
    /// device restarts, said as a split that stopped
    /// ([`Event::SplitRefused`]); where it can't, the resize goes on
    /// ([`Event::SplitCancelFailed`]).
    CancelSplit,
    /// The resize couldn't be cancelled, with why: it goes on on the device.
    SplitCancelFailed(String),
    /// The answer to "Was a passcode set since the last restore?" on the
    /// A11 (`Flow::confirming_a11`): false, never: the round goes on;
    /// true, or not sure: nothing is started.
    ConfirmA11(bool),
    Approve(bool),
    EditAccount(Account),
    SelectEntry(usize),
    Retry,
    /// Back out of a confirmation (the erase dialog).
    Cancel,
    // USB
    Attached { device: Device, mode: UsbMode },
    Detached { id: DeviceId },
    /// The Apple devices on USB when there are others besides the device
    /// being installed on (or several before one is chosen); empty once
    /// there aren't.
    Others(Vec<Other>),
    /// The device at this place of "more than one device" is the one to
    /// work on: the others may stay plugged in ([`Flow::chosen`]).
    ChooseDevice(DeviceId),
    /// What the Linux of ours running on this device calls itself on USB,
    /// for any device on USB (the picker names it); None once it no longer
    /// says. [`Event::Runs`] is the same for the flow's own device.
    RunsOn { device: DeviceId, name: Option<String> },
    /// The picked device is given back while the run waits for it
    /// ([`Flow::awaits_chosen`]): the run is for whichever device is
    /// there, as before the choice, and the runtime tells of them all
    /// again (several: the choice is asked anew).
    ChooseAgain,
    /// The Apple devices on USB beside the run's own, which is named or
    /// was chosen, and that one with them; empty once there are none.
    Beside(Vec<Other>),
    UsbAccessDenied,
    UsbAccessGranted,
    // Work
    IpadosReady { layout: Layout },
    /// Whether a device running iPadOS is on USB but doesn't answer (it
    /// can't be identified, so it isn't shown as found).
    Unresponsive(bool),
    /// An install into a disk file: a file of the name is there already.
    /// The runtime waits for the answer (replace it or make another).
    DiskExists(String),
    /// An install into a disk file goes into this file.
    DiskFile(String),
    /// The Storage question's "a disk file on this computer": the install
    /// goes into a disk file from here on, as a run started with `--disk`
    /// ([`Effect::UseDiskFile`]), and the storage as it is is asked no more.
    /// Taken only where [`Flow::storage_choices`] offers it.
    UseDiskFile,
    /// This device runs its own iOS, not Apple's restore ramdisk (both list
    /// alike on USB, and only the runtime tells them apart). While the
    /// ramdisk is being started on it, that start has failed.
    RunsIos(DeviceId),
    /// The Storage question's "Erase" on a device whose own system the
    /// install takes anyway ([`takes_own_system`]): the answer to the
    /// question, and no approval. What is erased is asked with its word
    /// once the install system has read the storage, as ever.
    TakeDevice,
    /// The install system of this device can't read its internal storage,
    /// with what it said: nothing was written. For a program that settles
    /// the storage itself ([`Options::settles_storage`]) the Storage
    /// question comes back with every row that needs that storage greyed
    /// ([`Flow::storage_unreadable`]); elsewhere it is an install that
    /// failed with nothing written.
    StorageUnreadable { device: DeviceId, why: String },
    /// The install system running on this device has no interface for a
    /// disk file, and none can be added to it as it runs: the device goes
    /// through a fresh start, whose install system has it.
    NoDiskInterface(DeviceId),
    /// The runtime restarts the device's running install system (it can't
    /// serve this install); the device leaves and comes back.
    Restarting(DeviceId),
    /// The device's name for plain ssh (`ssh ipad`), written for the
    /// install that lets this computer sign in.
    SshName(String),
    /// The system just installed and started says it is ready (its
    /// release's ready file is there): the end screen says "is ready".
    SystemReady,
    /// Another program has the device open (its process number and name),
    /// or no longer: a start can't have the device until it lets go.
    UsedBy(Option<(u32, String)>),
    /// usbmuxd doesn't answer while a device running iOS is on USB, or
    /// answers again (None): nothing reaches a device in iOS without it.
    Usbmuxd(Option<Usbmuxd>),
    /// The person asked to start (or install) usbmuxd: the notice's button.
    FixUsbmuxd,
    /// Starting it failed or was cancelled, and why.
    UsbmuxdFixFailed(String),
    /// Another orchard holds the device the flow works on (its lock): the
    /// lock's refusal, or None once this run holds the device it works on.
    LockRefused(Option<String>),
    /// The person asked to quit that program (the notice's link).
    QuitUser,
    /// palera1n sits after checkm8: the device needs its cable plugged in
    /// again at the device (palera1n's "Checkmate?" without the device back).
    BootStalled,
    /// It came back.
    BootResumed,
    /// The exploit didn't take and the device is still in DFU mode: palera1n
    /// runs again, this attempt (2, 3, …).
    StartAttempt(u32),
    /// The log of the start under way, as readable lines (time and
    /// message), for the Details panel, and the tool it is from
    /// ("checkra1n 0.1337.3", "gaster and the patched iBSS").
    StartLog(String, Vec<String>),
    /// palera1n boots iPadOS (its "Booting..."): from here iPadOS starts.
    BootBooting,
    /// Something the start under way says for the person to know (the
    /// ramdisk route: its iOS differs from the installed one, and what to
    /// try if it fails).
    StartNote(String),
    /// macOS holds a device back until Allow is clicked, or no longer does.
    /// Such a device is on USB, though it can't say yet which one it is.
    HeldBack(bool),
    /// The reconnect the flow asked for at this port was not done: other
    /// work holds the device there (or the program acts on no device).
    /// Nothing is said of that device, and nothing asked for it.
    ReconnectSkipped { port: String },
    /// The device has been held back for as long as [`Flow::held_timer`]
    /// said (the runtime's clock): first [`HELD_REPLUG`], after which the
    /// plug put in again is what brings macOS's question back
    /// (`Flow::held_long`), then [`HELD_ALLOW`] in all, after which a run
    /// that waited for Allow goes on without it (`Flow::held_over`).
    HeldLong,
    /// The device has been off USB for [`AWAY_LONG`] while its start is
    /// under way ([`Flow::away_timer`]; the runtime's clock).
    AwayLong,
    /// The companion's connection dropped while the device still runs
    /// iPadOS; the app reconnects by itself.
    CompanionLost,
    /// It is back.
    CompanionBack,
    SplitFinished { ok: bool },
    /// The storage was split exactly so already: nothing is resized, and
    /// SplitFinished follows.
    SplitUnchanged,
    /// How far the running split's shrink has got (the companion's
    /// operation record, every few seconds).
    SplitProgress(SplitProgress),
    /// The companion refused the split or it stopped, with the reason: as
    /// a failed split, and the reason shows on the split screen.
    SplitRefused(String),
    /// The window asks whether to remove the snapshot (true) or no longer
    /// does (false, Cancel).
    AskRemoveSnapshot(bool),
    /// The user approved removing the layout's removable system snapshot
    /// (split screen); the companion's new layout follows as IpadosReady.
    RemoveSnapshot,
    /// The companion didn't remove or rename it, with the reason (split
    /// screen).
    SnapshotRefused(String),
    /// The window asks whether to restart without the snapshot iPadOS runs
    /// from and remove it then (true), or no longer does (false, Cancel).
    AskRestartSnapshot(bool),
    /// The user approved that (split screen): the companion renames it and
    /// the iPad restarts.
    RestartSnapshot,
    /// "Use the whole iPad instead" (true) opens 8.21; Cancel (false) closes it.
    AskWholeIpad(bool),
    /// 8.21's backup approval.
    ApproveWholeIpad(bool),
    /// 8.21's Erase iPadOS: no split; the round into DFU mode for the
    /// install follows, started with iBSS, and the install takes the whole disk.
    UseWholeIpad,
    /// The companion renamed it; the iPad restarts by itself (or the answer
    /// didn't come: the next layout decides).
    SnapshotRenamed,
    EnvReady { layout: Layout },
    /// Stream progress, from the receiver's `stream` events.
    InstallProgress(u8),
    /// How far the backup of a device whose own system the install erases
    /// has got ([`Device::whole_device`]): it goes to this computer before
    /// anything is written.
    BackupProgress(u8),
    /// The stream verified (`Stream` answered `Ok`).
    Streamed,
    /// A finishing step started on the device.
    InstallStep(String),
    /// After a lost link the receiver answered again; its `Info` says
    /// whether the stream was cut off.
    Reconnected { stream_incomplete: bool },
    InstallFinished { ok: bool },
    /// The install failed, with the reason (the device's or the host's): as
    /// a failed install, and the reason shows on 3.9.
    InstallRefused(String),
    /// The same, stopped before anything was written to the device (a
    /// whole-device install, [`Device::whole_device`], that refused at its
    /// check): its system and data are as they were.
    InstallRefusedUntouched(String),
    /// The storage of a running Linux of ours, as it lists it
    /// ([`Effect::ReadStorage`]); None: it couldn't be read. For the
    /// device the flow is about, from a caller that knows it is (the demo's
    /// script); the runtime, which reads on a thread while devices come
    /// and go, says whose it is ([`Event::StorageOf`]).
    StorageRead(Option<Layout>),
    /// The same, of this device: taken only if it is the one asked.
    StorageOf { device: DeviceId, layout: Option<Layout> },
    /// The install system of this device read its storage: as
    /// [`Event::EnvReady`], taken only if it is the device the flow is
    /// about. What the install's worker sends: more than one install
    /// system can be on USB.
    EnvRead { device: DeviceId, layout: Layout },
    /// The install system of this device read the disk file this computer
    /// serves it, not the device's own storage. Each reading is taken only
    /// by the run it fits: this one by an install into a disk file
    /// ([`Flow::disk_install`]), [`Event::EnvRead`] (the device's own
    /// storage) by every other. A reading of the internal storage that
    /// comes after the disk file was chosen is nobody's: nothing is shown,
    /// agreed or approved on it.
    DiskRead { device: DeviceId, layout: Layout },
    /// The same, read as all room under an approval of the whole disk
    /// ([`agreed::Approval::whole`]): taken only while the flow holds that
    /// approval for this device. One that comes late, after the approval
    /// was withdrawn, is nobody's reading.
    EnvReadWhole { device: DeviceId, layout: Layout },
    /// The helper on this device read its storage: as
    /// [`Event::IpadosReady`], taken only if it is the device the flow is
    /// about. What the companion's worker sends.
    IpadosRead { device: DeviceId, layout: Layout },
    /// A device in iOS on USB doesn't say which one it is, as a locked one
    /// (the runtime asked it and got no answer), or None: no such device
    /// any more (it answered, left, or changed its mode). Never one in
    /// another mode, one another orchard holds, or one that answers.
    Silent(Option<SilentAt>),
    /// The reconnect by software of the device at this port is over
    /// ([`Effect::Reconnect`]); `back`: usbmuxd has it again.
    ReconnectEnded { port: String, back: bool },
    /// Something the helper on this device said (how far its split is,
    /// that it ended, that its connection is back): the event, taken only
    /// if that is the device the flow is about, or it is about none yet.
    /// What the companion's worker sends: it can be connected to another
    /// unit than the run's.
    Of(DeviceId, Box<Event>),
    /// The helper on this device read its storage again after its
    /// connection came back, with nobody asking. On the split screen, a
    /// storage that is the same but for what iPadOS uses keeps the size
    /// chosen and its approval where that size still fits; any other is as
    /// [`Event::IpadosRead`], chosen anew.
    LayoutRefreshed { device: DeviceId, layout: Layout },
    /// The resize that was asked to stop ([`Event::CancelSplit`]) gave the
    /// shrink up: iPadOS is as it was and the device restarts. It ends
    /// only the resize it was asked for.
    SplitCancelled,
    /// An install system found with the plan written but no account staged
    /// (the installer stopped before it): ask for the account to go on.
    AccountNeeded,
    EntriesListed(Vec<Entry>),
    /// The device's helper reports a split running that this run didn't
    /// start (the installer was closed during it): watch it again (2.4b).
    SplitRunning { device: Device, omarchy_gb: u32 },
    /// What the iPad's copy of the split's record says, with what the run saw
    /// of the device ([`resume::judge`]), each time it is found running iPadOS.
    SplitChecked(SplitCheck),
    // Assets
    Started,
    AssetReady(Asset),
    AssetFailed(Asset, assets::Cause, String),
    /// [`Event::AssetReady`] and [`Event::AssetFailed`] from a fetch that
    /// knows which asking it answers ([`Assets::asked`], the runtime's):
    /// taken only where that is still the latest one. A fetch that ends
    /// just as its asset is asked for again, for another choice, says
    /// nothing of the new one.
    AssetReadyAt(Asset, u32),
    AssetFailedAt(Asset, u32, assets::Cause, String),
    RetryAssets,
    /// The current wait took longer than usual.
    Timeout,
    /// palera1n or a later stage of the chain failed before the device was up.
    ChainFailed(String),
    /// The user confirmed quitting (the quit dialog).
    Quit,
    /// The launcher: m1n1 took the entry and is starting it (the USB link may go).
    EntryStarted,
    /// The launcher: m1n1 goes on without the computer. It starts the default
    /// system, or shows its boot picker on the device (`picker`).
    StartsByItself { picker: bool },
    /// A command to the device in recovery mode didn't go through, with why.
    RecoveryFailed(String),
    /// What the running Linux of ours calls itself on USB ("Debian"), for
    /// the device the flow is about; None once it runs something else.
    Runs(Option<String>),
    /// The running Linux wants its user's password before it restarts
    /// into recovery mode (`user`; None: it doesn't say whose).
    LinuxNeedsPassword { user: Option<String> },
    /// The restart into recovery mode was sent to the running Linux, and
    /// it took the command: from here it has [`LINUX_RESTART`] to leave
    /// USB (reaching it and asking for its password came before, and
    /// don't count).
    LinuxRestartSent,
    /// The person typed it.
    EditLinuxPassword(Secret),
    /// It is not the password.
    LinuxPasswordRefused,
    /// The running Linux can't be restarted by this computer at all, with
    /// what it said: the buttons do it.
    LinuxRefused(LinuxRefusal, String),
    // The helper app (Dopamine, Amethyst)
    /// Signing the helper app needs an Apple sign-in first.
    HelperNeedsSignIn,
    /// The helper app is on the device (it may have been there, still valid).
    HelperInstalled,
    HelperFailed(String),
    /// Apple asks for the code it sent to the user's devices.
    SignInNeedsCode,
    /// Apple didn't accept the sign-in, or couldn't be reached: the line to show.
    SignInRefused(String),
    CodeRefused(String),
    SignedIn,
    // kDFU from the device's own iOS (kloader)
    /// The user typed iOS's root password.
    EditIosPassword(Secret),
    /// No key of ours signs in as root, and no password was given.
    KdfuNeedsPassword,
    /// iOS didn't take the password, with why.
    KdfuRefused(String),
    /// kloader runs on the device: it leaves iOS within seconds.
    KdfuLaunched,
    /// Getting kloader going didn't work, with why.
    KdfuFailed(String),
}

/// Work for the app to start. Names only; this crate does none of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// The system chosen: its release from now on.
    UseSystem(Chosen),
    /// Read orchard's list of systems.
    FetchSystems,
    BootIpadosWithOverlay(DeviceId),
    StartSplit { omarchy_gb: u32 },
    /// Resize iPadOS to exactly this many bytes ([`Event::SetIpadosBytes`]),
    /// in place of StartSplit's whole GB.
    Resize { ipados_bytes: u64 },
    /// Stop the resize under way, where the helper can (the ramdisk route).
    CancelSplit,
    /// The owner answered for the A11's passcode history: the ramdisk
    /// route may start on it.
    ConfirmA11,
    /// Read the storage of the running Linux of ours on this device
    /// ([`Event::StorageRead`]).
    ReadStorage(DeviceId),
    /// Reconnect the silent device at this port without a hand on the
    /// cable: its hub switches the port off and on, or it is reset where
    /// no hub can ([`Event::ReconnectEnded`]). For that device alone, and
    /// only while it is still silent in iOS and nobody else's.
    Reconnect { port: String },
    /// Continue an interrupted split at exactly this container size (the
    /// approved one, or the size now), if the storage is still the one it was
    /// approved on (`splittable_bytes`); otherwise the companion refuses it.
    ContinueSplit { apfs_bytes: u64, splittable_bytes: u64 },
    /// Remove this system snapshot through the companion, then read the
    /// storage again.
    RemoveSnapshot { name: String },
    /// Rename the system snapshot iPadOS runs from through the companion,
    /// which then restarts the device.
    RenameSnapshot { name: String },
    /// Read iPadOS's storage again ("Check again" after freeing space).
    RefreshLayout,
    BootInstallEnv(DeviceId),
    /// The install goes into a disk file on this computer from here on
    /// ([`Event::UseDiskFile`]): what starts or opens an install system
    /// after this does it for the file.
    UseDiskFile,
    /// Open the install system that runs on this device and read what it
    /// has: held back when it showed up ([`Flow::open_held`]), or asked
    /// for again for a disk file chosen since.
    OpenInstall(DeviceId),
    /// Start transferring the system while the user fills in the account.
    /// Inspect, Plan and stage the layer and firmware: everything but the
    /// account, while the user fills it in.
    PrepareInstall,
    /// Stage the account's secrets, then stream the root image.
    StartInstall(Account),
    /// Stream the root image again from the start, after it was cut off.
    RestartStream,
    ListEntries(DeviceId),
    BootEntry(String),
    RequestUsbAccess,
    Notify(String),
    /// Fetch or build an asset; the board's assets use the device in the state.
    Fetch(Asset),
    /// Restart the iPad through the companion (quitting from the temporary iPadOS).
    RestartIpad,
    Quit,
    /// In recovery mode: set the device to start normally (so a run given up
    /// starts iPadOS rather than staying in recovery, and so checkra1n on A7,
    /// which boots the device's own iBoot, reaches Pongo), as soon as the
    /// device is seen in recovery mode and again before the hold.
    PrepareRecovery(DeviceId),
    /// In recovery mode: restart the device, while the user holds the buttons.
    RestartFromRecovery(DeviceId),
    /// The device that m1n1 holds in its proxy for this run restarts into
    /// its own system: nothing is started after all
    /// ([`Options::leaves_proxy`]).
    LeaveProxy(DeviceId),
    /// Send a device running iOS into recovery mode.
    /// Start (or install and start) usbmuxd, with the password prompt.
    FixUsbmuxd,
    EnterRecovery(DeviceId),
    /// Restart a device running Orchard Linux (a RAM payload or an installed
    /// system) into recovery mode: iBoot's auto-boot off, then a restart.
    RestartLinuxIntoRecovery(DeviceId),
    /// The same, with its user's password, which it asked for.
    RestartLinuxWithPassword { id: DeviceId, password: Secret },
    /// Sign the helper app and install it on the device running iOS.
    InstallHelper(DeviceId),
    /// The same, also where a copy that is still good should be there: the
    /// user asked for it again.
    InstallHelperAgain(DeviceId),
    SignIn { apple_id: Secret, password: Secret },
    SubmitCode(Secret),
    /// Take the helper app off the device again (checkra1n's sessions).
    RemoveHelper(DeviceId),
    /// On a device running its own jailbroken iOS: copy kloader and the
    /// patched iBSS, schedule the wakes and run kloader, so it comes back in
    /// kDFU. `password`: iOS's root password the user typed; None: a key of
    /// ours, else the password given earlier (the command line's).
    EnterKdfu { id: DeviceId, password: Option<Secret> },
}

/// The whole state: the flow's screen state and the asset lane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flow {
    pub state: State,
    /// The last [`Event::Told`]: everything the program sent before it has
    /// reached this flow.
    pub told: u64,
    pub assets: Assets,
    /// The install environment asked to write, but an asset was not ready yet.
    pub write_waiting: bool,
    /// The install was started while the preparation waited: it follows it.
    pub start_waiting: Option<Account>,
    /// palera1n was to boot iPadOS before the overlay was built: it boots
    /// once it is.
    pub boot_waiting: Option<Effect>,
    /// Whether the companion is connected (from the first layout on).
    pub companion: bool,
    /// Why the last split didn't happen, until the user changes the split.
    pub split_problem: Option<String>,
    /// The size iPadOS is resized to, in bytes, where the split screen set
    /// it so ([`Event::SetIpadosBytes`]); None: whole GB (`omarchy_gb`).
    pub split_bytes: Option<u64>,
    /// The layout's system snapshot goes with the resize
    /// ([`Event::MarkSnapshot`]).
    pub snapshot_marked: bool,
    /// The size approved while the marked snapshot is removed: the resize
    /// starts at it once the storage is read again, if it still fits.
    pub split_after_snapshot: Option<u64>,
    /// The storage was split exactly so already ([`Event::SplitUnchanged`]):
    /// nothing was resized. Until the next split.
    pub split_unchanged: bool,
    /// The size marked while the snapshot was marked to go was the
    /// smallest there is: the device's own smallest takes its place once
    /// the snapshot is gone, where the two are within a GB.
    pub split_smallest: bool,
    /// The resize under way is being cancelled ([`Event::CancelSplit`]).
    pub split_cancelling: bool,
    /// "Was a passcode set since the last restore?" is open over Found, on
    /// the A11 ([`Options::asks_passcode_history`]).
    pub confirming_a11: bool,
    /// The device whose owner answered it with "never": not asked again.
    pub a11_confirmed: Option<DeviceId>,
    /// The start of the helper waits for that answer: DFU mode was reached
    /// before the question was asked.
    pub a11_waiting: bool,
    /// The storage of the running Linux of ours the flow is about, as it
    /// lists it ([`Event::StorageRead`]); it goes with the device.
    pub storage: Option<Layout>,
    /// That storage is being read ([`Effect::ReadStorage`]).
    pub reading_storage: bool,
    /// What of the storage was agreed on before the device left its system
    /// ([`Options::settles_storage`]), for the device it was agreed for. Held
    /// against the first layout the install system reads, and gone with it
    /// or with any way back; it never erases anything by itself.
    pub agreed: Option<agreed::Agreement>,
    /// The storage the install system read is what was agreed on: the
    /// account form's storage is not asked again.
    pub agreed_holds: bool,
    /// What the install may do to the device's storage, as its worker is
    /// handed it ([`agreed::Approval`]). The flow's own switches
    /// (`whole_ipad`, a form's `erase_approved`) hold only with it: it is
    /// void off the way to the install and its end, for another device,
    /// and once the start begins again from a choice.
    pub approval: Option<Box<agreed::Approval>>,
    /// What the helper may change of the device's storage, as the
    /// companion's worker is handed it ([`agreed::SplitApproval`]): the
    /// device and the layout a split, a resize or a snapshot's removal was
    /// confirmed on. Void once the split's screens are left.
    pub split_approval: Option<Box<agreed::SplitApproval>>,
    /// The reading whose erase a person approved before it was read again
    /// (an agreed place that held): a form's `erase_approved` stands for
    /// this layout of this device, and for no other reading.
    pub erase_for: Option<Box<(DeviceId, Layout)>>,
    /// The storage the install system read is not what was agreed on:
    /// nothing was erased, and the storage is asked again.
    pub storage_changed: bool,
    /// The boards whose ramdisk starts through Pongo, which takes the first
    /// device it finds (set by the runtime from the catalog); None: not
    /// told, and every board's is taken to ([`Flow::takes_any_device`]).
    pub ramdisk_through_pongo: Option<Vec<String>>,
    /// A device in iOS that doesn't say which one it is, for a program that
    /// reconnects such a device ([`Options::reconnects`]): what is being
    /// done about it or asked of the person ([`Silent`], [`silent_text`]).
    pub silent: Option<SilentDevice>,
    /// The boards whose Touch ID keeps its own calibration in the device's
    /// own system (set by the runtime from the catalog: the chip and the
    /// home button say so): erasing that system takes it along
    /// ([`Flow::touch_id_calibrated`]). None: not told.
    pub touch_id_boards: Option<Vec<String>>,
    /// The device whose running Linux was asked for its storage: asked
    /// once for as long as it runs it.
    pub storage_for: Option<DeviceId>,
    /// The companion is removing the system snapshot (split screen).
    pub removing_snapshot: bool,
    /// The window asks whether to remove it.
    pub confirming_snapshot: bool,
    /// The window asks whether to restart without it and remove it then.
    pub confirming_restart: bool,
    /// The companion is renaming it before the restart.
    pub renaming_snapshot: bool,
    /// Removing the snapshot is approved and waits for the installer's app
    /// to run again after the restart without it. Dropped on a refusal and
    /// whenever the flow leaves the split's way (Start over, Quit).
    pub snapshot_approved: bool,
    /// Why the iPad didn't remove or rename it (the snapshot box).
    pub snapshot_problem: Option<String>,
    /// Why the install failed (3.9).
    pub install_problem: Option<String>,
    /// The failed install wrote nothing to the device
    /// ([`Event::InstallRefusedUntouched`]).
    pub install_untouched: bool,
    /// The account is asked again to continue an install found under way.
    pub resuming: bool,
    /// Another program that has the device open, by process number and name.
    pub used_by: Option<(u32, String)>,
    /// usbmuxd doesn't answer while a device running iOS is on USB.
    pub usbmuxd: Option<Usbmuxd>,
    /// Starting usbmuxd: running (the password prompt is up), or why it failed.
    pub usbmuxd_fix: Option<UsbmuxdFix>,
    /// Another orchard holds the device this run took up: the lock's
    /// refusal as it reads (its message, its hint on a line of its own).
    /// Nothing is done to the device meanwhile; the runtime leaves it to
    /// the other orchard and lists it as in use.
    pub lock_refused: Option<String>,
    /// palera1n waits for the device to be replugged (the dialog shows).
    pub boot_stalled: bool,
    /// palera1n has started booting iPadOS (2.1 instead of 2.1a).
    pub booting: bool,
    /// A device running iPadOS is connected but doesn't answer (1.1's hint).
    pub unresponsive: bool,
    /// An install into a disk file: the file of its name that is there
    /// already, until the answer is in.
    pub disk_exists: Option<String>,
    /// An install into a disk file: the file it goes into.
    pub disk_file: Option<String>,
    /// This run installs into a disk file (`--disk`), from its start (3.9's
    /// text: nothing on the device is written).
    pub disk_install: bool,
    /// The device whose internal storage its install system couldn't read
    /// ([`Event::StorageUnreadable`]): the Storage question greys every row
    /// that needs it, for as long as the run knows this device.
    pub storage_unreadable: Option<DeviceId>,
    /// The device whose start failed while it was in DFU mode
    /// ([`Event::ChainFailed`]): the DFU session the start used is spent.
    /// Seen in DFU mode again, it may only have enumerated anew in that
    /// same session (the exploit's resets do that), so nothing starts by
    /// itself: the round waits for the person. Over once they act on the
    /// round, or the device is seen in any other mode.
    pub dfu_spent: Option<DeviceId>,
    /// The way into DFU mode the person took last in this run was the
    /// buttons alone (true), not the guided one through recovery mode: what
    /// the question about the way stands at when it is asked again (a try
    /// that missed, the next round, a start that failed).
    pub last_by_hand: bool,
    /// The board of a device the install takes whole for which the Storage
    /// question was answered with that ([`Event::TakeDevice`]): not asked
    /// again in this run.
    pub storage_taken: Option<String>,
    /// The install system of this device is on USB and not opened yet: an
    /// install into a disk file needs the system's release for it (the
    /// disk program comes from its install tools). Opened once that is
    /// read ([`Effect::OpenInstall`]); forgotten when the device leaves.
    pub open_held: Option<DeviceId>,
    /// The run restarts this device ([`Event::Restarting`]) until it is back
    /// in another mode: Connect says so instead of asking to plug it in.
    pub restarting: Option<Device>,
    /// The installed system said it is ready (the end screen's title).
    pub system_ready: bool,
    /// The device's name for plain ssh, once the install wrote it; the
    /// address stands in without one.
    pub ssh_name: Option<String>,
    /// The split erases partitions: its confirmation dialog is open.
    pub confirming_split: bool,
    /// "Use the whole iPad?" (8.21) is open over the split screen.
    pub confirming_whole: bool,
    /// Its own "I have a backup and approve these changes."
    pub whole_approved: bool,
    /// The user erased iPadOS (8.21's Erase iPadOS, T.16): the install takes
    /// the whole disk. The way there is the one after a split. Kept through
    /// the round into DFU mode and the install; any way back to iPadOS or the
    /// split drops it.
    pub whole_ipad: bool,
    /// The launcher's chosen entry was handed to m1n1 and is starting.
    pub entry_started: bool,
    /// The device shows m1n1's boot picker: the choice is made there.
    pub picker: bool,
    /// The launcher asks which entry to start even when there is one: a
    /// command that only lists them, or that names the one to start.
    pub ask_entry: bool,
    /// The exploit's attempt under way (0 or 1: the first).
    pub start_attempt: u32,
    /// Why the last start didn't work (palera1n's words), for DFU mode again.
    pub start_problem: Option<String>,
    /// The log of the start under way (Details), and the tool it is from.
    pub start_log: Vec<String>,
    pub start_tool: String,
    /// What the start under way said for the person to know
    /// ([`Event::StartNote`]); it goes with the start's log.
    pub start_note: Option<String>,
    /// macOS holds a device back until Allow is clicked ([`Event::HeldBack`]).
    /// The ports whose silent device was reconnected by software since
    /// usbmuxd last had it: not again before it is listed once more,
    /// whatever was seen of the port in between ([`Event::Silent`]).
    pub reconnect_tried: Vec<String>,
    pub held_back: bool,
    /// It has been held back for [`HELD_REPLUG`]: macOS asks again once
    /// the cable is put in again, and the program says so. Over with the
    /// holding back.
    pub held_long: bool,
    /// It has been held back for [`HELD_ALLOW`]: nothing waits for Allow
    /// any longer ([`Flow::waits_for_allow`]). Over with the holding back.
    pub held_over: bool,
    /// The running Linux took the restart into recovery mode and is still
    /// up [`LINUX_RESTART`] later: the round is the buttons' from here
    /// (its `by_hand`), and the program says that it didn't restart. Over
    /// when the round is, or the device leaves Linux.
    pub linux_stayed: bool,
    /// The restart was sent to the running Linux of this round
    /// ([`Event::LinuxRestartSent`]); over with the round, or when the
    /// device leaves Linux.
    pub linux_restart_sent: bool,
    /// The files that failed while no step waited for them
    /// ([`Options::quiet_fetches`]; the ramdisk route's in every program):
    /// nothing is said of them, and each is fetched again once a step
    /// waits for it.
    pub quiet_failed: Vec<Asset>,
    /// The device has been off USB for [`AWAY_LONG`] during its start; over
    /// once it is back, or the start is.
    pub away_long: bool,
    /// Every Apple device on USB while more than the one being installed on
    /// is (the installer refuses to go on); empty otherwise.
    pub others: Vec<Other>,
    /// The device picked among several ([`Event::ChooseDevice`]): the run
    /// is for it from then on, as for one named when it started; the
    /// runtime tells the flow of no other.
    /// It stays the run's when it goes off USB, also on Found (it
    /// restarts, it is plugged in elsewhere): only the person gives it
    /// back ([`Event::ChooseAgain`], or leaving).
    pub chosen: Option<DeviceId>,
    /// The picked device as it was when it was picked, for the screen
    /// that waits for it ([`Flow::awaits_chosen`]).
    pub chosen_device: Option<Box<Device>>,
    /// The wait for devices on USB that have yet to say which ones they
    /// are is over ([`DEVICES_READ`]): the picker lists what is known.
    pub devices_waited: bool,
    /// What each running Linux of ours on USB calls itself
    /// ([`Event::RunsOn`]), for the picker.
    pub running: Vec<(DeviceId, String)>,
    /// The Apple devices on USB beside the run's own, named or chosen
    /// ([`Event::Beside`]). They are in the way only of a tool that takes
    /// the first device it finds ([`Flow::takes_any_device`]).
    pub beside: Vec<Other>,
    /// Starts of the device held back while other devices are on USB; they
    /// go once those are gone, if the flow still waits for them.
    pub held: Vec<Effect>,
    /// What the user chose in the Options.
    pub options: Options,
    /// The device last seen on USB that the flow could be about, and its mode.
    pub at: Option<(DeviceId, UsbMode)>,
    /// The Welcome screen is up, until Get started.
    pub welcome: bool,
    /// Why the device couldn't be sent into recovery mode (locked, or it
    /// hasn't trusted this computer): shown until it gets there.
    pub enter_problem: Option<String>,
    /// What the running Linux of ours calls itself on USB ([`Event::Runs`]).
    pub runs: Option<String>,
    /// The running Linux asks for its user's password before it restarts
    /// into recovery mode: the question over the round's screen.
    pub linux_password: Option<LinuxPassword>,
    /// The running Linux can't be restarted by this computer, and the
    /// round's by-hand steps took over: why ([`linux_refusal_text`]);
    /// what it said itself is `enter_problem`.
    pub linux_refusal: Option<LinuxRefusal>,
    /// tvOS couldn't be reached on a device that enters DFU mode through its
    /// cable (Sequence::Cable): the round shows the power cord steps (out
    /// and back in, the cable connected) until it ends.
    pub power_cord: bool,
    /// The buttons' steps of a round (`by_hand`), counted down: the run
    /// with the buttons alone, once Start began it or a try of it failed
    /// ([`recovery::Hand`]). None: nothing counts (the window, whose list
    /// is read and followed at the person's own pace).
    pub hand: Option<recovery::Hand>,
    /// The one app (the window): Found asks whether to install or start a
    /// system, and the system to install is chosen in the flow. False: the
    /// program decides (the terminal's commands).
    pub one_app: bool,
    /// What the user chose on Found in the one app.
    pub app: Option<App>,
    /// orchard's list of systems, once read (one app).
    pub systems: Vec<System>,
    /// Why it couldn't be read, while the runtime tries again.
    pub systems_problem: Option<String>,
    /// The system a link names (install.sh --system): the list shows only it.
    /// The terminal's too (`orchard install NAME`): taken as the list comes
    /// in, with no question but its version where it has several.
    pub only_system: Option<String>,
    /// The terminal asks which system to install, in the flow: "Choose a
    /// system" opens once the device is known, with no Install or Start
    /// before it (running the command is that choice). Without the one app.
    pub asks_system: bool,
    /// The terminal's system is settled: chosen on the list, or named and
    /// taken. Until then no step that needs it goes on.
    pub system_chosen: bool,
    /// The channel a link names, as "Choose a system" starts.
    pub channel: Option<Channel>,
    /// The system chosen on "Choose a system" (or ahead of it: the selected
    /// system's first channel, fetched while the user decides).
    pub system: Option<Chosen>,
    /// The orchard was given (ORCHARD_VERSION, --orchard): a channel's own
    /// doesn't replace it.
    pub orchard_pinned: bool,
    /// The runtime reads the iPad's copy of the split's record whenever it
    /// finds it running iPadOS ([`Event::SplitChecked`]): Continue on Found
    /// waits for that answer.
    pub split_checks: bool,
    /// The last answer, for the device as it is now (None: not read yet).
    pub split_check: Option<SplitCheck>,
    /// Continue was pressed on Found before the answer came: it goes on with it.
    pub continue_waiting: bool,
    /// An interrupted split to continue once the helper answers again.
    pub resume: Option<Resume>,
    /// The split under way continues one that a restart interrupted (8.18):
    /// the size iPadOS shrinks to, in GB.
    pub continuing: Option<u32>,
    /// The space the chosen system needs, from its release
    /// ([`Event::Space`]); 10 GB until it is read.
    pub space: Space,
    /// The chosen system's release, once read ([`Event::Release`]); None
    /// again from another choice until that one's is read.
    pub release: Option<ReleaseInfo>,
    /// The device left USB from a Found screen whose Continue would have
    /// restarted it into recovery mode: put into DFU mode by hand from
    /// there, it goes on as Continue would have, from DFU mode.
    pub left_for_dfu: Option<Device>,
    /// What an install system found running said before a system was
    /// chosen (the one app, started or reopened while it ran): given again
    /// once one is, since nothing of a system is fetched until then.
    pub after_system: Option<Event>,
    /// The device `after_system` was said of: given again only to that
    /// device, and dropped when it leaves USB or another is the flow's.
    pub after_system_for: Option<DeviceId>,
    /// The device whose install system this run started for a disk file
    /// (its start went out while [`Flow::disk_install`] held): one found
    /// running has none of this. An install system started for the file
    /// that still takes none is a failure, not another round.
    pub disk_started: Option<DeviceId>,
    /// The boards that USB shows only in their boot ROM's download mode,
    /// as the data describes them (set by the runtime from the catalog):
    /// Connect offers their steps into it (1.2's link, 5.23).
    pub download_boards: Vec<Device>,
    /// The backup before a whole-device install, in percent, while it runs.
    pub backup: Option<u8>,
    /// The account given in this run, with the device it is for. A start
    /// that didn't work goes into DFU mode again and back to the account
    /// form, which opens with it: nobody answers twice, and the command
    /// line, which asks once, goes on with it.
    pub answered: Option<(Device, Account)>,
}

/// A device in iOS on USB that doesn't say which one it is, as the runtime
/// sees it ([`Event::Silent`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SilentAt {
    /// Where it is on USB.
    pub port: String,
    /// What USB calls it ("iPhone", "iPad"), where it says.
    pub product: Option<String>,
    /// This computer's usbmuxd answers and doesn't have it, and didn't a
    /// moment before either: it gave up on the device (as the Mac's does
    /// on one that stays locked for some minutes), and no unlocking is
    /// heard before it is plugged in again.
    pub dropped: bool,
}

/// What is done about a silent device, or asked of the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Silent {
    /// It is being reconnected by software.
    Reconnecting,
    /// "Unlock your iPad and tap Trust."
    Unlock,
    /// The reconnect didn't bring it back: "Unlock your iPad, then unplug
    /// the cable at the iPad and plug it back in."
    Replug,
}

/// The silent device the flow knows of ([`Flow::silent`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SilentDevice {
    pub port: String,
    pub product: Option<String>,
    pub what: Silent,
    /// A reconnect was tried since usbmuxd last gave up on it: once each
    /// time it is given up on, not again while it stays so.
    pub tried: bool,
}

impl SilentDevice {
    /// The device's word: "iPhone", "iPod", else "iPad".
    pub fn word(&self) -> &str {
        self.product.as_deref().map(str::trim).filter(|p| matches!(*p, "iPhone" | "iPod")).unwrap_or("iPad")
    }

    /// What the person is told (None while it is reconnected: nothing to
    /// do), and the line that waits under it.
    pub fn text(&self) -> (Option<String>, String) {
        let word = self.word();
        match self.what {
            Silent::Reconnecting => (None, format!("Reconnecting your {word}")),
            Silent::Unlock => (Some(format!("Unlock your {word} and tap **Trust**.")), format!("Waiting for your {word}")),
            Silent::Replug => (Some(format!("Unlock your {word}, then unplug the cable at the {word} and plug it back in.")), format!("Waiting for your {word}")),
        }
    }
}

/// The password a running Linux of ours asks for before this computer may
/// restart it into recovery mode (sudo's): the question over the round's
/// screen, as iOS's root password is asked for kDFU.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinuxPassword {
    /// Whose it is, where the system says.
    pub user: Option<String>,
    pub password: Secret,
    /// Why the last one was not taken.
    pub problem: Option<String>,
    /// It is being tried.
    pub busy: bool,
}

/// What the password question says when the system didn't take it.
pub const NOT_THE_PASSWORD: &str = "That's not the password";

/// Why this computer can't restart a running Linux of ours into recovery
/// mode, so that the buttons do it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxRefusal {
    /// No key of this computer signs in to it.
    SignIn,
    /// It doesn't let its user restart it (sudo refused, whatever the password).
    NotAllowed,
    /// The restart itself didn't go (iBoot's settings, the reboot).
    Restart,
}

/// What a frontend says of a [`LinuxRefusal`]; `name`: what the system
/// calls itself ("Debian").
pub fn linux_refusal_text(refusal: LinuxRefusal, name: &str) -> String {
    match refusal {
        LinuxRefusal::SignIn => format!("This computer can't sign in to {name}, so the buttons restart it."),
        LinuxRefusal::NotAllowed => format!("{name} doesn't let this computer restart it, so the buttons do."),
        LinuxRefusal::Restart => format!("{name} couldn't restart into recovery, so the buttons do it."),
    }
}

/// A system's channel, by the name the system gives it. The name says
/// nothing about the build behind it: orchard's list does (`from`), so one
/// system's "stable" can be what another calls "edge".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Channel {
    name: &'static str,
    /// The newest build of the system's main; else its latest release.
    newest: bool,
}

/// The names of the lists that give no `from`.
#[allow(non_upper_case_globals)]
impl Channel {
    pub const Stable: Channel = Channel { name: "stable", newest: false };
    pub const Dev: Channel = Channel { name: "dev", newest: true };
    pub const Edge: Channel = Channel { name: "edge", newest: true };
}

/// Where nothing else was asked for. A system without it gets its first
/// channel ([`System::pick`]).
impl Default for Channel {
    fn default() -> Channel {
        Channel::Edge
    }
}

impl Channel {
    /// The channel called NAME (lowercase letters, digits, dots and dashes),
    /// and whether it is the newest build of main.
    pub fn new(name: &str, newest: bool) -> Option<Channel> {
        let plain = !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.'));
        plain.then(|| Channel { name: kept(name), newest })
    }

    /// The one a person or a link names. What is behind it only the system
    /// it is picked from says ([`System::named`]).
    pub fn parse(text: &str) -> Option<Channel> {
        match text.trim() {
            "dev" => Some(Channel::Dev),
            "edge" => Some(Channel::Edge),
            name => Channel::new(name, false),
        }
    }

    pub fn name(self) -> &'static str {
        self.name
    }

    /// Whether it is the system's newest build of main.
    pub fn is_newest(self) -> bool {
        self.newest
    }

    /// The same name; dev and edge stand in for each other, as links and
    /// scripts written before a system renamed its own say either.
    pub fn same(self, other: Channel) -> bool {
        let either = |c: Channel| matches!(c.name, "dev" | "edge");
        self.name == other.name || (either(self) && either(other))
    }
}

/// A channel's name for as long as the program runs: lists hold few.
fn kept(name: &str) -> &'static str {
    static NAMES: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(known) = names.iter().find(|known| **known == name) {
        return known;
    }
    let new: &'static str = Box::leak(name.to_owned().into_boxed_str());
    names.push(new);
    new
}

/// A system that isn't available for a device: its name and why (orchard's
/// list, `unavailable`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotFor {
    pub system: String,
    pub why: String,
}

/// Where a system can't be installed, and why: orchard's list gives each
/// architecture a system lacks its line (`unavailable = { armv7 = "…" }`).
/// None: it runs there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unavailable {
    /// On the 64-bit boards (aarch64).
    pub aarch64: Option<String>,
    /// On the 32-bit boards (armv7).
    pub armv7: Option<String>,
}

impl Unavailable {
    /// Whether it says nothing: the system runs on every board.
    pub fn none(&self) -> bool {
        self.aarch64.is_none() && self.armv7.is_none()
    }

    /// Why not on a 32-bit (`arm`) or a 64-bit board, if not.
    pub fn why(&self, arm: bool) -> Option<&str> {
        if arm { self.armv7.as_deref() } else { self.aarch64.as_deref() }
    }

    /// The short tag a list shows where it isn't available (`64-bit only`):
    /// the architecture it has, else that it has none. The reason is too
    /// long for a row.
    pub fn tag(&self, arm: bool) -> Option<&'static str> {
        self.why(arm)?;
        Some(match (self.aarch64.is_none(), self.armv7.is_none()) {
            (true, _) => "64-bit only",
            (_, true) => "32-bit only",
            _ => "not available",
        })
    }
}

/// A system the app offers (orchard's list).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct System {
    pub id: String,
    pub name: String,
    /// At least one; the first is the one the app starts with.
    pub channels: Vec<Offer>,
    /// Ids it had before (`formerly` in the list): they still find it, and
    /// its `id` is what is shown and recorded from then on.
    pub formerly: Vec<String>,
    /// The architectures it has no version for, each with its reason.
    pub unavailable: Unavailable,
}

/// One of a system's channels, and the orchard its devices get and keep
/// following with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub channel: Channel,
    pub orchard: Orchard,
    /// What it is shown as: the list's `title`, else its name, capitalised.
    pub title: String,
    /// What the system says about it, where it does (`description`).
    pub description: Option<String>,
}

impl Offer {
    pub fn new(channel: Channel, orchard: Orchard) -> Offer {
        let mut title = channel.name().to_owned();
        title[..1].make_ascii_uppercase();
        Offer { channel, orchard, title, description: None }
    }
}

impl System {
    /// Why it can't be installed on `device`, if it can't: its line for the
    /// device's architecture.
    pub fn unavailable_on(&self, device: &Device) -> Option<&str> {
        self.unavailable.why(device.arm)
    }

    /// Whether `id` names it: its id, or one it had before.
    pub fn is(&self, id: &str) -> bool {
        self.id == id || self.formerly.iter().any(|f| f == id)
    }

    /// Its own channel for the one asked for, if it has it.
    pub fn named(&self, wanted: Channel) -> Option<Channel> {
        let all = || self.channels.iter().map(|o| o.channel);
        all().find(|c| c.name() == wanted.name()).or_else(|| all().find(|c| c.same(wanted)))
    }

    /// `wanted` where it has it (under the system's own name for it), else
    /// its first channel.
    pub fn pick(&self, wanted: Option<Channel>) -> Channel {
        wanted.and_then(|w| self.named(w)).or_else(|| self.channels.first().map(|o| o.channel)).unwrap_or_default()
    }

    /// The orchard of its `channel` (dev where it says nothing).
    pub fn orchard_of(&self, channel: Channel) -> Orchard {
        let own = self.pick(Some(channel));
        self.channels.iter().find(|o| o.channel == own).map(|o| o.orchard.clone()).unwrap_or_default()
    }
}

/// The system chosen to install, and its channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chosen {
    pub id: String,
    pub channel: Channel,
}

/// How copy names the app: "The installer" or "Orchard" (the launcher).
pub fn app_name(app: App) -> &'static str {
    match app {
        App::Installer => "The installer",
        App::Launcher => "Orchard",
    }
}

/// The title of the screen (and the CLI's line) while more than one Apple
/// device is on USB.
pub const SEVERAL_TITLE: &str = "More than one device connected";

/// An Apple device on USB, as the "more than one device" screen lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Other {
    pub name: String,
    /// What it runs: dfu, recovery, ios, pongo, m1n1, linux.
    pub mode: String,
    /// Other work holds it (its lock): the program, such as `orchard
    /// load`, or nothing where that is not known. None: nobody does.
    pub held_by: Option<String>,
}

/// What the screen says when nothing is connected but devices that other
/// work holds: there is nothing to unplug, only to wait for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InUse {
    pub title: &'static str,
    pub hint: String,
}

impl Flow {
    /// The words for devices in use, when that is all there is: the run
    /// works on none, and every device connected is held by other work.
    pub fn in_use(&self) -> Option<InUse> {
        if self.state.working().is_some() || self.others.is_empty() || self.others.iter().any(|o| o.held_by.is_none()) {
            return None;
        }
        let one = self.others.len() == 1;
        let mut programs: Vec<&str> = self.others.iter().filter_map(|o| o.held_by.as_deref()).filter(|p| !p.is_empty()).collect();
        programs.dedup();
        let who = match programs.as_slice() {
            [program] => (*program).to_owned(),
            _ => "Another Orchard program".to_owned(),
        };
        Some(InUse {
            title: if one { "This device is in use" } else { "These devices are in use" },
            hint: format!("{who} is working on {}. This goes on when it has finished.", if one { "it" } else { "them" }),
        })
    }

    /// Whether the app refuses to go on because other Apple devices are on
    /// USB: from waiting for DFU mode up to the install system (the install
    /// itself runs over its own connection), or in the launcher up to the
    /// installed system starting.
    pub fn refusing(&self) -> bool {
        use State::*;
        !self.in_the_way().is_empty()
            && matches!(
                self.state,
                Connect
                    | Several { .. }
                    | Unsupported { .. }
                    | Found { .. }
                    | Restarting { .. }
                    | WaitingForIpados { .. }
                    | SplitDone { .. }
                    | DfuAgain { .. }
                    | WaitPwned { .. }
                    | EnteringKdfu { .. }
                    | KdfuPassword { .. }
                    | NotPrepared { .. }
                    | InstallFailed { .. }
                    | CreateAccount { env: None, .. }
                    | Launching { .. }
                    | ChooseEntry { .. }
                    | NothingInstalled { .. }
            )
    }

    /// The devices that keep the app from going on, as its screen lists
    /// them: every Apple device on USB while the run is for none of them
    /// in particular; for a device named or chosen, the ones beside it
    /// while the tool that starts it next takes the first device it finds.
    pub fn in_the_way(&self) -> &[Other] {
        if !self.others.is_empty() {
            &self.others
        } else if self.takes_any_device() {
            &self.beside
        } else {
            &[]
        }
    }

    /// Whether the start of the install system (or, in the launcher, of an
    /// installed one) is addressed to the device itself: the ibss route
    /// (gaster's worker matches the ECID, chip and board, and everything
    /// after it goes to the device's port), and a boot ROM's download mode,
    /// taken by the device's own session.
    fn own_start(&self) -> bool {
        self.state.device().is_some_and(|d| rules::start(&self.options, d, false) == Some(Start::Ibss) || d.model.download_mode())
    }

    /// Whether the helper's start is addressed to the device itself:
    /// checkra1n's start of iOS, which waits by itself for the devices
    /// checkra1n could take (access_checkra1n::start_ios); and the ramdisk
    /// route's on a chip whose ramdisk the patched iBSS starts (gaster's
    /// worker matches the device). Through Pongo it is not: what brings a
    /// device there takes the first one it finds
    /// ([`Flow::ramdisk_through_pongo`]; not told, every board's is taken
    /// to go that way).
    fn own_helper(&self) -> bool {
        match self.helper() {
            Some(Helper::Checkra1n) => true,
            Some(Helper::Ramdisk) => match (&self.ramdisk_through_pongo, self.state.device()) {
                (Some(boards), Some(device)) => !boards.contains(&device.board),
                _ => false,
            },
            _ => false,
        }
    }

    /// Whether the tool that starts the device next, or is starting it,
    /// takes the first device it finds instead of this one: palera1n and
    /// checkra1n as boot routes, and palera1n's start of the helper and the
    /// ramdisk's where it goes through Pongo. From the round into DFU mode
    /// until the start is over; before that nothing of theirs runs.
    /// Where it holds, other devices have to be unplugged, and only there:
    /// the screens ask for it by this (with [`Flow::in_the_way`]).
    pub fn takes_any_device(&self) -> bool {
        match &self.state {
            State::WaitingForIpados { .. } => !self.own_helper(),
            State::DfuAgain { why, .. } if !why.installs() => !self.own_helper() && !self.helper().is_some_and(Helper::is_app),
            State::DfuAgain { .. } | State::WaitPwned { .. } | State::CreateAccount { env: None, .. } | State::Launching { .. } => !self.own_start(),
            _ => false,
        }
    }

    /// Whether the A11's question is still to be answered for the device
    /// the flow is about ([`rules::asks_passcode_history`]): nothing of
    /// palera1n's or the ramdisk route's starts before.
    pub fn asks_a11(&self) -> bool {
        self.state.device().is_some_and(|d| rules::asks_passcode_history(&self.options, d) && self.a11_confirmed.as_ref() != Some(&d.id))
    }

    /// Whether a held start of the device still applies: the flow still
    /// waits for what it starts.
    fn starting(&self, app: App) -> bool {
        match app {
            App::Installer => matches!(self.state, State::WaitingForIpados { .. } | State::CreateAccount { env: None, .. }),
            App::Launcher => matches!(self.state, State::Launching { .. }),
        }
    }

    /// Whether the flow waits for a start it handed to the device's tools
    /// (gaster's entry into the boot ROM and what follows it), in either
    /// app: the installer's start of iPadOS or of its install system, the
    /// launcher's start of m1n1.
    pub fn start_under_way(&self) -> bool {
        matches!(self.state, State::WaitingForIpados { .. } | State::CreateAccount { env: None, .. } | State::Launching { .. })
    }

    /// Whether the step from `before` to this flow left a start under way
    /// (given up, gone on, the user's Back or Quit): a tool still running
    /// for it works on a device the flow no longer waits for, and is
    /// stopped (orchard#943: gaster went on against the restarted iPad
    /// until its time limit).
    pub fn left_start(&self, before: &Flow) -> bool {
        before.start_under_way() && !self.start_under_way()
    }

    /// What a step knows besides the state.
    /// Which program's flow runs: the user's choice in the one app, the
    /// launcher's for a device found in DFU mode before one (Continue
    /// starts what is installed), else the program's.
    pub fn app_for(&self, program: App) -> App {
        if let Some(app) = self.app {
            return app;
        }
        // A link names its system: it installs it.
        if self.one_app && self.only_system.is_some() {
            return App::Installer;
        }
        if self.one_app && matches!(self.state, State::Found { mode: UsbMode::Dfu | UsbMode::PwnedDfu, .. }) {
            return App::Launcher;
        }
        program
    }

    /// Whether Found asks Install or Start a system (the one app, before
    /// the user chose), in any mode: installing from DFU mode is as valid
    /// as starting what's installed (into a split made before, or the
    /// split's round through iPadOS from there); there the window offers
    /// Start and Install a new system. A link's Found offers Continue alone
    /// (into "Choose a system" with its system).
    pub fn asks_install_or_start(&self) -> bool {
        // Not a device that only starts from pwned DFU mode, in plain DFU
        // mode: nothing starts from there (Found says to restart it).
        self.one_app
            && self.app.is_none()
            && matches!(&self.state, State::Found { device, mode, .. } if !(*mode == UsbMode::Dfu && device.routes.needs_pwned()))
    }

    /// Whether the terminal's system is still to be settled in the flow:
    /// it asks for one, or named one that the list has yet to bring.
    pub fn system_open(&self) -> bool {
        !self.one_app && !self.system_chosen && (self.asks_system || self.only_system.is_some())
    }

    /// Whether what installing needs of a system is still missing: in the
    /// one app none is chosen; on the terminal it isn't settled.
    fn needs_system(&self) -> bool {
        if self.one_app { self.system.is_none() } else { self.system_open() }
    }

    /// The system the list shows selected on "Choose a system", and the
    /// channel: the one chosen before (or a link's), else its first.
    fn system_start(&self, device: &Device) -> (usize, Channel) {
        let chosen = self.system.as_ref().and_then(|c| self.systems.iter().position(|s| s.id == c.id));
        let at = chosen.or_else(|| self.first_available(device)).unwrap_or(0);
        let wanted = self.system.as_ref().map(|c| c.channel).or(self.channel);
        (at, self.channel_of(at, wanted))
    }

    /// The first asset that failed for good, for the error the app shows
    /// with Try again. Not while "Choose a system" is up: what failed there
    /// was fetched ahead for a choice not made yet, and the error over the
    /// list would keep the user from choosing another channel or system.
    /// Continue with that choice shows it.
    ///
    /// Never the ramdisk route's files: they are fetched ahead of a start
    /// that fetches what it lacks itself, and says itself why it can't.
    pub fn failed_asset(&self) -> Option<(assets::Asset, Cause, &str)> {
        if matches!(self.state, State::ChooseSystem { .. }) {
            return None;
        }
        self.failed_among(&assets::ALL)
    }

    /// The first of `assets` that failed and is the person's to hear of:
    /// not the ramdisk route's files, and not one that failed quietly.
    fn failed_among(&self, assets: &[Asset]) -> Option<(assets::Asset, Cause, &str)> {
        assets.iter().filter(|a| **a != Asset::Ramdisk && !self.quiet_failed.contains(a)).find_map(|&a| match self.assets.get(a) {
            AssetState::Failed(cause, reason) => Some((a, *cause, reason.as_str())),
            _ => None,
        })
    }

    /// The files the present step waits for: the start under way can't go
    /// on without them, or the install can't be written. Empty wherever
    /// the run goes on without any (a question, a round into DFU mode, a
    /// resize): what is fetched meanwhile is fetched ahead.
    pub fn step_waits_for(&self) -> Vec<Asset> {
        let mut waits: Vec<Asset> = match &self.state {
            State::WaitingForIpados { .. } if self.helper() == Some(Helper::Ramdisk) => vec![Asset::Palera1n, Asset::Ramdisk],
            State::WaitingForIpados { .. } => vec![Asset::Palera1n, Asset::Overlay],
            State::CreateAccount { .. } | State::Installing { .. } => {
                vec![Asset::Palera1n, Asset::Chain, Asset::RootImage, Asset::PlatformLayer, Asset::Firmware, Asset::KernelPackage]
            }
            State::Launching { .. } => vec![Asset::Palera1n, Asset::Chain],
            // The system's release is read with its root: what these ask
            // (its name, the space it needs) waits for that, not for the
            // root itself.
            State::Found { .. } | State::DownloadSteps { .. } if self.release.is_none() => vec![Asset::RootImage],
            _ => Vec::new(),
        };
        // A start or a write held back until its files are here.
        let held: &[Asset] = match (self.boot_waiting.is_some(), self.write_waiting || self.start_waiting.is_some()) {
            (true, _) => &[Asset::Palera1n, Asset::Overlay],
            (false, true) => &[Asset::RootImage, Asset::PlatformLayer, Asset::Firmware, Asset::KernelPackage],
            (false, false) => &[],
        };
        for asset in held {
            if !waits.contains(asset) {
                waits.push(*asset);
            }
        }
        waits
    }

    /// The first system of the list `device` can install.
    fn first_available(&self, device: &Device) -> Option<usize> {
        self.systems.iter().position(|s| s.unavailable_on(device).is_none())
    }

    /// Whether the system at `at` can't be installed on `device`.
    fn unavailable_at(&self, at: usize, device: &Device) -> bool {
        self.systems.get(at).is_some_and(|s| s.unavailable_on(device).is_some())
    }

    /// The system to install, where the flow knows it: the one chosen, or
    /// the one the terminal names (the only one it is given).
    fn system_to_install(&self) -> Option<&System> {
        match &self.system {
            Some(c) => self.systems.iter().find(|s| s.id == c.id),
            None if !self.one_app && self.systems.len() == 1 => self.systems.first(),
            None => None,
        }
    }

    /// Whether the root waits for the board: a system that some boards
    /// can't install downloads nothing before the device says which it is.
    fn root_waits(&self) -> bool {
        self.assets.board.is_none() && self.system_to_install().is_some_and(|s| !s.unavailable.none())
    }

    /// `wanted`, where the system at `at` has it, else its first channel.
    fn channel_of(&self, at: usize, wanted: Option<Channel>) -> Channel {
        match self.systems.get(at) {
            Some(s) => s.pick(wanted),
            None => wanted.unwrap_or_default(),
        }
    }

    /// The screen the window shows, for what belongs to one screen (Skip
    /// recovery): the skip confirmation is Found's.
    fn screen(&self, program: App) -> (view::ScreenKind, Option<UsbMode>, bool) {
        let kind = match view::view_flow(program, self).1 {
            view::ScreenKind::SkipConfirmation => view::ScreenKind::Found,
            kind => kind,
        };
        // "Erase iPadOS" (8.21) is a screen of its own over the split.
        (kind, self.ctx().at, self.confirming_whole)
    }

    /// Whether this screen's Options offer "Skip recovery": one of its
    /// buttons (Continue, Skip, Try again, Start, Start a system) restarts
    /// the device, running iOS, into recovery mode. Checked, that button
    /// leads to the round's buttons' steps (DFU mode straight from iOS)
    /// instead; a board's usbliter8 path never restarts into recovery mode.
    pub fn offers_skip_recovery(&self, program: App) -> bool {
        if self.ctx().at != Some(UsbMode::Normal) {
            return false;
        }
        let mut probe = self.clone();
        probe.options.skip_recovery = false;
        probe.options.wait_for_start = false;
        probe.split_checks = false;
        probe.others.clear();
        let restarts = |flow: Flow, events: &[Event]| {
            let mut flow = flow;
            for event in events {
                let (next, effects) = step_screens(program, flow, event.clone());
                if effects.iter().any(|e| matches!(e, Effect::EnterRecovery(_))) {
                    return true;
                }
                flow = next;
            }
            false
        };
        let presses: &[&[Event]] = match &self.state {
            State::Found { restart: false, .. } => &[&[Event::Continue], &[Event::Skip, Event::ConfirmSkip], &[Event::StartSystem]],
            State::DfuAgain { recovery: None, awaits_start: true, .. } | State::SplitDone { .. } | State::SplitInterrupted { .. } | State::SplitStopped { .. } | State::NotPrepared { .. } => &[&[Event::Continue]],
            State::InstallFailed { .. } => &[&[Event::Retry]],
            // "Erase iPadOS", once approved.
            State::ChooseSplit { .. } if self.confirming_whole => &[&[Event::ApproveWholeIpad(true), Event::UseWholeIpad]],
            _ => &[],
        };
        presses.iter().any(|events| restarts(probe.clone(), events))
    }

    pub fn ctx(&self) -> Ctx {
        let at = match (&self.at, self.state.device()) {
            (Some((id, mode)), Some(device)) if *id == device.id => Some(*mode),
            (Some((_, mode)), None) => Some(*mode),
            _ => None,
        };
        Ctx { options: self.options.clone(), at, space: self.space, disk: self.disk_install, split_bytes: self.split_bytes }
    }

    /// On the split screen: the split chosen against the space the system
    /// needs. `below_recommended` is where a screen asks before going on.
    pub fn space_check(&self) -> Option<SpaceCheck> {
        let State::ChooseSplit { omarchy_gb, .. } = &self.state else { return None };
        Some(SpaceCheck {
            chosen_gb: *omarchy_gb,
            minimum_gb: self.space.minimum_gb(),
            recommended_gb: self.space.recommended_gb(),
            below_recommended: self.space.below_recommended(*omarchy_gb),
        })
    }

    /// The helper the split is (or would be) started with.
    pub fn helper(&self) -> Option<Helper> {
        self.state.device().and_then(|d| rules::helper(&self.options, d))
    }

    /// The way the install system or an installed system is started: from
    /// pwned DFU mode only iBSS does it.
    pub fn start_method(&self) -> Option<Start> {
        let pwned = self.ctx().at == Some(UsbMode::PwnedDfu);
        self.state.device().and_then(|d| rules::start(&self.options, d, pwned))
    }

    /// The start the board's boot files are fetched for ([`Asset::Chain`]):
    /// the one a start of the install system (or of an installed one) takes
    /// with the Options as they are. Out of pwned DFU mode only iBSS starts:
    /// on a board that only starts from there, and on any board that is
    /// seen there now.
    pub fn chain(&self) -> Option<Start> {
        let device = self.state.device()?;
        rules::start(&self.options, device, device.routes.needs_pwned() || self.ctx().at == Some(UsbMode::PwnedDfu))
    }

    /// What the route in effect is fetched by: the tools it runs, the
    /// start its boot files are for, and whether the ramdisk is the helper.
    fn route_key(&self, program: App) -> (Vec<assets::Tool>, Option<Start>, bool) {
        let program = self.app_for(program);
        (self.tools(program), self.chain(), program == App::Installer && self.helper() == Some(Helper::Ramdisk))
    }

    /// The tools the helper and the start in effect run on this computer
    /// ([`Asset::Palera1n`] fetches them), for `program`'s flow.
    pub fn tools(&self, program: App) -> Vec<assets::Tool> {
        use assets::Tool;
        let two = self.options.palera1n == Palera1n::Two;
        let mut tools = Vec::new();
        let mut add = |tool| {
            if !tools.contains(&tool) {
                tools.push(tool);
            }
        };
        if program == App::Installer {
            match self.helper() {
                Some(Helper::Palera1n) => add(Tool::Palera1n { two }),
                Some(Helper::Checkra1n) => add(Tool::Checkra1n),
                // An app is put on a running iOS alone. A device on its way from
                // DFU mode has no use for it, and it holds the start's own
                // files up (Amethyst: 116 MB).
                Some(Helper::Dopamine | Helper::Amethyst) if self.at.as_ref().is_some_and(|(_, mode)| *mode != UsbMode::Normal) => {}
                Some(Helper::Dopamine) => add(Tool::Dopamine),
                Some(Helper::Amethyst) => add(Tool::Amethyst),
                // Its start goes by the chip: through Pongo (palera1n brings
                // the device there), or by the patched iBSS (gaster). Both
                // while the runtime hasn't said which boards go which way.
                Some(Helper::Ramdisk) => {
                    let through_pongo = self.ramdisk_through_pongo.as_ref().zip(self.state.device()).map(|(boards, device)| boards.contains(&device.board));
                    if through_pongo != Some(false) {
                        add(Tool::Palera1n { two });
                    }
                    if through_pongo != Some(true) {
                        add(Tool::Gaster);
                    }
                }
                None => {}
            }
        }
        match self.chain() {
            Some(Start::Palera1n) => add(Tool::Palera1n { two }),
            Some(Start::Checkra1n) => add(Tool::Checkra1n),
            Some(Start::Ibss) => add(Tool::Gaster),
            None => {}
        }
        tools
    }

    /// The split screen offers "Use the whole iPad instead" (8.1 to 8.20):
    /// on every split screen of a board that starts without iPadOS.
    pub fn whole_ipad_offered(&self) -> bool {
        !self.options.only_room && matches!(&self.state, State::ChooseSplit { device, .. } if rules::whole_ipad(device))
    }

    /// Whether the device the flow is about has a Touch ID whose
    /// calibration goes with its own system: what "Erase iPadOS" says to
    /// save first. A fact of the board, from the runtime
    /// ([`Flow::touch_id_boards`]); false where it didn't say.
    pub fn touch_id_calibrated(&self) -> bool {
        match (&self.touch_id_boards, self.state.device()) {
            (Some(boards), Some(device)) => boards.contains(&device.board),
            _ => false,
        }
    }

    /// Found offers "Erase iPadOS" ([`rules::FoundView::can_erase`]): for a
    /// program that settles the storage before the device leaves its
    /// system, on a board that starts without it, and never for an install
    /// into a disk file. Asked and approved there (AskWholeIpad,
    /// ApproveWholeIpad, UseWholeIpad), it is an agreement
    /// ([`Flow::agreed`]): nothing is erased before the install system has
    /// read the storage and found it as it was named.
    pub fn erase_offered(&self, program: App) -> bool {
        !self.disk_install
            && matches!(&self.state, State::Found { device, mode, confirm_skip: false, restart: false }
                if rules::found(self.app_for(program), &self.options, device, *mode, false).can_erase)
    }

    /// The Storage question: where the system goes, asked before the device
    /// leaves the mode it was found in. The same four rows in the same
    /// order on every device and in every mode ([`rules::STORAGE`]); one
    /// that can't be taken there is not `available`, and the first that
    /// can is `selected`. None where it isn't asked: another program's
    /// flow, a run that only makes room or ends in DFU mode, an install
    /// into a disk file (which is the answer), a Found that leads nowhere
    /// yet (the device is restarted first), and where no row could be
    /// taken.
    ///
    /// - Split: a helper that fits makes room from here.
    /// - Erase: the board starts without its own system
    ///   ([`Flow::erase_offered`]); a device whose own system the install
    ///   takes anyway ([`takes_own_system`]) has it as its one way onto
    ///   the device, approved where the flow asks before it erases.
    /// - A disk file: every system but one with its own kernel, which a
    ///   disk file can't start.
    /// - Skip: the install goes on from here, on the storage as it is.
    ///
    /// Asked again after the install system couldn't read the internal
    /// storage ([`Flow::storage_unreadable`]): every row that needs it is
    /// greyed then, on Found and on the install system alike.
    pub fn storage_choices(&self, program: App) -> Option<Vec<rules::Choice<rules::Storage>>> {
        use rules::{Next, Unavailable};
        let app = self.app_for(program);
        let options = &self.options;
        if app != App::Installer || !options.settles_storage || options.only_room || options.stop_in_dfu || self.disk_install || self.asks_install_or_start() {
            return None;
        }
        let unreadable = |device: &Device| self.storage_unreadable.as_ref() == Some(&device.id);
        let disk = self.release.as_ref().is_none_or(|release| !release.own_kernel);
        let rows: [(bool, Option<Unavailable>); 4] = match &self.state {
            State::Found { device, mode, confirm_skip: false, restart: false } => {
                let view = rules::found(app, options, device, *mode, false);
                let installs = view.can_skip || (view.can_continue && view.next == Next::Install);
                let makes_room = view.can_make_room
                    || (view.can_continue && matches!(view.next, Next::RoomAfterRestart | Next::RoomWithHelperApp | Next::RoomGuided | Next::RoomFromDfu | Next::LinuxSteps));
                let own = takes_own_system(device);
                let internal = !unreadable(device);
                let helpers = !rules::helper_choices(device, *mode == UsbMode::Normal).is_empty();
                let no_helper = match device.routes.access.as_slice() {
                    [] => Some(Unavailable::Device),
                    all if all.iter().all(|access| rules::helper_fit(device, access.helper) == rules::Fit::No) => Some(Unavailable::Version),
                    _ => None,
                };
                [
                    (internal && !own && makes_room && helpers, if own { Some(Unavailable::Device) } else { no_helper }),
                    (internal && if own { installs } else { view.can_erase }, (!own && !rules::whole_ipad(device)).then_some(Unavailable::Device)),
                    (disk && installs, None),
                    (internal && !own && installs, own.then_some(Unavailable::Device)),
                ]
            }
            State::CreateAccount { device, .. } | State::NotPrepared { device, .. } if unreadable(device) => [(false, None), (false, None), (disk, None), (false, None)],
            // A device the install takes whole, before it was answered
            // for: on its steps into download mode (the disk file has to
            // be known before its install system starts), or where it was
            // found in download mode and started at once.
            State::DownloadSteps { device } | State::CreateAccount { device, .. } if takes_own_system(device) => {
                if self.storage_taken.as_deref() == Some(device.board.as_str()) {
                    return None;
                }
                [(false, Some(Unavailable::Device)), (true, None), (disk, None), (false, Some(Unavailable::Device))]
            }
            // The install system read the storage: room can still be made
            // or the own system erased from here, a disk file taken, or
            // the system installed where it has its room.
            State::CreateAccount { device, env: Some(_), .. } | State::NotPrepared { device, env: Some(_) } if !takes_own_system(device) => {
                let installs = matches!(self.state, State::CreateAccount { .. });
                let no_helper = if device.routes.access.is_empty() { Unavailable::Device } else { Unavailable::Version };
                [
                    (rules::helper(options, device).is_some(), Some(no_helper)),
                    (self.whole_ipad_from_here(), (!rules::whole_ipad(device)).then_some(Unavailable::Device)),
                    (disk, None),
                    (installs, None),
                ]
            }
            _ => return None,
        };
        let first = rows.iter().position(|(available, _)| *available)?;
        let row = |(at, (value, (available, why))): (usize, (&rules::Storage, (bool, Option<Unavailable>)))| rules::Choice { value: *value, selected: at == first, available, why: why.filter(|_| !available) };
        Some(rules::STORAGE.iter().zip(rows).enumerate().map(row).collect())
    }

    /// Whether an install system that shows up now is not opened yet
    /// ([`Flow::open_held`]): an install into a disk file, whose system's
    /// release isn't read. The runtime asks before it opens one by itself.
    pub fn holds_install_open(&self) -> bool {
        self.disk_install && self.release.is_none()
    }

    /// The install system runs with nothing written, on a board that starts
    /// without iPadOS: the whole disk can still be chosen there, with no
    /// second round into DFU mode. The terminal's storage step offers it, and
    /// the window's "not prepared" screen.
    pub fn whole_ipad_from_here(&self) -> bool {
        matches!(&self.state, State::CreateAccount { device, env: Some(layout), .. } | State::NotPrepared { device, env: Some(layout) }
            if rules::whole_ipad(device) && !device.whole_device && !self.disk_install && layout.total_gb > 0 && layout.ipados_gb > 0)
    }

    /// 3.9's text for this run ([`install_failed_text`]). After "Erase
    /// iPadOS" it promises nothing: how far the install got isn't known here.
    pub fn install_failed_text(&self) -> String {
        if self.whole_ipad && !self.install_untouched {
            return for_device("Something went wrong while writing it. iPadOS and your data may be erased already.").to_owned();
        }
        // A disk file's install that stopped before anything was written.
        if let Some(device) = self.state.device().filter(|_| self.install_untouched && self.disk_install) {
            return format!("Nothing on the {} was changed.", model_word(device.model));
        }
        // Its storage couldn't be read: nothing was being written.
        if let Some(device) = self.state.device().filter(|device| self.install_untouched && self.storage_unreadable.as_ref() == Some(&device.id)) {
            return format!("Nothing was written to the {}.", model_word(device.model));
        }
        install_failed_text(self.state.device(), self.install_untouched, self.disk_install)
    }

    /// The companion is removing or renaming the snapshot.
    pub fn snapshot_busy(&self) -> bool {
        self.removing_snapshot || self.renaming_snapshot
    }

    pub fn new() -> Flow {
        Flow { told: 0, used_by: None, usbmuxd: None, usbmuxd_fix: None, lock_refused: None, ask_entry: false, state: State::start(), assets: Assets::default(), write_waiting: false, start_waiting: None, boot_waiting: None, companion: false, split_problem: None, split_bytes: None, snapshot_marked: false, split_after_snapshot: None, split_unchanged: false, split_smallest: false, split_cancelling: false, confirming_a11: false, a11_confirmed: None, a11_waiting: false, storage: None, reading_storage: false, agreed: None, agreed_holds: false, approval: None, split_approval: None, erase_for: None, storage_changed: false, ramdisk_through_pongo: None, silent: None, touch_id_boards: None, storage_for: None, removing_snapshot: false, confirming_snapshot: false, confirming_restart: false, renaming_snapshot: false, snapshot_approved: false, snapshot_problem: None, install_problem: None, install_untouched: false, resuming: false, boot_stalled: false, booting: false, unresponsive: false, disk_exists: None, disk_file: None, disk_install: false, storage_unreadable: None, dfu_spent: None, last_by_hand: false, storage_taken: None, open_held: None, restarting: None, system_ready: false, ssh_name: None, confirming_split: false, confirming_whole: false, whole_approved: false, whole_ipad: false, entry_started: false, picker: false, start_attempt: 0, start_problem: None, start_log: Vec::new(), start_tool: String::new(), start_note: None, reconnect_tried: Vec::new(), held_back: false, held_long: false, held_over: false, linux_stayed: false, linux_restart_sent: false, quiet_failed: Vec::new(), away_long: false, others: Vec::new(), chosen: None, chosen_device: None, devices_waited: false, running: Vec::new(), beside: Vec::new(), held: Vec::new(), options: Options::default(), at: None, welcome: false, enter_problem: None, runs: None, linux_password: None, linux_refusal: None, power_cord: false, hand: None, one_app: false, app: None, systems: Vec::new(), systems_problem: None, only_system: None, asks_system: false, system_chosen: false, channel: None, system: None, orchard_pinned: false, split_checks: false, split_check: None, continue_waiting: false, resume: None, continuing: None, space: Space::default(), release: None, left_for_dfu: None, after_system: None, after_system_for: None, disk_started: None, download_boards: Vec::new(), backup: None, answered: None }
    }

    /// The asset the current step waits for, for "Getting your iPad ready…".
    pub fn waiting_for(&self) -> Option<Asset> {
        let needed: &[Asset] = match self.state {
            State::WaitingForIpados { .. } => &[Asset::Palera1n, Asset::Overlay],
            State::CreateAccount { .. } | State::Installing { .. } => {
                &[Asset::Palera1n, Asset::Chain, Asset::RootImage, Asset::PlatformLayer, Asset::Firmware, Asset::KernelPackage]
            }
            _ => &[],
        };
        needed.iter().copied().find(|&a| *self.assets.get(a) != AssetState::Ready)
    }

    /// What the start under way still lacks: the first of the files it
    /// uses that isn't here yet (the tools, the overlay, Pongo and m1n1, the
    /// kernel), in the order it uses them. The start itself waits for it;
    /// the screens say what downloads, and how far, from this.
    pub fn start_waits_for(&self) -> Option<Asset> {
        let needed: &[Asset] = match &self.state {
            // The ramdisk route has no overlay: its own files, where they
            // are still on their way (it fetches what it lacks itself).
            State::WaitingForIpados { .. } if self.helper() == Some(Helper::Ramdisk) => {
                let on_its_way = matches!(self.assets.ramdisk, AssetState::Fetching | AssetState::Failed(..));
                return (self.assets.palera1n != AssetState::Ready).then_some(Asset::Palera1n).or(on_its_way.then_some(Asset::Ramdisk));
            }
            State::WaitingForIpados { .. } => &[Asset::Palera1n, Asset::Overlay],
            State::CreateAccount { env: None, .. } => &[Asset::Palera1n, Asset::Chain, Asset::PlatformLayer],
            State::Launching { .. } => &[Asset::Palera1n, Asset::Chain],
            _ => &[],
        };
        needed.iter().copied().find(|&a| *self.assets.get(a) != AssetState::Ready)
    }

    /// The one event the screen offers where there is nothing to choose:
    /// a program that asks for each step itself (the command line,
    /// [`Options::wait_for_start`]) sends it without asking. Continue once
    /// the split is done, and on a Found screen that offers Continue and
    /// nothing beside it (no skip, no making room first, no question about
    /// the device). None wherever the person has a choice, and always for a
    /// program whose buttons are the person's (the window).
    pub fn unasked(&self, program: App) -> Option<Event> {
        if !self.options.wait_for_start || self.welcome || self.refusing() || self.lock_refused.is_some() {
            return None;
        }
        match &self.state {
            State::SplitDone { .. } => Some(Event::Continue),
            State::Found { device, mode, confirm_skip: false, restart: false } if !self.asks_install_or_start() => {
                let view = rules::found(self.app_for(program), &self.options, device, *mode, false);
                // (Where the storage is asked, that is the choice.)
                (view.can_continue && !view.can_skip && !view.can_make_room && !view.can_erase && !view.version_question && self.storage_choices(program).is_none()).then_some(Event::Continue)
            }
            _ => None,
        }
    }

    /// Whether the device found in its own iOS starts in two ways, kDFU from
    /// there or DFU mode (where the person's board opens it, or a tool of
    /// ours: [`Routes::from_dfu`]), and nothing has chosen yet: the program
    /// asks before it goes on. DFU mode is [`Options::kloader`] off.
    /// Nothing says for sure that an iOS is not jailbroken (its SSH server
    /// may only not be up yet), so the question is never left out for that;
    /// where nothing goes on from here (an iOS that can't be resized), it is.
    pub fn asks_start_way(&self, program: App) -> bool {
        matches!(&self.state, State::Found { device, mode, confirm_skip: false, restart: false } if rules::kdfu_from_ios(&self.options, device, *mode)
            && rules::found(self.app_for(program), &self.options, device, *mode, false).can_continue)
    }

    /// The device is ready for the install (or it has begun, with nothing
    /// written yet) while a file of the system is still downloading: the
    /// file. Until it is there the install can't go on, and the account
    /// step says so in place of "still getting ready", which is the device's.
    pub fn downloading(&self) -> Option<Asset> {
        match self.state {
            State::CreateAccount { env: Some(_), .. } | State::Installing { percent: 0, streamed: false, .. } => self.waiting_for(),
            _ => None,
        }
    }
}

impl Default for Flow {
    fn default() -> Self {
        Flow::new()
    }
}

/// How long a waiting state may take before the flow shows that it's taking
/// longer than usual (the runtime then sends [`Event::Timeout`] once).
/// iPadOS with the overlay: palera1n's boot, iPadOS starting and the
/// companion coming up. The install system: palera1n's boot and Linux.
pub fn timeout(state: &State) -> Option<std::time::Duration> {
    timer(state).map(|(_, after)| after)
}

/// How long the device is off USB during a start before the plug is asked
/// for: between two tries of the exploit it is gone for a moment, and must
/// not be touched.
pub const AWAY_LONG: std::time::Duration = std::time::Duration::from_secs(20);

/// How long macOS may hold a device back before the program says that the
/// plug put in again brings its question back (`Flow::held_long`).
pub const HELD_REPLUG: std::time::Duration = std::time::Duration::from_secs(15);
/// How long a run that ends with the device in DFU mode waits there for
/// Allow ([`Flow::waits_for_allow`]).
pub const HELD_ALLOW: std::time::Duration = std::time::Duration::from_secs(120);
/// How long a running Linux that took the restart into recovery mode may
/// stay on USB before the round is the buttons' (`Flow::linux_stayed`).
pub const LINUX_RESTART: std::time::Duration = std::time::Duration::from_secs(90);

/// How long the flow waits for the devices on USB to say which ones they
/// are before it asks with what it knows ([`Flow::reading_devices`]): a
/// device in iOS answered after 3.3 s (2026-12-30).
pub const DEVICES_READ: std::time::Duration = std::time::Duration::from_secs(6);

/// What a start that got stuck needs from the person ([`Flow::stuck`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stuck {
    /// The plug put in again at the device ([`START_LOST`]).
    Plug,
    /// Allow clicked on this Mac ([`ALLOW_ACCESSORY`]).
    Allow,
}

/// What a cancelled resize says ([`Event::SplitRefused`] after
/// [`Event::CancelSplit`]): the runtime's words for it, in every program.
pub const SPLIT_CANCELLED: &str = "the resize was cancelled: iPadOS is as it was, and your iPad restarts";
/// The resize couldn't be cancelled: no ramdisk of this computer's was found.
pub const SPLIT_CANCEL_LOST: &str = "your iPad wasn't found to cancel the resize: it goes on by itself";

/// What to do where [`Flow::start_lost`] holds.
pub const START_LOST: &str = "Your iPad is taking longer than usual. Unplug the cable at the iPad, wait 5 seconds, plug it back in.";

impl Flow {
    /// The install system should long be there, and nothing is on USB: its
    /// start may have left the device's port off USB, which only the plug
    /// put in again at the device undoes. Not for the devices that run on
    /// the cable's power, or go from it into another start. `held`: macOS
    /// holds a device back until Allow is clicked. It is on USB then, also
    /// where it couldn't say yet which one it is.
    pub fn start_lost(&self, held: bool) -> bool {
        !held && self.at.is_none() && matches!(&self.state, State::CreateAccount { device, env: None, slow: true, .. } if !device.whole_device && !replaces_data(device.model))
    }

    /// The start of the install system got stuck, and what it needs from
    /// the person: it should long be there ([`Flow::start_lost`]) and the
    /// device has been off USB for [`AWAY_LONG`]. Held back by macOS it is
    /// there after all, and Allow is what it needs; else the plug.
    pub fn stuck(&self) -> Option<Stuck> {
        if !self.away_long || !self.start_lost(false) {
            return None;
        }
        Some(if self.held_back { Stuck::Allow } else { Stuck::Plug })
    }

    /// The current wait's timer, as [`timer`] names the state's: a run with
    /// the buttons alone has its own, one per row. The runtime asks this.
    pub fn timer(&self) -> Option<(&'static str, std::time::Duration)> {
        if self.linux_restarting() {
            return Some(("linux-restart", LINUX_RESTART));
        }
        if self.reading_devices() {
            return Some(("devices", DEVICES_READ));
        }
        let hand = self.hand.as_ref().zip(self.state.device()).and_then(|(hand, device)| hand.timer(device.sequence));
        hand.or_else(|| timer(&self.state))
    }

    /// The running Linux was told to restart into recovery mode and is
    /// still on USB: it leaves within [`LINUX_RESTART`], or it didn't take
    /// the restart (`Flow::linux_stayed`). From the moment the restart
    /// was sent ([`Event::LinuxRestartSent`]): not while it is reached
    /// or asks for its user's password, and never after a refusal.
    /// For a program that waits for Start (the command line): the
    /// window's round has no such timer, and stays as it was.
    fn linux_restarting(&self) -> bool {
        self.options.wait_for_start
            && self.linux_restart_sent
            && self.linux_refusal.is_none()
            && self.at.as_ref().is_some_and(|(_, mode)| *mode == UsbMode::Installed)
            && matches!(self.state, State::DfuAgain { seen: Some(UsbMode::Installed), recovery: None, by_hand: false, started: true, .. })
    }

    /// Whether the round shows the buttons' steps and Start (Enter) begins
    /// their countdown: for a program that asks for it (the command line),
    /// with the device anywhere but in DFU mode, and never the power
    /// cord's steps, which have nothing to start.
    pub fn hand_waits(&self) -> bool {
        self.options.wait_for_start
            && !self.hand.is_some_and(|h| h.running())
            && matches!(&self.state, State::DfuAgain { device, by_hand: true, recovery: None, seen, .. } if *seen != Some(UsbMode::Dfu) && device.sequence != Sequence::Cable)
    }

    /// How a partition after iPadOS is named on a screen. Its label is
    /// what the install wrote there: a system's id ("omarchy-a"), which is
    /// shown as the system's name where orchard's list has that id (or
    /// one it had before), or where it is the chosen system's, whose
    /// release says the name. Nothing is guessed: any other label stays as
    /// it is. A system's boot partition is marked as a helper.
    pub fn shown(&self, partition: &Partition) -> PartitionShown {
        let label = partition.name.trim();
        let helper = partition.is_boot();
        let is = |id: &str| !id.is_empty() && id.eq_ignore_ascii_case(label);
        let listed = self.systems.iter().find(|system| is(&system.id) || system.formerly.iter().any(|id| is(id))).map(|system| system.name.clone());
        let released = || self.system.as_ref().filter(|chosen| is(&chosen.id)).and(self.release.as_ref()).map(|release| release.name.clone());
        match listed.or_else(released).filter(|name| !helper && !name.trim().is_empty()) {
            Some(name) => PartitionShown { name, system: true, helper },
            None => PartitionShown { name: partition.name.clone(), system: false, helper },
        }
    }

    /// How many devices on USB could be the run's and are nobody else's
    /// (the runtime's list, without those other work holds).
    fn free_others(&self) -> usize {
        self.others.iter().filter(|other| other.held_by.is_none()).count()
    }

    /// The devices on USB that have yet to say which ones they are, as the
    /// runtime lists them: more are there than the flow was told of. For a
    /// program that picks ([`Options::picks_device`]), before a device is
    /// the run's.
    pub fn unidentified(&self) -> Vec<&Other> {
        let known: Vec<&Device> = match &self.state {
            State::Several { devices } => devices.iter().map(|seen| &seen.device).collect(),
            State::Connect => Vec::new(),
            _ => return Vec::new(),
        };
        if !self.options.picks_device || self.chosen.is_some() || self.free_others() < 2 {
            return Vec::new();
        }
        let more = self.free_others().saturating_sub(known.len());
        let unknown: Vec<&Other> = self.others.iter().filter(|other| other.held_by.is_none() && !known.iter().any(|device| device.name == other.name)).collect();
        // (A known one can still be listed under the name USB gives it:
        // the last ones are those that came later.)
        let skip = unknown.len().saturating_sub(more);
        unknown.into_iter().skip(skip).collect()
    }

    /// The flow settles on no device yet: another one on USB has yet to
    /// say which one it is. No longer than [`DEVICES_READ`]
    /// ([`Flow::devices_waited`]): one that stays silent (locked, not
    /// trusted) is listed as it is, and can't be picked.
    pub fn reading_devices(&self) -> bool {
        !self.devices_waited && !self.unidentified().is_empty()
    }

    /// What the running Linux of ours on `device` calls itself, if it said.
    pub fn runs_on(&self, device: &DeviceId) -> Option<&str> {
        self.running.iter().find(|(id, _)| id == device).map(|(_, name)| name.as_str())
    }

    /// The device picked among several is off USB and the run waits for
    /// it, and for no other: the device, for the screen to name ("Waiting
    /// for your iPad (6th generation)"), where it also offers choosing
    /// again ([`Event::ChooseAgain`]). None while it is there, and where
    /// nothing was picked.
    pub fn awaits_chosen(&self) -> Option<&Device> {
        self.chosen_device.as_deref().filter(|_| self.chosen.is_some() && matches!(self.state, State::Connect))
    }

    /// Whether `device` is the awaited pick under another id: the pick
    /// told no ECID (its id is a name with a dash: "board-j71b",
    /// "udid-..."), `device` is of its board, and none of the devices
    /// beside the pick is one of that kind too.
    fn pick_is(&self, device: &Device) -> bool {
        let Some(picked) = self.awaits_chosen() else { return false };
        let nameless = picked.id.0.contains('-') || picked.id.0.is_empty();
        let alike = |other: &Other| other.name == picked.name || other.name == device.name;
        nameless && !picked.board.is_empty() && picked.board == device.board && !self.beside.iter().chain(&self.others).any(alike)
    }

    /// How long macOS may go on holding a device back from now before the
    /// runtime says so ([`Event::HeldLong`]), with a name that changes
    /// with the wait: [`HELD_REPLUG`] first, then the rest of
    /// [`HELD_ALLOW`]. None while nothing is held back, and once both are
    /// over. The flow keeps no clock; the runtime starts this one whenever
    /// its name changes, and drops it when it is None.
    pub fn held_timer(&self) -> Option<(&'static str, std::time::Duration)> {
        match (self.held_back, self.held_long, self.held_over) {
            (false, ..) | (true, true, true) => None,
            (true, false, _) => Some(("held-replug", HELD_REPLUG)),
            (true, true, false) => Some(("held-allow", HELD_ALLOW.saturating_sub(HELD_REPLUG))),
        }
    }

    /// `orchard dfu enter` got the device into DFU mode and macOS holds it
    /// back: no program can open it before Allow is clicked, so the run
    /// isn't over yet. It waits for [`HELD_ALLOW`] at most, and then ends
    /// all the same. A program that ends in DFU mode asks this before it
    /// does, and names who else has the device open (`Flow::used_by`).
    pub fn waits_for_allow(&self) -> bool {
        self.options.stop_in_dfu && self.held_back && !self.held_over && matches!(self.state, State::Found { mode: UsbMode::Dfu, restart: false, .. })
    }

    /// "Try again" (Continue) on the screen of a start that didn't work
    /// starts again right where the device is: it is still in DFU mode, or
    /// in pwned DFU mode where the round installs or starts a system (the
    /// latter for a program that waits for Start, [`Options::wait_for_start`]).
    /// Elsewhere the round goes through recovery mode or the buttons first.
    pub fn tries_again(&self, program: App) -> bool {
        match &self.state {
            State::DfuAgain { seen: Some(UsbMode::Dfu), recovery: None, .. } => true,
            State::DfuAgain { seen: Some(UsbMode::PwnedDfu), recovery: None, why, .. } => {
                self.options.wait_for_start && (self.app_for(program) == App::Launcher || why.installs())
            }
            _ => false,
        }
    }

    /// The file that failed and that the present step waits for, with its
    /// cause and reason: the start under way or the install can't go on
    /// without it, so the program says so and offers Try again
    /// ([`Event::RetryAssets`]) or leaving. None for a file that failed
    /// with nothing waiting for it (another route's, one fetched ahead
    /// for a later step): that one is fetched again by the flow once a
    /// step waits for it (`Flow::quiet_failed`). A program with
    /// [`Options::quiet_fetches`] asks this in place of
    /// [`Flow::failed_asset`].
    pub fn waited_failure(&self) -> Option<(assets::Asset, Cause, &str)> {
        self.failed_among(&self.step_waits_for())
    }

    /// How long the device may stay off USB from now before the runtime
    /// says so ([`Event::AwayLong`]): while a start is under way and the
    /// device is off USB. The flow keeps no clock; the runtime starts this
    /// one whenever it begins to be there, and drops it when it is None.
    pub fn away_timer(&self) -> Option<std::time::Duration> {
        (self.start_under_way() && self.at.is_none() && !self.away_long).then_some(AWAY_LONG)
    }
}

/// The current wait's timer: a name that changes whenever the wait does (so
/// the driver starts it anew), and how long it runs before
/// [`Event::Timeout`]. The flow keeps no clock.
pub fn timer(state: &State) -> Option<(&'static str, std::time::Duration)> {
    use std::time::Duration;
    if let Some(run) = state.recovery() {
        return run.timer();
    }
    match state {
        // The helper answers about 20 s after palera1n is done; well past that
        // the screen offers to start over.
        State::WaitingForIpados { slow: false, .. } => Some(("ipados-slow", Duration::from_secs(90))),
        // A restart out of recovery mode into iOS, until the device answers.
        State::Restarting { slow: false, .. } => Some(("restart-slow", Duration::from_secs(90))),
        State::CreateAccount { env: None, slow: false, .. } => Some(("env-slow", Duration::from_secs(150))),
        // kloader to kDFU took 12 to 100 s on the iPhone 5; the wakes it
        // schedules end at 420 s.
        State::EnteringKdfu { problem: None, .. } => Some(("kdfu", KDFU_WAIT)),
        _ => None,
    }
}

/// The only way the whole state changes: the screen flow, plus the asset lane
/// that starts work as early as its inputs allow and holds the write back
/// until the system and the board's files are ready.
/// The system this installer installs, from its release ("Omarchy A"): set
/// at start from the stamped release, and again whenever the user chooses
/// another system. Nothing about it is compiled in.
const SYSTEM_STAND_IN: &str = "the system";
static SYSTEM: SystemName = SystemName::new(SYSTEM_STAND_IN);

/// A name that can change but is read as `&'static str`. Each distinct name
/// is leaked once and reused when chosen again, so what leaks is bounded by
/// the number of systems, not the number of choices.
struct SystemName(std::sync::Mutex<(&'static str, Vec<&'static str>)>);

impl SystemName {
    const fn new(stand_in: &'static str) -> Self {
        SystemName(std::sync::Mutex::new((stand_in, Vec::new())))
    }

    fn set(&self, name: &str) {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if slot.0 == name {
            return;
        }
        let name = match slot.1.iter().find(|known| **known == name) {
            Some(known) => *known,
            None => {
                let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
                slot.1.push(leaked);
                leaked
            }
        };
        slot.0 = name;
    }

    fn get(&self) -> &'static str {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).0
    }
}

/// The system's name, where one was set: none while the stand-in ("the
/// system") is all there is, as in the launcher.
pub fn system_named() -> Option<&'static str> {
    let name = SYSTEM.get();
    (name != SYSTEM_STAND_IN).then_some(name)
}

/// Names the system every screen speaks of; replaces the name set before.
pub fn set_system_name(name: &str) {
    SYSTEM.set(name);
}

/// How to force-restart a device, as a sentence ending in what shows it
/// restarting ("…until the Apple logo appears").
pub fn restart_steps(sequence: Sequence) -> &'static str {
    match sequence {
        Sequence::HomePower => "hold the Home and power buttons until the Apple logo appears",
        Sequence::VolumeDownSide => "hold the volume down and power buttons until the Apple logo appears",
        Sequence::VolumeSequence => "press volume up, then volume down, then hold the power button until the Apple logo appears",
        // The Apple TV has no buttons: Menu and TV on the Siri Remote restart it.
        Sequence::MenuPlayPause | Sequence::Cable => "hold Menu and TV on the Siri Remote until the light on your Apple TV flashes",
    }
}

/// The address every Orchard system has on its USB network.
pub const USB_ADDRESS: &str = "172.16.42.1";

/// macOS holds a USB device it hasn't seen back until the user allows it:
/// the install system, and the installed system's USB network once it starts.
pub const ALLOW_ACCESSORY: &str = "If your Mac asks to allow an accessory, click Allow.";

/// How to sign in over the cable: `ssh NAME` where this computer gave the
/// device a name (`ssh ipad`), else `ssh USER@ADDRESS`.
pub fn ssh_command(user: &str, name: Option<&str>) -> String {
    match name {
        Some(name) => format!("ssh {name}"),
        None => format!("ssh {user}@{USB_ADDRESS}"),
    }
}

/// The system's name, or a neutral stand-in before the release is known.
pub fn system_name() -> &'static str {
    SYSTEM.get()
}

/// Where a start is, read from its log lines (the newest that says): the
/// Details panel's "Stage". Written for an iPad (see [`for_device`]).
pub fn start_stage(lines: &[String]) -> Option<&'static str> {
    lines.iter().rev().find_map(|l| {
        let l = l.as_str();
        Some(if l.contains("USB port reset") {
            "Resetting the USB port"
        } else if l.contains("Booting PongoOS") || l.contains("Entered download mode") || l.contains("Download mode device found") || l.contains("Found download mode device") {
            "Starting Pongo"
        } else if l.contains("Booting") {
            "Starting iPadOS"
        } else if l.contains("Checkmate") {
            "Checkmate · waiting for the iPad on USB"
        } else if l.contains("Setting up the exploit") || l.contains("setup stage") || l.contains("UaF race") || l.contains("checkm8") {
            "Setting up the exploit"
        } else if l.contains("Fetching Dopamine") || l.contains("Fetching Amethyst") || l.contains("Fetching xtool") {
            "Fetching the app"
        } else if l.contains("Putting the app into it") {
            "Preparing the helper app"
        } else if l.contains("Using the signing profile") {
            "Signing profile from last time"
        } else if l.contains("signing profile") {
            "Making a signing profile"
        } else if l.starts_with("Signing") {
            "Signing the helper app"
        } else if l.contains("Installing on the device") {
            "Installing on the iPad"
        } else if l.contains("DFU mode device") || l.contains("Waiting for DFU") {
            "Connecting to the iPad"
        } else {
            return None;
        })
    })
}

/// The kind of device on the cable (0 iPad, 1 iPhone, 2 not known yet, 3
/// iPod touch, 4 Apple TV), for the words: set whenever the flow knows its
/// device.
static DEVICE_KIND: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);

pub fn set_device_model(model: Model) {
    // A thread with words of its own keeps them to itself.
    if KIND_HERE.get().is_some() {
        return KIND_HERE.set(Some(kind_of(model)));
    }
    DEVICE_KIND.store(kind_of(model), std::sync::atomic::Ordering::Relaxed);
}

std::thread_local! {
    /// The kind of device for this thread alone ([`set_device_model_here`]).
    static KIND_HERE: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
}

/// [`set_device_model`] for this thread alone, from here on: what its flows
/// set stays its own, and no other thread's reaches it. For tests, whose
/// words would change under them while other tests' flows run.
#[doc(hidden)]
pub fn set_device_model_here(model: Model) {
    KIND_HERE.set(Some(kind_of(model)));
}

fn device_kind() -> u8 {
    KIND_HERE.get().unwrap_or_else(|| DEVICE_KIND.load(std::sync::atomic::Ordering::Relaxed))
}

/// TEXT, written for an iPad, for a device of `model`, whatever device the
/// flow knows (as [`for_device`] for the device on the cable).
pub fn for_model(model: Model, text: &str) -> String {
    words_for(kind_of(model), text)
}

fn kind_of(model: Model) -> u8 {
    match model {
        Model::IphoneHome | Model::IphoneNoHome => 1,
        Model::Ipod => 3,
        Model::AppleTvRemote | Model::AppleTvCable => 4,
        Model::FireTvStick => 5,
        Model::Galaxy => 6,
        Model::IpadHome | Model::IpadNoHome => 0,
    }
}

/// "iPad", "iPhone", "iPod touch", "Apple TV" or "Fire TV Stick".
pub fn device_word() -> &'static str {
    match device_kind() {
        1 => "iPhone",
        3 => "iPod touch",
        4 => "Apple TV",
        5 => "Fire TV Stick",
        6 => "Galaxy",
        _ => "iPad",
    }
}

/// "iPadOS", "iOS" or "tvOS".
pub fn device_os() -> &'static str {
    match device_kind() {
        1 | 3 => "iOS",
        4 => "tvOS",
        5 => "Fire OS",
        6 => "Android",
        _ => "iPadOS",
    }
}

/// Whether the device on the cable has a Lock Screen to unlock (an Apple TV
/// and a Fire TV Stick have none).
pub fn device_locks() -> bool {
    !matches!(device_kind(), 4 | 5 | 6)
}

/// What an Apple TV, which has no Lock Screen, leaves out of the sentences
/// about unlocking: those words dropped, nothing said in their place.
const WITHOUT_LOCK_SCREEN: &[(&str, &str)] = &[
    (" and unlock your iPad when the Lock Screen appears", ""),
    ("the Lock Screen or Home Screen", "the Home Screen"),
    ("Unlock your iPad and tap Trust, so the installer can restart it.", ""),
];

/// TEXT for the device kind: iPad words, or iPhone (kind 1) or iPod touch
/// (kind 3) and iOS, or Apple TV and tvOS (kind 4).
fn words_for(kind: u8, text: &str) -> String {
    // Before a device is known it is "your device" (and its system iOS).
    let (word, os) = match kind {
        1 => ("iPhone", "iOS"),
        3 => ("iPod touch", "iOS"),
        4 => ("Apple TV", "tvOS"),
        5 => ("Fire TV Stick", "Fire OS"),
        6 => ("Galaxy", "Android"),
        2 => ("device", "iOS"),
        _ => ("iPad", "iPadOS"),
    };
    let mut text = text.to_owned();
    if matches!(kind, 4 | 5 | 6) {
        for (locked, plain) in WITHOUT_LOCK_SCREEN {
            text = text.replace(locked, plain);
        }
    }
    // A MediaTek boot ROM's mode is its download mode; nothing enters it
    // the way checkm8 enters Apple's.
    if kind == 5 {
        text = text.replace("pwned DFU mode", "download mode").replace("DFU mode", "download mode");
    }
    // lk2nd's fastboot is where a Galaxy waits to be started.
    if kind == 6 {
        text = text.replace("pwned DFU mode", "fastboot mode").replace("DFU mode", "fastboot mode");
    }
    text.replace("iPadOS", "\u{0}").replace("iPad", word).replace('\u{0}', os)
}

/// TEXT, written for an iPad, for the device on the cable: "iPadOS" and
/// "iPad" become "iOS" and "iPhone" for an iPhone (or "iPod touch"). Each distinct result is
/// kept for the program's life, so it serves where a &'static str is due.
pub fn for_device(text: &str) -> &'static str {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static SEEN: Mutex<Option<HashMap<String, &'static str>>> = Mutex::new(None);
    let out = words_for(device_kind(), text);
    let mut seen = SEEN.lock().unwrap();
    let seen = seen.get_or_insert_with(HashMap::new);
    if let Some(s) = seen.get(&out) {
        return s;
    }
    let leaked: &'static str = Box::leak(out.clone().into_boxed_str());
    seen.insert(out, leaked);
    leaked
}

pub fn step(app: App, flow: Flow, event: Event) -> (Flow, Vec<Effect>) {
    if let Event::Told(told) = event {
        return (Flow { told, ..flow }, Vec::new());
    }
    // What a device's helper said counts for that device alone.
    let event = match event {
        Event::Of(device, said) => match flow.state.device() {
            Some(known) if known.id != device => return (flow, Vec::new()),
            _ => *said,
        },
        Event::AssetReadyAt(asset, asked) | Event::AssetFailedAt(asset, asked, ..) if asked != flow.assets.asked(asset) => return (flow, Vec::new()),
        Event::AssetReadyAt(asset, _) => Event::AssetReady(asset),
        Event::AssetFailedAt(asset, _, cause, reason) => Event::AssetFailed(asset, cause, reason),
        // The run waits for the device that was picked: another one that
        // is told of is not taken in its place.
        Event::Attached { ref device, .. } if flow.awaits_chosen().is_some_and(|picked| picked.id != device.id) => {
            // Unless it is the pick itself under another id: picked where
            // it told no ECID (a running Linux of ours names its board
            // only), it comes back in recovery or DFU mode under its ECID.
            // It is known again by its board, as `same_unit` knows a
            // device iOS named by its UDID, where no other device beside
            // it could be meant too; then the pick is that device from
            // here on. Else nothing tells them apart, and the person
            // chooses again.
            if !flow.pick_is(device) {
                return (flow, Vec::new());
            }
            let mut flow = flow;
            flow.chosen = Some(device.id.clone());
            flow.chosen_device = Some(Box::new(device.clone()));
            return step(app, flow, event);
        }
        Event::ChooseAgain => {
            let mut flow = flow;
            if flow.awaits_chosen().is_some() {
                (flow.chosen, flow.chosen_device) = (None, None);
                flow.beside.clear();
            }
            return (flow, Vec::new());
        }
        event => event,
    };
    let install_system = match &event {
        Event::Attached { device, mode: UsbMode::Install } => Some(device.id.clone()),
        _ => None,
    };
    let screen = flow.screen(app);
    let on_form = matches!(flow.state, State::CreateAccount { .. } | State::ConfirmErase { .. });
    let options_done = matches!(event, Event::OptionsDone);
    let options_open = matches!(event, Event::SetOptions(_));
    // A step can change the route in effect (the device turns up in
    // pwned DFU mode, or says which iOS it runs; the launcher goes on
    // from recovery mode by the patched iBSS): what it was before. The
    // Options' own changes wait for their Done.
    let sighted = (!options_open).then(|| flow.route_key(app));
    let approved_before = ApprovedBefore::of(&flow, &event);
    let (flow, mut effects) = step_screens(app, flow, event);
    // Skip recovery is the Options' of one screen: it goes with it.
    let mut flow = flow;
    settle_storage(app, &mut flow, &mut effects);
    approved_before.settle(&mut flow, &mut effects);
    let route_changed = options_done || sighted.is_some_and(|before| before != flow.route_key(app));
    route_files(app, &mut flow, &mut effects, route_changed, !options_open);
    if flow.options.skip_recovery && flow.screen(app) != screen {
        flow.options.skip_recovery = false;
    }
    settle_quiet(&mut flow, &mut effects);
    asked_for(app, &mut flow, &mut effects);
    // (Before, so that what is kept is the release's; after, so that what
    // was kept under another release comes back as this one's.)
    no_account(&mut flow);
    keep_answered(&mut flow, on_form);
    no_account(&mut flow);
    // What a running Linux asks or refuses belongs to the round that
    // found it running; its name, to the device while it runs it.
    if !matches!(flow.state, State::DfuAgain { recovery: None, seen: Some(UsbMode::Installed), .. }) {
        flow.linux_password = None;
        flow.linux_refusal = None;
    }
    // A restart that was sent is this round's while it waits for Linux to go.
    if !matches!(flow.state, State::DfuAgain { recovery: None, seen: Some(UsbMode::Installed), by_hand: false, started: true, .. }) {
        flow.linux_restart_sent = false;
    }
    if matches!(flow.state, State::Connect | State::Several { .. }) || flow.ctx().at.is_some_and(|mode| mode != UsbMode::Installed) {
        flow.runs = None;
    }
    // The buttons' countdown belongs to the round's by-hand steps.
    if !matches!(flow.state, State::DfuAgain { by_hand: true, recovery: None, .. }) {
        flow.hand = None;
        flow.linux_stayed = false;
    }
    if flow.at.as_ref().is_some_and(|(_, mode)| *mode != UsbMode::Installed) {
        flow.linux_stayed = false;
    }
    // Back on USB, or no start to wait for: it is no longer away.
    if flow.at.is_some() || !flow.start_under_way() {
        flow.away_long = false;
    }
    // An install system started while the install is a disk file's is
    // started for the file.
    if flow.disk_install {
        if let Some(Effect::BootInstallEnv(id)) = effects.iter().find(|e| matches!(e, Effect::BootInstallEnv(_))) {
            flow.disk_started = Some(id.clone());
        }
    }
    // The wait for silent devices belongs to the devices it was for.
    if !matches!(flow.state, State::Connect | State::Several { .. }) || flow.free_others() < 2 {
        flow.devices_waited = false;
    }
    hold_open(&mut flow, install_system, &mut effects);
    (flow, effects)
}

/// An install system that showed up (`shown`) is opened by the runtime as
/// it comes, except for an install into a disk file whose system's release
/// isn't read yet: the disk program it may have to be given comes with the
/// release's install tools. It is held until then ([`Flow::open_held`]) and
/// opened by [`Effect::OpenInstall`]; one that left meanwhile is forgotten.
fn hold_open(flow: &mut Flow, shown: Option<DeviceId>, effects: &mut Vec<Effect>) {
    let waits = flow.holds_install_open();
    if let Some(id) = shown.filter(|id| waits && flow.state.device().is_some_and(|device| device.id == *id)) {
        flow.open_held = Some(id);
    }
    let Some(id) = flow.open_held.clone() else { return };
    let there = flow.at.as_ref().is_some_and(|(at, mode)| *at == id && *mode == UsbMode::Install);
    if !there {
        flow.open_held = None;
    } else if !waits {
        flow.open_held = None;
        effects.push(Effect::OpenInstall(id));
    }
}

/// The step's fetches, as they go out. One that would bring nothing the
/// run uses is no fetch: the asset is here as it is. That is the start's
/// boot files for a device that no start of ours takes (the Fire TV Stick,
/// whose own route brings what it sends), the tools where the route in
/// effect runs none, and both for a run that ends in DFU mode and starts
/// nothing there (`orchard dfu enter`). Before a device is known they are
/// fetched as ever, for no start in particular. Each one that does go out
/// is counted ([`Assets::asked`]).
fn asked_for(app: App, flow: &mut Flow, effects: &mut Vec<Effect>) {
    if !effects.iter().any(|e| matches!(e, Effect::Fetch(_))) {
        return;
    }
    let known = flow.state.device().is_some();
    let nothing_starts = flow.options.stop_in_dfu;
    let no_chain = nothing_starts || (known && flow.chain().is_none());
    let no_tools = nothing_starts || (known && flow.tools(flow.app_for(app)).is_empty());
    effects.retain(|effect| {
        let Effect::Fetch(asset) = effect else { return true };
        let unused = match asset {
            Asset::Chain => no_chain,
            Asset::Palera1n => no_tools,
            _ => false,
        };
        match unused {
            true => flow.assets.set(*asset, AssetState::Ready),
            false => flow.assets.ask(*asset),
        }
        !unused
    });
}

/// The files that failed with nothing waiting for them
/// (`Flow::quiet_failed`): one that a step has come to wait for is fetched
/// again, once, and a failure from then on is the person's; one that was
/// put back or asked for again meanwhile is no longer held.
fn settle_quiet(flow: &mut Flow, effects: &mut Vec<Effect>) {
    if flow.quiet_failed.is_empty() {
        return;
    }
    let waits = flow.step_waits_for();
    for asset in std::mem::take(&mut flow.quiet_failed) {
        match flow.assets.get(asset) {
            AssetState::Failed(..) if waits.contains(&asset) => {
                flow.assets.set(asset, AssetState::NotStarted);
                effects.extend(flow.assets.start(&[asset]).into_iter().map(Effect::Fetch));
            }
            AssetState::Failed(..) => flow.quiet_failed.push(asset),
            _ => {}
        }
    }
}

/// The account form opened anew for the device an account was given for
/// in this run (the start didn't work, and the retry from DFU mode came
/// back to it) opens with that account; what the form holds is kept.
fn keep_answered(flow: &mut Flow, on_form: bool) {
    match &mut flow.state {
        State::CreateAccount { device, account, .. } if !on_form && *account == Account::default() => {
            if let Some((_, given)) = flow.answered.as_ref().filter(|(d, _)| same_unit(d, device)) {
                *account = given.clone();
            }
        }
        State::CreateAccount { device, account, .. } | State::ConfirmErase { device, account, .. } if *account != Account::default() => {
            flow.answered = Some((device.clone(), account.clone()));
        }
        _ => {}
    }
}

/// The account is none exactly where the release read has none, whatever
/// opened the form, was typed into it, was sent by a frontend or was kept
/// for the device from another release: for a system without an account
/// it is `none` with only the answer for this computer's way in, so nobody
/// answers what isn't asked; for any other it is never `none`, so nothing
/// installs without the account the system asks for.
fn no_account(flow: &mut Flow) {
    let none = flow.release.as_ref().is_some_and(|release| release.no_account);
    let bind = |account: &mut Account| match none {
        true => *account = Account { ssh: account.ssh, none: true, ..Account::default() },
        false => account.none = false,
    };
    if let State::CreateAccount { account, .. } | State::ConfirmErase { account, .. } = &mut flow.state {
        bind(account);
    }
    if let Some((_, account)) = &mut flow.answered {
        bind(account);
    }
}

fn step_screens(app: App, flow: Flow, event: Event) -> (Flow, Vec<Effect>) {
    let (flow, effects) = match system_before_account(flow, event) {
        Ok(done) => done,
        Err((flow, event)) => {
            let (flow, effects) = by_hand_into_dfu(app, flow, event);
            system_first(flow, effects)
        }
    };
    let (flow, effects) = after_system(app, flow, effects);
    match flow.state.device() {
        Some(device) => set_device_model(device.model),
        // Nothing connected: the words are for no device in particular.
        None if matches!(flow.state, State::Connect) => DEVICE_KIND.store(2, std::sync::atomic::Ordering::Relaxed),
        None => {}
    }
    (flow, effects)
}

/// DFU mode entered by hand where the installer would restart the device
/// into recovery mode: on Found ("Next, make room"), Continue sends a
/// device running iOS into recovery mode for the guided steps. The device
/// may be put into DFU mode with its buttons there instead: it leaves USB
/// (Connect shows meanwhile) and comes back in DFU mode, and the round goes
/// on from there, as Continue from recovery mode would after the steps,
/// keeping what iOS said about the device. The other screens whose
/// Continue restarts into recovery mode (the split done, the install
/// failed, not prepared) keep their state off USB and take DFU mode as it
/// comes.
fn by_hand_into_dfu(app: App, mut flow: Flow, event: Event) -> (Flow, Vec<Effect>) {
    let left = flow.left_for_dfu.take();
    match (&flow.state, &event) {
        (State::Found { device, mode, restart: false, .. }, Event::Detached { id }) if device.id == *id => {
            let device = device.clone();
            let ctx = flow.ctx();
            let to_dfu = matches!(update_with(flow.app_for(app), &ctx, flow.state.clone(), Event::Continue).0, State::DfuAgain { .. });
            let from = *mode;
            let (mut flow, effects) = step_inner(app, flow, event);
            if to_dfu && from != UsbMode::Dfu && matches!(flow.state, State::Connect) {
                flow.left_for_dfu = Some(device);
            }
            (flow, effects)
        }
        (State::Connect, Event::Attached { device, mode: UsbMode::Dfu }) if left.as_ref().is_some_and(|l| same_unit(l, device)) => {
            let before = left.expect("checked");
            let device = carried(&before, device.clone());
            let (mut flow, mut effects) = step_inner(app, flow, Event::Attached { device: device.clone(), mode: UsbMode::Dfu });
            if let State::Found { device: found, mode: UsbMode::Dfu, restart: false, .. } = &mut flow.state {
                *found = device;
                let (flow, more) = step_inner(app, flow, Event::Continue);
                effects.extend(more);
                return (flow, effects);
            }
            (flow, effects)
        }
        // Off USB on its way into DFU mode: Connect may see other events
        // meanwhile; only another device coming forgets it.
        (State::Connect, Event::Attached { .. }) => step_inner(app, flow, event),
        _ => {
            if matches!(flow.state, State::Connect) && !matches!(event, Event::Attached { .. }) {
                flow.left_for_dfu = left;
            }
            step_inner(app, flow, event)
        }
    }
}

/// The one app found an install system already running (started or
/// reopened while it ran) and no system is chosen: the account form would
/// wait for a system's files that are never fetched ("Still downloading
/// the system", for good). "Choose a system" comes first, as Install on
/// Found leads there (a link's system is chosen as the list comes in);
/// what the install system said is kept and given again once one is.
fn system_before_account(mut flow: Flow, event: Event) -> Result<(Flow, Vec<Effect>), (Flow, Event)> {
    // (Also what its worker says with the device's name, and a failure:
    // one that came while the list was up is shown once a system is chosen.)
    let own = |id: &DeviceId| flow.state.device().is_some_and(|device| device.id == *id);
    let waits = match &event {
        Event::EnvReady { .. } | Event::AccountNeeded | Event::Reconnected { stream_incomplete: true } => true,
        Event::EnvRead { device, .. } | Event::DiskRead { device, .. } => own(device),
        _ => false,
    };
    // A failure, or a storage it can't use: never lost while the list is
    // up, in either program. (On Found it is the failed install at once.)
    let fails = match &event {
        Event::InstallRefused(_) | Event::InstallRefusedUntouched(_) | Event::InstallFinished { ok: false } => true,
        Event::StorageUnreadable { device, .. } | Event::NoDiskInterface(device) => own(device),
        _ => false,
    };
    // What was kept is its device's: gone with it.
    if matches!(&event, Event::Detached { id } if flow.after_system_for.as_ref() == Some(id)) {
        (flow.after_system, flow.after_system_for) = (None, None);
    }
    let whose = flow.state.device().map(|device| device.id.clone());
    if fails && matches!(flow.state, State::ChooseSystem { mode: UsbMode::Install, .. }) {
        (flow.after_system, flow.after_system_for) = (Some(event), whose);
        return Ok((flow, Vec::new()));
    }
    // The terminal's list is up already (it opens as the device is found):
    // what the install system says meanwhile is kept the same way.
    if waits && flow.system_open() && matches!(flow.state, State::ChooseSystem { mode: UsbMode::Install, .. }) {
        (flow.after_system, flow.after_system_for) = (Some(event), whose);
        return Ok((flow, Vec::new()));
    }
    let found = match &flow.state {
        State::Found { device, mode: UsbMode::Install, restart: false, .. } => Some(device.clone()),
        _ => None,
    };
    let (true, true, None, Some(device)) = (flow.one_app, waits, &flow.system, found) else { return Err((flow, event)) };
    (flow.after_system, flow.after_system_for) = (Some(event), Some(device.id.clone()));
    if flow.only_system.is_some() {
        return Ok((flow, Vec::new()));
    }
    flow.app = Some(App::Installer);
    let (selected, channel) = flow.system_start(&device);
    flow.state = State::ChooseSystem { device, mode: UsbMode::Install, selected, channel };
    Ok(ahead(flow, selected))
}

/// A system is chosen and the install system is found again: what it said
/// before goes on from there. Off USB, it is forgotten.
fn after_system(app: App, mut flow: Flow, mut effects: Vec<Effect>) -> (Flow, Vec<Effect>) {
    // Said of one device: nothing of it is another's.
    let another = match (flow.state.device(), &flow.after_system_for) {
        (Some(device), Some(whose)) => device.id != *whose,
        _ => false,
    };
    if matches!(flow.state, State::Connect) || another {
        (flow.after_system, flow.after_system_for) = (None, None);
    }
    if flow.system.is_none() || flow.system_open() || !matches!(flow.state, State::Found { mode: UsbMode::Install, restart: false, .. }) {
        return (flow, effects);
    }
    flow.after_system_for = None;
    let Some(event) = flow.after_system.take() else { return (flow, effects) };
    let (flow, more) = step_inner(app, flow, event);
    effects.extend(more);
    (flow, effects)
}

/// The one app never starts the install system without a system chosen
/// (after a reopen the choice is gone, and the start failed at once, over
/// and over, with "no system is chosen to install"): "Choose a system"
/// comes first, as Install on Found leads there, then Found as the
/// installer's with the device where it is.
fn system_first(mut flow: Flow, mut effects: Vec<Effect>) -> (Flow, Vec<Effect>) {
    // The terminal likewise, while its system isn't settled (a board found
    // in download mode goes to its install system without passing Found).
    if !flow.needs_system() || !effects.iter().any(|e| matches!(e, Effect::BootInstallEnv(_))) {
        return (flow, effects);
    }
    let Some(device) = flow.state.device().cloned() else { return (flow, effects) };
    effects.retain(|e| !matches!(e, Effect::BootInstallEnv(_)));
    let mode = flow.ctx().at.unwrap_or(UsbMode::Dfu);
    if flow.one_app {
        flow.app = Some(App::Installer);
    }
    let (selected, channel) = flow.system_start(&device);
    flow.state = State::ChooseSystem { device, mode, selected, channel };
    let (flow, more) = ahead(flow, selected);
    effects.extend(more);
    (flow, effects)
}

/// A refusal is a failure with its reason: noted, and stepped again as the
/// failure. Here, in a frame of its own: [`step_arms`]' is deep, and steps
/// taken from within it stacked up beyond a thread's stack (a refused
/// whole-device install nests three).
fn step_inner(app: App, flow: Flow, event: Event) -> (Flow, Vec<Effect>) {
    // The one app: which program's flow runs follows what the user chose.
    let chosen = flow.app_for(app);
    let (flow, event) = match device_picks(app, flow, event) {
        Ok(done) => return done,
        Err(back) => back,
    };
    let (flow, event) = match failed_starts(app, flow, event) {
        Ok(done) => return done,
        Err(back) => back,
    };
    let (mut flow, event) = match storage_events(app, flow, event) {
        Ok(done) => return done,
        Err(back) => back,
    };
    match event {
        Event::InstallRefused(reason) => {
            flow.install_problem = Some(reason);
            flow.install_untouched = false;
            step(chosen, flow, Event::InstallFinished { ok: false })
        }
        Event::InstallRefusedUntouched(reason) => {
            let (mut flow, out) = step(chosen, flow, Event::InstallRefused(reason));
            flow.install_untouched = matches!(flow.state, State::InstallFailed { .. });
            (flow, out)
        }
        Event::SplitRefused(reason) => {
            flow.split_problem = Some(reason);
            step(chosen, flow, Event::SplitFinished { ok: false })
        }
        other => step_arms(app, flow, other),
    }
}

/// A start that failed is never started again by the device alone
/// (2026-12-31, an iPad Air: gaster gave up, the iPad enumerated anew in the
/// same DFU session 0.3 s later, and the ramdisk was started a second time
/// with nobody asked). Err: not decided here, handed back.
///
/// - After a failed start ([`Flow::dfu_spent`]) the device seen in DFU or
///   pwned DFU mode again is noted where it is, and the round waits: Start
///   ("Try again") is the person's.
/// - The device runs its own iOS while the ramdisk is being started on it
///   ([`Event::RunsIos`]): that start has failed, said at once (the tool
///   that still runs for it is stopped by the runtime as the start is left).
fn failed_starts(app: App, mut flow: Flow, event: Event) -> Result<(Flow, Vec<Effect>), (Flow, Event)> {
    match event {
        Event::Attached { device, mode: mode @ (UsbMode::Dfu | UsbMode::PwnedDfu) } if flow.dfu_spent.as_ref() == Some(&device.id) => {
            let State::DfuAgain { device: known, why, again, by_hand, recovery: None, .. } = flow.state.clone() else {
                return Err((flow, Event::Attached { device, mode }));
            };
            if known.id != device.id {
                return Err((flow, Event::Attached { device, mode }));
            }
            flow.at = Some((device.id.clone(), mode));
            flow.state = State::DfuAgain { device: carried(&known, device), why, seen: Some(mode), recovery: None, again, awaits_start: false, by_hand, started: false };
            Ok((flow, Vec::new()))
        }
        // Back in its own system in the middle of a round, for a program
        // that asks which way (the command line): that try missed, by
        // whichever way it was, and the way is the person's to choose
        // again, not the buttons' run once more by itself.
        Event::Attached { ref device, mode: UsbMode::Normal } if flow.options.wait_for_start && matches!(&flow.state, State::DfuAgain { device: known, recovery: None, .. } if known.id == device.id) => {
            let State::DfuAgain { device: known, why, seen, again, by_hand, .. } = flow.state.clone() else { unreachable!("checked") };
            flow.dfu_spent = None;
            if by_hand && seen != Some(UsbMode::Normal) && recovery::way(known.sequence) == recovery::Way::Buttons {
                flow.last_by_hand = true;
                flow.options.skip_recovery = false;
                flow.at = Some((device.id.clone(), UsbMode::Normal));
                flow.state = State::DfuAgain { device: carried(&known, device.clone()), why, seen: Some(UsbMode::Normal), recovery: None, again: true, awaits_start: true, by_hand: false, started: false };
                return Ok((flow, Vec::new()));
            }
            if !by_hand && (again || seen == Some(UsbMode::Recovery)) {
                flow.last_by_hand = false;
            }
            Err((flow, event))
        }
        // Start on a round that waits for it: the way as it is chosen now
        // is the one taken (`Flow::last_by_hand`).
        Event::Continue if matches!(flow.state, State::DfuAgain { recovery: None, awaits_start: true, .. }) => {
            flow.last_by_hand = flow.options.skip_recovery;
            flow.dfu_spent = None;
            Err((flow, event))
        }
        // Seen in another mode: whatever DFU session comes next is new.
        Event::Attached { ref device, .. } if flow.dfu_spent.as_ref() == Some(&device.id) => {
            flow.dfu_spent = None;
            Err((flow, event))
        }
        // The person acts on the round: what comes of it is theirs.
        Event::Continue | Event::Retry | Event::SetOptions(_) | Event::OptionsDone | Event::Cancel if flow.dfu_spent.is_some() => {
            flow.dfu_spent = None;
            Err((flow, event))
        }
        Event::RunsIos(id) => {
            let starting = matches!(&flow.state, State::WaitingForIpados { device, .. } if device.id == id) && flow.helper() == Some(Helper::Ramdisk);
            if !starting {
                return Ok((flow, Vec::new()));
            }
            flow.at = Some((id, UsbMode::Normal));
            Ok(step(flow.app_for(app), flow, Event::ChainFailed("it restarted normally instead".into())))
        }
        other => Err((flow, other)),
    }
}

/// Which device the run is for, for a program with a picker
/// ([`Options::picks_device`]). Err: not decided here, handed back.
///
/// - While more devices are on USB than the flow was told of, the first
///   one told is not settled on: it waits among the several, with nothing
///   fetched, read or asked for it ([`Flow::reading_devices`]).
/// - One that was settled on as the only one stays the run's when another
///   is plugged in: it is the pick from then on, and the others are beside
///   it, in the way only of a tool that takes any device.
/// - After a pick, no other device is the flow's.
fn device_picks(app: App, mut flow: Flow, event: Event) -> Result<(Flow, Vec<Effect>), (Flow, Event)> {
    if let Event::RunsOn { device, name } = event {
        flow.running.retain(|(id, _)| *id != device);
        flow.running.extend(name.map(|name| (device, name)));
        return Ok((flow, Vec::new()));
    }
    if let Event::Detached { id } = &event {
        flow.running.retain(|(known, _)| known != id);
    }
    if !flow.options.picks_device {
        return Err((flow, event));
    }
    // The run's own device, settled on: by a pick, or as the only one.
    let own = match &flow.state {
        State::Connect | State::Several { .. } | State::Unsupported { .. } | State::UsbAccessNeeded => None,
        state => state.device().filter(|device| !device.id.0.is_empty()).cloned(),
    };
    match event {
        // Told while others on USB are not: among the several, for now.
        // (Not a board in its download mode, which waits for nobody.)
        Event::Attached { device, mode } if matches!(flow.state, State::Connect) && flow.chosen.is_none() && flow.free_others() >= 2 && !device.model.download_mode() => {
            flow.state = State::Several { devices: vec![Seen { device, mode }] };
            Ok((flow, Vec::new()))
        }
        // Another device beside the run's own: never the run's.
        // (One of the own device's board, where that told no ECID, may be
        // the device itself under its ECID: left to the state it is in.)
        Event::Attached { ref device, .. } if own.as_ref().is_some_and(|own| own.id != device.id && !(own.id.0.contains('-') && own.board == device.board)) => {
            let own = own.expect("checked");
            if flow.chosen.is_none() {
                flow.chosen = Some(own.id.clone());
                flow.chosen_device = Some(Box::new(own));
                flow.beside = std::mem::take(&mut flow.others);
            }
            Ok((flow, Vec::new()))
        }
        // The runtime lists others while one is the run's already: it
        // stays the run's, and they are beside it.
        Event::Others(others) if own.is_some() && !others.is_empty() => {
            let own = own.expect("checked");
            if flow.chosen.is_none() {
                flow.chosen = Some(own.id.clone());
                flow.chosen_device = Some(Box::new(own));
            }
            flow.others = Vec::new();
            Err((flow, Event::Beside(others)))
        }
        // Fewer on USB again: one that waited among the several alone is
        // the only one, and found as that.
        Event::Others(others) => {
            flow.others = others;
            let mut out = Vec::new();
            others_changed(&mut flow, &mut out);
            let alone = match &flow.state {
                State::Several { devices } if devices.len() == 1 && flow.free_others() < 2 => devices.first().cloned(),
                _ => None,
            };
            if let Some(Seen { device, mode }) = alone {
                flow.state = State::Connect;
                let (flow, more) = step(flow.app_for(app), flow, Event::Attached { device, mode });
                out.extend(more);
                return Ok((flow, out));
            }
            Ok((flow, out))
        }
        // The pick: what its Linux calls itself was told for the picker,
        // and is the run's device's from here.
        Event::ChooseDevice(ref id) if flow.runs_on(id).is_some() => {
            flow.runs = flow.runs_on(id).map(str::to_owned);
            Err((flow, event))
        }
        // The wait for the others is over: asked with what is known.
        Event::Timeout if flow.reading_devices() => {
            flow.devices_waited = true;
            Ok((flow, Vec::new()))
        }
        other => Err((flow, other)),
    }
}

/// Why an install into a disk file failed where the install system this
/// run started for the file takes none.
pub const NO_DISK_INTERFACE: &str = "the install system started for the disk file has no disk interface";

/// The Storage question's own events, and what the install's worker says
/// of a storage it can't use. Err: not one of them (or one that ends as
/// another event), handed back.
fn storage_events(app: App, mut flow: Flow, event: Event) -> Result<(Flow, Vec<Effect>), (Flow, Event)> {
    let chosen = flow.app_for(app);
    match event {
        // A disk file on this computer, where the question offers it. What
        // was agreed or approved for the device's storage is void with it:
        // nothing of the device is written.
        Event::UseDiskFile => {
            let offered = flow.storage_choices(app).is_some_and(|rows| rows.iter().any(|row| row.value == rules::Storage::DiskFile && row.available));
            if !offered {
                return Ok((flow, Vec::new()));
            }
            flow.disk_install = true;
            (flow.agreed, flow.approval, flow.erase_for) = (None, None, None);
            (flow.whole_ipad, flow.install_problem) = (false, None);
            let mut out = vec![Effect::UseDiskFile];
            let reopen = |flow: &mut Flow, device: Device, account: Account, out: &mut Vec<Effect>| {
                out.push(Effect::OpenInstall(device.id.clone()));
                flow.state = State::CreateAccount { device, account, env: None, erase_approved: false, slow: false };
            };
            match flow.state.clone() {
                // As a run started with --disk goes on from Found: the
                // round for the install, with nothing agreed for the storage.
                State::Found { device, mode, .. } => {
                    let next = match rules::found(chosen, &flow.options, &device, mode, false).can_skip {
                        true => {
                            flow.state = State::Found { device, mode, confirm_skip: true, restart: false };
                            Event::ConfirmSkip
                        }
                        false => Event::Continue,
                    };
                    let (flow, more) = step(chosen, flow, next);
                    out.extend(more);
                    return Ok((flow, out));
                }
                // The install system runs: it is opened again, for the
                // file. One that can't take a disk file as it runs says
                // so ([`Event::NoDiskInterface`]).
                State::CreateAccount { device, account, .. } => reopen(&mut flow, device, account, &mut out),
                State::NotPrepared { device, .. } => reopen(&mut flow, device, Account::default(), &mut out),
                _ => {}
            }
            Ok((flow, out))
        }
        // The answer for a device the install takes whole: noted, and from
        // Found the round for the install, as the disk file's.
        Event::TakeDevice => {
            let erase = flow.storage_choices(app).is_some_and(|rows| rows.iter().any(|row| row.value == rules::Storage::Erase && row.available));
            let Some(device) = flow.state.device().filter(|device| erase && takes_own_system(device)).cloned() else { return Ok((flow, Vec::new())) };
            flow.storage_taken = Some(device.board.clone());
            let State::Found { mode, .. } = flow.state else { return Ok((flow, Vec::new())) };
            let next = match rules::found(chosen, &flow.options, &device, mode, false).can_skip {
                true => {
                    flow.state = State::Found { device, mode, confirm_skip: true, restart: false };
                    Event::ConfirmSkip
                }
                false => Event::Continue,
            };
            Ok(step(chosen, flow, next))
        }
        Event::StorageUnreadable { device: id, why } => {
            let Some(device) = flow.state.device().filter(|known| known.id == id).cloned() else { return Ok((flow, Vec::new())) };
            let before = flow.state.clone();
            let asked = match &before {
                State::Found { mode: UsbMode::Install, .. } => Some(State::CreateAccount { device, account: Account::default(), env: None, erase_approved: false, slow: false }),
                State::CreateAccount { account, .. } => Some(State::CreateAccount { device, account: account.clone(), env: None, erase_approved: false, slow: false }),
                State::NotPrepared { .. } => Some(State::NotPrepared { device, env: None }),
                _ => None,
            };
            let on_install_system = asked.is_some() && !flow.disk_install;
            // Nothing of it is erased or written on: what was agreed for
            // it is void.
            (flow.agreed, flow.approval, flow.erase_for, flow.whole_ipad) = (None, None, None, false);
            if let Some(state) = asked.filter(|_| !flow.disk_install) {
                flow.state = state;
                flow.storage_unreadable = Some(id.clone());
                // Asked again, where a row is left to take.
                if flow.storage_choices(app).is_some() {
                    flow.install_problem = Some(why);
                    return Ok((flow, Vec::new()));
                }
                flow.state = before;
            }
            // (Said late, in a state that asks nothing of the storage,
            // it greys nothing: only where its install fails here.)
            flow.storage_unreadable = on_install_system.then_some(id);
            Err((flow, Event::InstallRefusedUntouched(why)))
        }
        // No disk file on the install system as it runs: the round for
        // the install again, from where the device is. Its start brings
        // the install system with the disk program.
        Event::NoDiskInterface(id) => {
            let device = match &flow.state {
                State::Found { device, mode: UsbMode::Install, .. } | State::CreateAccount { device, .. } | State::NotPrepared { device, .. } if device.id == id && flow.disk_install => device.clone(),
                _ => return Ok((flow, Vec::new())),
            };
            // The one this run started for the file: another start would
            // bring the same again. It failed, with nothing written.
            if flow.disk_started.as_ref() == Some(&id) {
                flow.state = State::CreateAccount { device, account: Account::default(), env: None, erase_approved: false, slow: false };
                return Err((flow, Event::InstallRefusedUntouched(NO_DISK_INTERFACE.to_owned())));
            }
            let ctx = flow.ctx();
            let (state, effects) = to_dfu(&ctx, device, Again::Install, ctx.at);
            flow.state = state;
            Ok((flow, effects))
        }
        other => Err((flow, other)),
    }
}

fn step_arms(app: App, flow: Flow, event: Event) -> (Flow, Vec<Effect>) {
    let mut out = Vec::new();
    let fetch = |assets: Vec<Asset>| assets.into_iter().map(Effect::Fetch);
    // The one app: which program's flow runs follows what the user chose.
    let app = flow.app_for(app);
    // (In functions of their own: this one's frame is deep enough.)
    let (flow, event) = match split_marks(flow, event) {
        Ok(done) => return done,
        Err(back) => back,
    };
    let (flow, event) = match waits_that_end(flow, event) {
        Ok(done) => return done,
        Err(back) => back,
    };
    let (flow, event) = match a11_question(app, flow, event) {
        Ok(done) => return done,
        Err(back) => back,
    };
    let (mut flow, event) = match agreed_storage(app, flow, event) {
        Ok(done) => return done,
        Err(back) => back,
    };
    match event {
        Event::Started => {
            // The one app reads orchard's list, and holds back what comes
            // from a system's release until one is chosen.
            // The terminal too, where its system is asked for or named:
            // the list says where a named one is.
            if flow.one_app || flow.asks_system || flow.only_system.is_some() {
                flow.assets.held = flow.system.is_none();
                out.push(Effect::FetchSystems);
            }
            // The launcher installs nothing: only what starts the device,
            // which is the board's and its start's (fetched once it is known).
            let first: &[Asset] = match app {
                App::Launcher => &[],
                // Only making room: no system, nothing of one.
                _ if flow.options.only_room => &[],
                _ if flow.root_waits() => &[],
                _ => &assets::AT_START,
            };
            out.extend(fetch(flow.assets.start(first)));
            return (flow, out);
        }
        Event::Space(space) => {
            flow.space = space;
            return (flow, out);
        }
        Event::Release(release) => {
            flow.release = Some(release);
            // Not for the device that is there: it stops as for a system
            // the list rules out, unless the install is past its start.
            if app == App::Installer && !matches!(flow.state, State::ChooseSystem { .. } | State::Installing { .. } | State::InstallFailed { .. } | State::Starting { .. }) {
                not_for_device(&mut flow);
            }
            return (flow, out);
        }
        Event::Systems(list) if !flow.one_app => return terminal_systems(app, flow, list),
        Event::Systems(list) => {
            // "Choose a system" can open before the list is in (1.2's link):
            // its channel is then only Channel's default, no choice at all.
            let listed_before = !flow.systems.is_empty();
            let only = flow.only_system.clone();
            flow.systems = list.into_iter().filter(|s| only.as_ref().is_none_or(|id| s.is(id))).collect();
            flow.systems_problem = None;
            // A link's system is chosen as the list comes in: Found offers
            // its channel, and installing goes on from there.
            if let (Some(_), None, Some(system)) = (&only, &flow.system, flow.systems.first()) {
                let chosen = Chosen { id: system.id.clone(), channel: system.pick(flow.channel) };
                return use_system(flow, chosen);
            }
            if let State::ChooseSystem { device, selected, channel, .. } = &flow.state {
                let mut at = (*selected).min(flow.systems.len().saturating_sub(1));
                if flow.unavailable_at(at, device) {
                    at = flow.first_available(device).unwrap_or(at);
                }
                // The channel picked on the screen, once it had a list; else the
                // one asked for (a link, --channel), else the system's first
                // (orchard's list: Omarchy A's edge), never that placeholder.
                let wanted = if listed_before { Some(*channel) } else { flow.system.as_ref().map(|c| c.channel).or(flow.channel) };
                let picked = flow.channel_of(at, wanted);
                if let State::ChooseSystem { selected, channel, .. } = &mut flow.state {
                    *selected = at;
                    *channel = picked;
                }
                return ahead(flow, at);
            }
            return (flow, out);
        }
        Event::SystemsFailed(why) => {
            flow.systems_problem = Some(why);
            return (flow, out);
        }
        // 1.2's link: the steps into download mode (5.23), the system
        // chosen first in the one app, since nothing may wait once the
        // device is in download mode.
        Event::DownloadSteps(ref board) if app == App::Installer && matches!(flow.state, State::Connect) => {
            let Some(device) = flow.download_boards.iter().find(|d| d.board == *board).cloned() else { return (flow, out) };
            if flow.one_app {
                flow.app = Some(App::Installer);
            }
            if (flow.one_app && flow.system.is_none()) || flow.system_open() {
                let (selected, channel) = flow.system_start(&device);
                flow.state = State::ChooseSystem { device, mode: UsbMode::PwnedDfu, selected, channel };
                return ahead(flow, selected);
            }
            flow.state = State::DownloadSteps { device };
        }
        Event::BackupProgress(percent) => {
            if matches!(flow.state, State::Installing { percent: 0, streamed: false, .. }) {
                flow.backup = Some(percent.min(100));
            }
            return (flow, out);
        }
        // Found: install a system, or start the one installed. From the
        // launcher's screens: install a new one.
        // (The terminal's launcher, where it asks for the system in the
        // flow: from its list, or with nothing installed.)
        Event::Install
            if (flow.one_app && flow.asks_install_or_start())
                || ((flow.one_app || flow.asks_system) && matches!(flow.state, State::ChooseEntry { .. } | State::NothingInstalled { .. })) =>
        {
            let device = flow.state.device().cloned().expect("a device");
            let mode = flow.ctx().at.unwrap_or(UsbMode::Normal);
            flow.app = Some(App::Installer);
            flow.system_chosen = false;
            let (selected, channel) = flow.system_start(&device);
            flow.state = State::ChooseSystem { device, mode, selected, channel };
            return ahead(flow, selected);
        }
        Event::StartSystem if flow.asks_install_or_start() && flow.only_system.is_none() => {
            flow.app = Some(App::Launcher);
            return step_inner(App::Launcher, flow, Event::Continue);
        }
        // In DFU mode, Continue starts what is installed.
        Event::Continue if flow.one_app && flow.app.is_none() && app == App::Launcher => {
            flow.app = Some(App::Launcher);
        }
        Event::SelectSystem(at) if at < flow.systems.len() => {
            let wanted = match &flow.state {
                // One the device can't install can't be chosen: the list says why.
                State::ChooseSystem { device, .. } if flow.unavailable_at(at, device) => return (flow, out),
                State::ChooseSystem { channel, .. } => *channel,
                _ => return (flow, out),
            };
            let channel = flow.channel_of(at, Some(wanted));
            if let State::ChooseSystem { selected, channel: c, .. } = &mut flow.state {
                *selected = at;
                *c = channel;
            }
            return ahead(flow, at);
        }
        Event::SetChannel(wanted) => {
            let at = match &flow.state {
                State::ChooseSystem { selected, .. } => *selected,
                _ => return (flow, out),
            };
            if !flow.systems.get(at).is_some_and(|s| s.named(wanted).is_some()) {
                return (flow, out);
            }
            if let State::ChooseSystem { channel, .. } = &mut flow.state {
                *channel = wanted;
            }
            // Fetched ahead from now on is the new channel's (a failed fetch
            // of the other one is started again with it).
            return ahead_with(flow, at, Some(wanted));
        }
        // The system is chosen: its release from now on, then Found as the
        // installer's ("Make room").
        Event::Continue if matches!(flow.state, State::ChooseSystem { .. }) => {
            let State::ChooseSystem { device, selected, channel, .. } = flow.state.clone() else { unreachable!() };
            let Some(system) = flow.systems.get(selected).filter(|s| s.unavailable_on(&device).is_none()) else { return (flow, out) };
            let chosen = Chosen { id: system.id.clone(), channel };
            // What was fetched ahead is taken as it is; another choice now.
            let (mut flow, out) = if flow.system.as_ref() == Some(&chosen) { (flow, Vec::new()) } else { use_system(flow, chosen) };
            flow.system_chosen = true;
            return leave_list(app, flow, out);
        }
        // Another device while the terminal's list is up: one of them is
        // picked first, as on Found; the list opens again for it.
        Event::Attached { ref device, mode } if !flow.one_app && matches!(&flow.state, State::ChooseSystem { device: first, .. } if !first.id.0.is_empty() && first.id != device.id) => {
            let State::ChooseSystem { device: first, mode: at, .. } = flow.state.clone() else { unreachable!() };
            let at = flow.ctx().at.unwrap_or(at);
            flow.state = State::Several { devices: vec![Seen { device: first, mode: at }, Seen { device: device.clone(), mode }] };
            return (flow, out);
        }
        Event::Welcome => {
            flow.welcome = app == App::Installer;
            return (flow, out);
        }
        Event::Continue if flow.welcome => {
            flow.welcome = false;
            return (flow, out);
        }
        Event::SetOptions(ref options) => {
            // The orchard follows the system's channel (or what was given at
            // the start), never the Options.
            let orchard = flow.options.orchard.clone();
            let before = std::mem::replace(&mut flow.options, options.clone());
            flow.options.orchard = orchard;
            // How the program asks, what it starts from and what it is for
            // are the program's, not a choice.
            flow.options.keep_program(&before);
            // A helper app (Dopamine, Amethyst), chosen during a round into
            // DFU mode for the split, ends that round (update_plain); any
            // other choice waits for the next step.
            let leaves_round = matches!(&flow.state, State::DfuAgain { device, why: Again::Prepare | Again::RetryPrepare, .. }
                if rules::helper(&flow.options, device).is_some_and(Helper::is_app));
            // 8.16/8.17: the helper chosen there holds for this round; the
            // helper app is put on the device (again, where its signature ran out).
            if let State::SplitInterrupted { device, .. } = &flow.state {
                if rules::helper(&flow.options, device).is_some_and(Helper::is_app) {
                    out.push(Effect::InstallHelper(device.id.clone()));
                }
            }
            if !leaves_round {
                return (flow, out);
            }
        }
        // The tools of what was chosen, in place of the ones fetched for
        // what was in effect before (the same ones are there at once).
        Event::OptionsDone => {
            if flow.state.device().is_some() {
                flow.assets.set(Asset::Palera1n, AssetState::Fetching);
                out.push(Effect::Fetch(Asset::Palera1n));
            }
            return (flow, out);
        }
        // The restart into recovery mode didn't go out (no run from there yet).
        Event::RecoveryFailed(why) if matches!(flow.state, State::DfuAgain { recovery: None, .. }) => {
            flow.power_cord |= matches!(&flow.state, State::DfuAgain { device, seen: Some(UsbMode::Normal), .. } if device.sequence == Sequence::Cable);
            flow.enter_problem = Some(why);
            flow.linux_password = None;
            // It didn't go: Start again (the device still runs iOS or Linux).
            if let State::DfuAgain { seen: Some(UsbMode::Normal | UsbMode::Installed), awaits_start, .. } = &mut flow.state {
                *awaits_start = true;
            }
            return (flow, out);
        }
        Event::Runs(name) => {
            flow.runs = name;
            return (flow, out);
        }
        // A running Linux of ours wants its user's password before it
        // restarts into recovery mode: asked over the round's screen.
        Event::LinuxNeedsPassword { user } => {
            if matches!(flow.state, State::DfuAgain { seen: Some(UsbMode::Installed), recovery: None, .. }) {
                flow.linux_password = Some(LinuxPassword { user, ..LinuxPassword::default() });
                flow.enter_problem = None;
            }
            return (flow, out);
        }
        Event::EditLinuxPassword(password) => {
            if let Some(asked) = flow.linux_password.as_mut().filter(|asked| !asked.busy) {
                asked.password = password;
            }
            return (flow, out);
        }
        Event::Continue if flow.linux_password.is_some() => {
            let id = flow.state.device().map(|d| d.id.clone());
            if let (Some(asked), Some(id)) = (flow.linux_password.as_mut().filter(|asked| !asked.busy && !asked.password.is_empty()), id) {
                asked.busy = true;
                asked.problem = None;
                out.push(Effect::RestartLinuxWithPassword { id, password: asked.password.clone() });
            }
            return (flow, out);
        }
        Event::LinuxPasswordRefused => {
            if let Some(asked) = flow.linux_password.as_mut() {
                *asked = LinuxPassword { user: asked.user.take(), problem: Some(NOT_THE_PASSWORD.to_owned()), ..LinuxPassword::default() };
            }
            return (flow, out);
        }
        // Not asked after all (Esc): the round's screen again, where Start
        // tries once more and the buttons are the other way.
        Event::Cancel if flow.linux_password.is_some() => {
            flow.linux_password = None;
            if let State::DfuAgain { awaits_start, started, .. } = &mut flow.state {
                *awaits_start = true;
                *started = false;
            }
            return (flow, out);
        }
        // It can't be restarted from here at all: the buttons do it, and
        // the round shows their steps with why.
        Event::LinuxRefused(refusal, why) => {
            if let State::DfuAgain { seen: Some(UsbMode::Installed), recovery: None, awaits_start, by_hand, started, .. } = &mut flow.state {
                (*awaits_start, *by_hand, *started) = (false, true, false);
                flow.linux_password = None;
                flow.linux_refusal = Some(refusal);
                flow.enter_problem = Some(why);
            }
            return (flow, out);
        }
        Event::AskEntry => {
            flow.ask_entry = true;
            return (flow, out);
        }
        // The account typed before its form is there (the device is on its
        // way into the install system: kDFU, download mode, a round into
        // DFU mode): kept for the device, and in the form when it opens.
        Event::EditAccount(ref account) if !matches!(flow.state, State::CreateAccount { .. } | State::ConfirmErase { .. }) => {
            if let Some(device) = flow.state.device() {
                flow.answered = Some((device.clone(), account.clone()));
            }
            return (flow, out);
        }
        Event::EntriesListed(entries)
            if flow.ask_entry && entries.len() == 1 && matches!(flow.state, State::Launching { .. }) =>
        {
            if let State::Launching { device } = flow.state.clone() {
                flow.state = State::ChooseEntry { device, entries, selected: 0 };
            }
            return (flow, out);
        }
        // Nothing the user confirms goes on while other devices are on USB
        // (the screen that asks is covered by "More than one device").
        Event::Continue if flow.refusing() => return (flow, out),
        // The buttons alone: Start begins the countdown through their
        // steps, each row lit for its time; Stop (Esc) ends it. DFU mode
        // ends it as it ends the round; the last row waited in vain, and
        // that try didn't work.
        Event::Continue if flow.hand_waits() => {
            flow.hand = Some(recovery::Hand { row: 1, again: false });
            return (flow, out);
        }
        Event::Timeout if flow.hand.is_some_and(|h| h.running()) => {
            let sequence = flow.state.device().map(|d| d.sequence);
            flow.hand = flow.hand.zip(sequence).map(|(hand, sequence)| hand.next(sequence));
            return (flow, out);
        }
        Event::Cancel if flow.hand.is_some_and(|h| h.running()) => {
            flow.hand = None;
            return (flow, out);
        }
        Event::Others(others) => {
            flow.others = others;
            others_changed(&mut flow, &mut out);
            return (flow, out);
        }
        Event::Beside(beside) => {
            flow.beside = beside;
            others_changed(&mut flow, &mut out);
            return (flow, out);
        }
        // One of several is the one: found as if it were alone. The rest
        // are beside it until the runtime says who is.
        Event::ChooseDevice(ref id) => {
            let picked = match &flow.state {
                State::Several { devices } => devices.iter().find(|s| s.device.id == *id).cloned(),
                _ => None,
            };
            let Some(Seen { device, mode }) = picked else { return (flow, out) };
            flow.chosen = Some(device.id.clone());
            flow.chosen_device = Some(Box::new(device.clone()));
            flow.beside = std::mem::take(&mut flow.others);
            flow.at = Some((device.id.clone(), mode));
            flow.state = found(device, mode).0;
        }
        Event::AssetReady(asset) => {
            flow.assets.set(asset, AssetState::Ready);
            if flow.boot_waiting.is_some() && flow.assets.ready_to_boot_ipados() {
                let waiting: Vec<Effect> = flow.boot_waiting.take().into_iter().collect();
                route(&mut flow, waiting, &mut out);
            }
            if flow.write_waiting && flow.assets.ready_to_write() {
                flow.write_waiting = false;
                out.push(Effect::PrepareInstall);
                // An install started meanwhile goes right after.
                if let Some(account) = flow.start_waiting.take() {
                    out.push(Effect::StartInstall(account));
                }
            }
            return (flow, out);
        }
        Event::AccountNeeded if matches!(flow.state, State::Found { mode: UsbMode::Install, .. }) => flow.resuming = true,
        // The device runs iOS again while its start was under way: the
        // start didn't work, whatever the tool said last (a loader that
        // took over and then restarted the device says nothing).
        Event::Attached { ref device, mode: UsbMode::Normal }
            if matches!(&flow.state, State::CreateAccount { device: d, env: None, .. } if d.id == device.id)
                || (app == App::Launcher && matches!(&flow.state, State::Launching { device: d } if d.id == device.id)) =>
        {
            flow.at = Some((device.id.clone(), UsbMode::Normal));
            return step(app, flow, Event::ChainFailed("it restarted normally instead".into()));
        }
        // A start that didn't work: its reason shows on DFU mode again (both
        // apps; the launcher's start runs from Launching until m1n1 took the entry).
        Event::ChainFailed(ref reason)
            if matches!(flow.state, State::WaitingForIpados { .. } | State::CreateAccount { env: None, .. })
                || (app == App::Launcher && matches!(flow.state, State::Launching { .. } | State::Starting { .. })) =>
        {
            flow.start_problem = Some(reason.clone());
            // The session it ran in is spent (`Flow::dfu_spent`).
            // (Not where it is seen running something by now: DFU mode
            // after that is entered anew.)
            let elsewhere = flow.at.as_ref().is_some_and(|(_, mode)| !matches!(mode, UsbMode::Dfu | UsbMode::PwnedDfu));
            flow.dfu_spent = flow.state.device().filter(|_| !elsewhere).map(|device| device.id.clone());
        }
        Event::SplitChecked(check) => return split_checked(app, flow, check),
        // Found running iPadOS: Continue waits for what the iPad's copy of the
        // split's record says (a split under way is never sent into recovery mode).
        Event::Continue
            if flow.split_checks
                && app == App::Installer
                && matches!(flow.state, State::Found { mode: UsbMode::Normal, restart: false, confirm_skip: false, .. })
                && !matches!(flow.split_check, Some(SplitCheck::Clear { .. } | SplitCheck::Unknown { .. })) =>
        {
            flow.continue_waiting = true;
            return (flow, out);
        }
        // 8.16: Continue goes into DFU mode, where the helper starts again.
        Event::Continue if matches!(&flow.state, State::SplitInterrupted { device, .. } if !rules::helper(&flow.options, device).is_some_and(Helper::is_app)) => {
            let State::SplitInterrupted { device, .. } = flow.state.clone() else { unreachable!() };
            let ctx = flow.ctx();
            let (state, effects) = to_dfu(&ctx, device, Again::CheckSplit, ctx.at);
            flow.state = state;
            out.extend(effects);
            return (flow, out);
        }
        // 8.19b: Omarchy A in the space already free, by the same way to the helper.
        Event::Continue if matches!(&flow.state, State::SplitStopped { record, .. } if record.installs_in_free_space()) => {
            let State::SplitStopped { device, record } = flow.state.clone() else { unreachable!() };
            flow.resume = Some(Resume { record, in_free_space: true });
            let ctx = flow.ctx();
            let (state, effects) = if rules::helper(&flow.options, &device).is_some_and(Helper::is_app) {
                helper_setup(device)
            } else {
                to_dfu(&ctx, device, Again::CheckSplit, ctx.at)
            };
            flow.state = state;
            out.extend(effects);
            return (flow, out);
        }
        // S3: the helper answers again with a split to continue: at the
        // approved size, without asking (8.18); the companion refuses it if the
        // storage changed, and the split screen shows why.
        Event::IpadosReady { .. }
            if flow.resume.is_some()
                && matches!(
                    flow.state,
                    State::WaitingForIpados { .. }
                        | State::HelperSteps { .. }
                        | State::HelperInstalling { .. }
                        | State::SplitInterrupted { .. }
                        | State::Found { mode: UsbMode::Normal, .. }
                ) =>
        {
            let resume = flow.resume.take().expect("a split to continue");
            let device = flow.state.device().cloned().expect("a device");
            flow.companion = true;
            flow.continuing = Some(resume.ipados_gb());
            flow.split_problem = None;
            flow.state = State::Splitting { device, omarchy_gb: resume.omarchy_gb(), link: Link::Up, reopened: false, progress: None };
            out.push(Effect::ContinueSplit { apfs_bytes: resume.apfs_bytes(), splittable_bytes: resume.record.splittable_bytes });
            return (flow, out);
        }
        // Only on the split screen, for a snapshot the companion said may go
        // (or may go after a restart), and once at a time.
        Event::AskRemoveSnapshot(ask) => {
            if let State::ChooseSplit { layout, .. } = &flow.state {
                flow.confirming_snapshot = ask && !flow.snapshot_busy() && layout.snapshot.as_ref().is_some_and(|s| s.removable);
            }
            return (flow, out);
        }
        Event::RemoveSnapshot => {
            if let State::ChooseSplit { layout, .. } = &flow.state {
                if let Some(snapshot) = layout.snapshot.as_ref().filter(|s| s.removable).filter(|_| !flow.snapshot_busy()) {
                    out.push(Effect::RemoveSnapshot { name: snapshot.name.clone() });
                    flow.removing_snapshot = true;
                    flow.confirming_snapshot = false;
                    flow.snapshot_problem = None;
                }
            }
            return (flow, out);
        }
        Event::AskRestartSnapshot(ask) => {
            if let State::ChooseSplit { layout, .. } = &flow.state {
                flow.confirming_restart = ask && !flow.snapshot_busy() && layout.snapshot.as_ref().is_some_and(|s| s.runs_from && !s.removable);
            }
            return (flow, out);
        }
        Event::RestartSnapshot => {
            if let State::ChooseSplit { layout, .. } = &flow.state {
                if let Some(snapshot) = layout.snapshot.as_ref().filter(|s| s.runs_from && !s.removable).filter(|_| !flow.snapshot_busy()) {
                    out.push(Effect::RenameSnapshot { name: snapshot.name.clone() });
                    flow.renaming_snapshot = true;
                    flow.confirming_restart = false;
                    flow.snapshot_problem = None;
                    flow.snapshot_approved = true;
                }
            }
            return (flow, out);
        }
        Event::SnapshotRefused(reason) => {
            if flow.removing_snapshot || flow.renaming_snapshot {
                flow.removing_snapshot = false;
                flow.renaming_snapshot = false;
                flow.snapshot_approved = false;
                flow.snapshot_problem = Some(reason);
                flow.split_after_snapshot = None;
            }
            return (flow, out);
        }
        // Renamed: the iPad restarts by itself into normal iPadOS. The round
        // into DFU mode for the split follows (back in iPadOS its Start sends
        // it into recovery mode, or it is put into DFU mode by hand), then
        // the start as usual; the approval waits for the installer's app
        // there.
        Event::SnapshotRenamed => {
            if flow.renaming_snapshot {
                if let State::ChooseSplit { device, .. } = flow.state.clone() {
                    flow.renaming_snapshot = false;
                    flow.companion = false;
                    let ctx = flow.ctx();
                    let (state, effects) = to_dfu(&ctx, device, Again::Prepare, None);
                    flow.state = state;
                    out.extend(effects);
                }
            }
            return (flow, out);
        }
        Event::DiskExists(path) => {
            flow.disk_exists = Some(path);
            return (flow, out);
        }
        Event::SystemReady => {
            flow.system_ready = matches!(flow.state, State::Starting { .. });
            return (flow, out);
        }
        Event::SshName(name) => {
            flow.ssh_name = Some(name);
            return (flow, out);
        }
        Event::Restarting(ref id) => {
            flow.restarting = flow.state.device().filter(|d| d.id == *id).cloned();
            return (flow, out);
        }
        Event::Attached { mode, .. } if flow.restarting.is_some() && !matches!(mode, UsbMode::Install | UsbMode::Installed) => {
            flow.restarting = None;
            return step_inner(app, flow, event);
        }
        Event::DiskFile(path) => {
            flow.disk_exists = None;
            flow.disk_file = Some(path);
            return (flow, out);
        }
        Event::Unresponsive(on) => {
            flow.unresponsive = on;
            return (flow, out);
        }
        Event::UsedBy(program) => {
            flow.used_by = program;
            return (flow, out);
        }
        Event::Usbmuxd(problem) => {
            // Answering again ends a start that was running or failed.
            if problem.is_none() {
                flow.usbmuxd_fix = None;
            }
            flow.usbmuxd = problem;
            return (flow, out);
        }
        Event::FixUsbmuxd => {
            if flow.usbmuxd.is_some() && flow.usbmuxd_fix != Some(UsbmuxdFix::Running) {
                flow.usbmuxd_fix = Some(UsbmuxdFix::Running);
                out.push(Effect::FixUsbmuxd);
            }
            return (flow, out);
        }
        Event::UsbmuxdFixFailed(why) => {
            flow.usbmuxd_fix = Some(UsbmuxdFix::Failed(why));
            return (flow, out);
        }
        Event::LockRefused(refusal) => {
            flow.lock_refused = refusal;
            return (flow, out);
        }
        // The runtime quits it; the notice goes when it has let go.
        Event::QuitUser => return (flow, out),
        Event::BootStalled => {
            flow.boot_stalled = true;
            return (flow, out);
        }
        Event::BootResumed => {
            flow.boot_stalled = false;
            return (flow, out);
        }
        Event::StartAttempt(n) => {
            flow.start_attempt = n;
            flow.boot_stalled = false;
            return (flow, out);
        }
        Event::StartLog(tool, lines) => {
            flow.start_tool = tool;
            flow.start_log = lines;
            return (flow, out);
        }
        Event::BootBooting => {
            flow.booting = true;
            return (flow, out);
        }
        Event::StartNote(note) => {
            if flow.start_under_way() {
                flow.start_note = Some(note);
            }
            return (flow, out);
        }
        Event::HeldBack(held) => {
            flow.held_back = held;
            if !held {
                (flow.held_long, flow.held_over) = (false, false);
            }
            return (flow, out);
        }
        Event::AwayLong => {
            flow.away_long = flow.away_timer().is_some();
            return (flow, out);
        }
        Event::EntryStarted => {
            flow.entry_started = true;
            return (flow, out);
        }
        Event::StartsByItself { picker } => {
            if let State::Launching { device } = flow.state.clone() {
                flow.state = State::Starting { device, title: system_name().into() };
                flow.entry_started = true;
                flow.picker = picker;
            }
            return (flow, out);
        }
        Event::CompanionLost => {
            flow.companion = false;
            return (flow, out);
        }
        Event::CompanionBack => {
            flow.companion = true;
            return (flow, out);
        }
        Event::AskWholeIpad(ask) => {
            flow.confirming_whole = ask && (flow.whole_ipad_offered() || flow.whole_ipad_from_here() || flow.erase_offered(app)) && !flow.snapshot_busy() && !flow.confirming_split;
            flow.whole_approved = false;
            return (flow, out);
        }
        Event::ApproveWholeIpad(approved) => {
            flow.whole_approved = approved && flow.confirming_whole;
            return (flow, out);
        }
        Event::UseWholeIpad => {
            if let (true, true, State::ChooseSplit { device, .. }) = (flow.confirming_whole, flow.whole_approved, flow.state.clone()) {
                flow.confirming_whole = false;
                flow.whole_approved = false;
                flow.whole_ipad = true;
                // The way on after "Your iPad is ready": iPadOS still runs, so
                // each board goes as it does after a split.
                let ctx = flow.ctx();
                let (state, effects) = to_install(&ctx, device);
                flow.state = state;
                out.extend(effects);
            } else if flow.confirming_whole && flow.whole_approved && flow.whole_ipad_from_here() {
                // In the install system already: its worker reads the disk
                // again as all room, and EnvReady brings that.
                flow.confirming_whole = false;
                flow.whole_approved = false;
                flow.whole_ipad = true;
                flow.state = match flow.state {
                    State::CreateAccount { device, account, .. } => State::CreateAccount { device, account, env: None, erase_approved: false, slow: false },
                    State::NotPrepared { device, .. } => State::CreateAccount { device, account: Account::default(), env: None, erase_approved: false, slow: false },
                    other => other,
                };
            }
            return (flow, out);
        }
        Event::Cancel if flow.confirming_whole => {
            flow.confirming_whole = false;
            flow.whole_approved = false;
            return (flow, out);
        }
        // A split starts only while the companion can take it.
        Event::Continue if matches!(flow.state, State::ChooseSplit { .. }) && !flow.companion => return (flow, out),
        // A split that erases partitions is confirmed in a dialog first.
        Event::Continue
            if !flow.confirming_split && matches!(&flow.state, State::ChooseSplit { layout, .. } if !layout.outside.is_empty()) =>
        {
            flow.confirming_split = true;
            return (flow, out);
        }
        Event::Cancel if flow.confirming_split => {
            flow.confirming_split = false;
            return step(app, flow, Event::Approve(false));
        }
        Event::AssetFailed(asset, cause, reason) => {
            flow.assets.set(asset, AssetState::Failed(cause, reason));
            // Nothing waits for it: quiet, and fetched again once a step does.
            if flow.options.quiet_fetches && !flow.step_waits_for().contains(&asset) && !flow.quiet_failed.contains(&asset) {
                flow.quiet_failed.push(asset);
            }
            return (flow, out);
        }
        Event::RetryAssets => {
            let failed: Vec<Asset> = assets::ALL
                .iter()
                .copied()
                .filter(|&a| matches!(flow.assets.get(a), AssetState::Failed(..)))
                .collect();
            for &a in &failed {
                flow.assets.set(a, AssetState::NotStarted);
            }
            out.extend(fetch(flow.assets.start(&failed)));
            return (flow, out);
        }
        _ => {}
    }
    if matches!(event, Event::IpadosReady { .. }) {
        // The answer to a removal: the approval it carried is used up.
        if flow.removing_snapshot {
            flow.snapshot_approved = false;
        }
        flow.companion = true;
        flow.removing_snapshot = false;
    }
    let fresh_layout = matches!(event, Event::IpadosReady { .. });
    // A changed split is a new attempt: the old reason no longer applies.
    if matches!(event, Event::SetOmarchySize(_) | Event::Approve(_)) && matches!(flow.state, State::ChooseSplit { .. }) {
        flow.split_problem = None;
    }
    let split_before = SplitBefore::of(&mut flow, &event);
    // Where the device is: the one the state is about, or any while it has none.
    match &event {
        // A board described before USB shows it (5.23) has no id yet.
        Event::Attached { device, mode } if flow.state.device().is_none_or(|d| d.id == device.id || d.id.0.is_empty()) => flow.at = Some((device.id.clone(), *mode)),
        Event::Detached { id } if flow.at.as_ref().is_some_and(|(at, _)| at == id) => flow.at = None,
        _ => {}
    }
    // A new sighting of the device brings a new answer about its split.
    match &event {
        Event::Attached { device, .. } if flow.state.device().is_none_or(|d| d.id == device.id) => flow.split_check = None,
        Event::Detached { id } if flow.state.device().is_none_or(|d| d.id == *id) => flow.split_check = None,
        _ => {}
    }
    // The launcher, going on from recovery mode: the path after "Your iPad is
    // ready" (into DFU mode, then the start), started with iBSS where that is
    // what starts a device without iPadOS.
    if app == App::Launcher && matches!(event, Event::Continue) {
        if let State::Found { device, mode, .. } = &flow.state {
            if rules::starts_from_recovery_with_ibss(&flow.options, device, *mode) {
                flow.options.start = Some(Start::Ibss);
            }
        }
    }
    let ctx = flow.ctx();
    let (state, effects) = update_with(app, &ctx, flow.state, event);
    flow.state = state;
    if !matches!(flow.state, State::Splitting { .. }) {
        flow.continuing = None;
    }
    // The split to continue lives on the way back to the helper only.
    if !matches!(
        flow.state,
        State::SplitInterrupted { .. }
            | State::SplitStopped { .. }
            | State::DfuAgain { why: Again::CheckSplit, .. }
            | State::WaitingForIpados { .. }
            | State::HelperInstalling { .. }
            | State::HelperSignIn { .. }
            | State::HelperCode { .. }
            | State::HelperSteps { .. }
            | State::HelperInstallFailed { .. }
            | State::Restarting { .. }
            | State::Found { restart: true, .. }
    ) {
        flow.resume = None;
    }
    if !matches!(flow.state, State::Found { mode: UsbMode::Normal, .. }) {
        flow.continue_waiting = false;
    }
    if !matches!(flow.state, State::ChooseSplit { .. } | State::Splitting { .. } | State::WaitingForIpados { .. }) {
        flow.split_problem = None;
    }
    if !matches!(flow.state, State::InstallFailed { .. }) {
        flow.install_problem = None;
        flow.install_untouched = false;
    }
    if !matches!(flow.state, State::CreateAccount { .. }) {
        flow.resuming = false;
    }
    // The backup comes before anything is written.
    if !matches!(flow.state, State::Installing { percent: 0, streamed: false, .. }) {
        flow.backup = None;
    }
    // palera1n's state belongs to the boot under way: the screens it runs behind.
    let booting_screen =
        matches!(flow.state, State::WaitingForIpados { .. } | State::CreateAccount { env: None, .. } | State::Launching { .. });
    if !booting_screen {
        flow.boot_stalled = false;
    }
    if !matches!(flow.state, State::WaitingForIpados { .. }) {
        flow.booting = false;
    }
    if !matches!(flow.state, State::Starting { .. }) {
        flow.entry_started = false;
        flow.picker = false;
    }
    if !matches!(flow.state, State::DfuAgain { .. }) {
        flow.start_problem = None;
        flow.power_cord = false;
    }
    if !matches!(flow.state, State::DfuAgain { recovery: None, seen: Some(UsbMode::Normal | UsbMode::Installed), .. }) {
        flow.enter_problem = None;
    }
    // The tool's attempts and log belong to the start under way, and stay
    // to be read on the account form once the install system is up.
    if !booting_screen && !matches!(flow.state, State::CreateAccount { .. } | State::ConfirmErase { .. } | State::HelperInstalling { .. }) {
        flow.start_attempt = 0;
        flow.start_log.clear();
        flow.start_tool.clear();
        flow.start_note = None;
    }
    // Back in iPadOS, at the split, or elsewhere from the start: iPadOS
    // stayed, and the whole disk is no longer what the user chose.
    if matches!(
        flow.state,
        State::Connect | State::Several { .. } | State::ChooseSplit { .. } | State::Splitting { .. } | State::SplitDone { .. } | State::Found { mode: UsbMode::Normal, .. }
    ) {
        flow.whole_ipad = false;
    }
    if !matches!(flow.state, State::ChooseSplit { .. }) && !flow.whole_ipad_from_here() && !flow.erase_offered(app) {
        flow.confirming_whole = false;
        flow.whole_approved = false;
    }
    if !matches!(flow.state, State::ChooseSplit { .. }) {
        flow.confirming_split = false;
        flow.removing_snapshot = false;
        flow.confirming_snapshot = false;
        flow.confirming_restart = false;
        flow.renaming_snapshot = false;
        flow.snapshot_problem = None;
    }
    // The approval only lives on the split's way: the restart, the round into
    // DFU mode and the start. Anywhere else (Start over, Quit) it's dropped.
    if !matches!(flow.state, State::ChooseSplit { .. } | State::DfuAgain { why: Again::Prepare | Again::RetryPrepare, .. } | State::WaitingForIpados { .. }) {
        flow.snapshot_approved = false;
    }
    // Back on the split after the restart without the snapshot: it goes
    // without being asked again, once the companion names it removable.
    if fresh_layout && flow.snapshot_approved && !flow.snapshot_busy() {
        if let State::ChooseSplit { layout, .. } = &flow.state {
            match layout.snapshot.as_ref() {
                Some(snapshot) if snapshot.removable => {
                    out.push(Effect::RemoveSnapshot { name: snapshot.name.clone() });
                    flow.removing_snapshot = true;
                }
                // Still running from it, or gone: nothing more to do for it.
                Some(snapshot) if snapshot.runs_from => {}
                _ => {}
            }
            if !flow.removing_snapshot {
                flow.snapshot_approved = false;
            }
        }
    }
    split_before.after(&mut flow, fresh_layout, &mut out);
    // A held boot only counts while the flow still waits for it.
    if !matches!(flow.state, State::WaitingForIpados { .. }) {
        flow.boot_waiting = None;
        flow.a11_waiting = false;
    }
    // The A11's question belongs to the screen it was asked over.
    if !matches!(flow.state, State::Found { .. }) && !flow.a11_waiting {
        flow.confirming_a11 = false;
    }
    if !flow.starting(app) {
        flow.held.clear();
    }
    // The system to install isn't available for the device found (a link's,
    // or the terminal's): it stops there with the list's reason, before
    // anything of it is downloaded.
    // The terminal's system comes before anything is done with the device:
    // "Choose a system" as soon as it is found (or the wait for the list
    // that says where a named one is).
    if app == App::Installer && flow.system_open() {
        if let State::Found { device, mode, .. } = flow.state.clone() {
            let (selected, channel) = flow.system_start(&device);
            flow.state = State::ChooseSystem { device, mode, selected, channel };
            let (next, more) = ahead(flow, selected);
            flow = next;
            out.extend(more);
        }
    }
    if app == App::Installer && !matches!(flow.state, State::ChooseSystem { .. }) {
        not_for_device(&mut flow);
    }
    // The board is known from Found on: start its assets once.
    // (The launcher installs nothing: only its start's boot files.)
    if flow.state.device().is_some() && !matches!(flow.state, State::Unsupported { .. }) {
        // (Not for a run that only makes room: it installs nothing.)
        if app == App::Installer && !flow.options.only_room {
            if let Some(board) = flow.state.device().map(|d| d.board.clone()) {
                flow.assets.for_board(&board);
            }
            out.extend(fetch(flow.assets.start(&assets::WITH_BOARD)));
            // The root that waited for the board.
            if flow.system_to_install().is_some_and(|s| !s.unavailable.none()) {
                out.extend(fetch(flow.assets.start(&assets::AT_START)));
            }
        }
        // The launcher: what the start in effect sends the board.
        if app == App::Launcher {
            // (Another board for the same unit: its own, again.)
            if let Some(board) = flow.state.device().map(|d| d.board.clone()) {
                flow.assets.for_board(&board);
            }
            out.extend(fetch(flow.assets.start(&[Asset::Chain])));
        }
        // The tools of the helper and the start in effect for this device.
        out.extend(fetch(flow.assets.start(&[Asset::Palera1n])));
        // What they, and the route's other files, were started for.
        first_route_files(app, &mut flow, &mut out);
    }
    route(&mut flow, effects, &mut out);
    (flow, out)
}

/// The storage settled before the device leaves its system
/// ([`Options::settles_storage`]): what is agreed on Found, and what
/// becomes of it when the install system reads the storage. Err: not about
/// it, handed back (with the event the agreement leads to: the round as
/// after Skip, or the install's start).
///
/// This decides when a device's own system is erased. `whole_ipad` is set
/// here in one place only: an agreement to erase it, for this device, that
/// holds the layout the install system just read. An agreement that
/// doesn't hold is dropped, nothing is erased, and the storage is asked
/// as it is.
fn agreed_storage(app: App, mut flow: Flow, event: Event) -> Result<(Flow, Vec<Effect>), (Flow, Event)> {
    use agreed::{Agreed, Agreement};
    match event {
        Event::StorageRead(layout) => {
            if flow.reading_storage {
                flow.reading_storage = false;
                flow.storage = layout;
            }
            Ok((flow, Vec::new()))
        }
        // A device in iOS that doesn't say which one it is. For a program
        // that reconnects such a device, while the flow works on none: one
        // usbmuxd gave up on is reconnected by software, once each time it
        // is given up on; else, and after it, the person unlocks it; where
        // the reconnect didn't bring it back, they replug it.
        Event::Silent(at) => {
            let asks = flow.options.reconnects && flow.lock_refused.is_none() && matches!(flow.state, State::Connect | State::Several { .. });
            let Some(at) = at.filter(|_| asks) else {
                // Nothing silent in this look. While its reconnect runs
                // that is the reconnect itself (the hub takes the port off
                // USB for a moment): the entry stays until that ends.
                if !(asks && flow.silent.as_ref().is_some_and(|known| known.what == Silent::Reconnecting)) {
                    flow.silent = None;
                }
                return Ok((flow, Vec::new()));
            };
            let mut out = Vec::new();
            let before = flow.silent.take().filter(|known| known.port == at.port);
            let was = before.map_or(Silent::Unlock, |known| known.what);
            // usbmuxd has it (again): what was tried at this port is over.
            // (Not while the reconnect runs: its end says how it is.)
            if !at.dropped && was != Silent::Reconnecting {
                flow.reconnect_tried.retain(|port| *port != at.port);
            }
            // Tried at this port since usbmuxd last had its device: also
            // where the entry was lost sight of in between.
            let tried = flow.reconnect_tried.contains(&at.port);
            if at.dropped && was != Silent::Reconnecting && !tried {
                flow.reconnect_tried.push(at.port.clone());
            }
            let (what, tried) = match (at.dropped, was, tried) {
                // Under way: its end says what comes next.
                (_, Silent::Reconnecting, _) => (Silent::Reconnecting, true),
                (true, _, false) => {
                    out.push(Effect::Reconnect { port: at.port.clone() });
                    (Silent::Reconnecting, true)
                }
                // Tried, and still given up on: not again.
                (true, was, true) => (was, true),
                // usbmuxd has it: it only has to be unlocked. The next
                // time it is given up on is tried again.
                (false, _, _) => (Silent::Unlock, false),
            };
            flow.silent = Some(SilentDevice { port: at.port, product: at.product, what, tried });
            Ok((flow, out))
        }
        Event::ReconnectEnded { port, back } => {
            if back {
                flow.reconnect_tried.retain(|tried| *tried != port);
            }
            if let Some(known) = flow.silent.as_mut().filter(|known| known.port == port && known.what == Silent::Reconnecting) {
                // Back: unlocked, it answers. Not back: only the plug does it.
                (known.what, known.tried) = if back { (Silent::Unlock, false) } else { (Silent::Replug, true) };
            }
            Ok((flow, Vec::new()))
        }
        Event::ReconnectSkipped { port } => {
            // Nothing was done: it is not "tried", and may be done once
            // the device is nobody else's (the runtime tells of it again
            // then), still only once.
            flow.reconnect_tried.retain(|tried| *tried != port);
            if flow.silent.as_ref().is_some_and(|known| known.port == port && known.what == Silent::Reconnecting) {
                flow.silent = None;
            }
            Ok((flow, Vec::new()))
        }
        // A release that names the choice it was read for: only the one
        // that still stands.
        Event::ReleaseOf { system, space, release } => {
            if flow.system.as_ref() != Some(&system) {
                return Ok((flow, Vec::new()));
            }
            flow.space = space;
            Err((flow, Event::Release(release)))
        }
        // A reading that names its device: only the one that was asked.
        Event::StorageOf { device, layout } => {
            if flow.reading_storage && flow.storage_for.as_ref() == Some(&device) {
                flow.reading_storage = false;
                flow.storage = layout;
            }
            Ok((flow, Vec::new()))
        }
        // An install system's reading that names its device: another
        // unit's is nothing to this flow.
        // Read as all room under an approval of the whole disk: only while
        // that approval is held for this device. (One read before it was
        // withdrawn and arriving after is dropped: the worker reads again.)
        Event::EnvReadWhole { device, layout } => {
            let held = !flow.disk_install && flow.whole_ipad && flow.approval.as_deref().is_some_and(|a| a.device == device && a.whole.is_some());
            match flow.state.device() {
                Some(known) if known.id == device && held => agreed_storage(app, flow, Event::EnvReady { layout }),
                _ => Ok((flow, Vec::new())),
            }
        }
        // (Of the device's own storage: not for an install into a disk
        // file. Read after all, it is no longer unreadable.)
        Event::EnvRead { device, layout } => match flow.state.device() {
            Some(known) if known.id == device && !flow.disk_install => {
                if flow.storage_unreadable.as_ref() == Some(&device) {
                    flow.storage_unreadable = None;
                }
                agreed_storage(app, flow, Event::EnvReady { layout })
            }
            _ => Ok((flow, Vec::new())),
        },
        Event::DiskRead { device, layout } => match flow.state.device() {
            Some(known) if known.id == device && flow.disk_install => agreed_storage(app, flow, Event::EnvReady { layout }),
            _ => Ok((flow, Vec::new())),
        },
        // A run that only makes room never installs: an install system
        // that is up says nothing to it.
        Event::EnvReady { .. } | Event::AccountNeeded | Event::Reconnected { .. } if flow.options.only_room && app == App::Installer => Ok((flow, Vec::new())),
        // The whole disk is approved, and the reading still has the own
        // system: the worker found another storage than was named and read
        // it as it is. The approval is void; nothing was erased.
        Event::EnvReady { ref layout } if flow.whole_ipad && flow.agreed.is_none() && layout.ipados_gb > 0 && matches!(flow.state, State::CreateAccount { .. } | State::NotPrepared { .. }) => {
            // (The storage as it was named, read once more before the
            // worker took it as all room: a duplicate, and nothing new.)
            if flow.approval.as_deref().and_then(|a| a.whole.as_ref()).is_some_and(|named| named.holds(layout)) {
                return Ok((flow, Vec::new()));
            }
            flow.whole_ipad = false;
            flow.approval = None;
            flow.storage_changed = true;
            Err((flow, event))
        }
        // A reading while an erase is approved or being asked: the
        // approval is for the layout it was given on, and no other.
        Event::EnvReady { ref layout } if matches!(flow.state, State::CreateAccount { erase_approved: true, .. } | State::ConfirmErase { .. }) && flow.agreed.is_none() => {
            match flow.state.clone() {
                State::CreateAccount { device, account, env, slow, .. } => {
                    let approved = flow.erase_for.as_deref().is_some_and(|(id, read)| *id == device.id && read == layout);
                    // (Also after a plan found written: an install system
                    // that reads its storage has none, and starts anew.)
                    if !approved {
                        flow.erase_for = None;
                        flow.state = State::CreateAccount { device, account, env, erase_approved: false, slow };
                    }
                }
                State::ConfirmErase { device, account, layout: asked, .. } if asked != *layout => {
                    flow.state = State::CreateAccount { device, account, env: Some(asked), erase_approved: false, slow: false };
                }
                _ => {}
            }
            Err((flow, event))
        }
        // The split this run confirmed is done: the room it made is where
        // the system goes, agreed with the split itself. Bound as every
        // agreement: to the device, and to the room as made (the own
        // system at the size it was resized to, nothing erased).
        Event::SplitFinished { ok: true } if flow.options.settles_storage && app == App::Installer && !flow.options.only_room => {
            if let (State::Splitting { device, omarchy_gb, .. }, Some(confirmed)) = (&flow.state, flow.split_approval.as_deref()) {
                if let Some(total) = confirmed.layout.as_ref().filter(|_| confirmed.device == device.id).map(|l| l.total_gb) {
                    flow.agreed = Some(Agreement { device: device.id.clone(), agreed: Agreed::Made { ipados_gb: total.saturating_sub(*omarchy_gb) } });
                }
            }
            Err((flow, event))
        }
        // "Erase iPadOS", asked and approved over Found: agreed for this
        // device, as it was named (with what a running Linux listed, or
        // the own system alone). The round begins as after Skip; where
        // Continue installs (pwned DFU mode), with that.
        Event::UseWholeIpad if flow.confirming_whole && flow.whole_approved && flow.erase_offered(app) => {
            let State::Found { device, mode, .. } = flow.state.clone() else { unreachable!() };
            let view = rules::found(app, &flow.options, &device, mode, false);
            flow.confirming_whole = false;
            flow.whole_approved = false;
            flow.agreed = Some(Agreement { device: device.id.clone(), agreed: Agreed::whole(flow.storage.as_ref()) });
            if view.can_skip {
                flow.state = State::Found { device, mode, confirm_skip: true, restart: false };
                return Err((flow, Event::ConfirmSkip));
            }
            Err((flow, Event::Continue))
        }
        // Skipped: the system goes on the storage as it is. On the place a
        // running Linux listed for it, where it did; else beside the
        // device's own system, which erases nothing.
        // (Only for an install beside the device's own system: a device the
        // install takes whole, or a disk file, has its own approval.)
        Event::ConfirmSkip if flow.options.settles_storage && app == App::Installer => {
            if let Some(device) = match &flow.state {
                State::Found { device, confirm_skip: true, .. } if target(device, flow.disk_install) == Target::Split => Some(device),
                _ => None,
            } {
                let place = flow.storage.as_ref().filter(|layout| layout.goes_in(&flow.space)).and_then(Agreed::place);
                flow.agreed = Some(Agreement { device: device.id.clone(), agreed: place.unwrap_or(Agreed::Beside) });
            }
            Err((flow, event))
        }
        // The install system read the storage: what was agreed is held
        // against it, once.
        Event::EnvReady { ref layout } if flow.agreed.is_some() && matches!(flow.state, State::CreateAccount { env: None, .. }) => {
            let Agreement { device: id, agreed } = flow.agreed.take().expect("checked");
            let State::CreateAccount { device, account, .. } = flow.state.clone() else { unreachable!() };
            let holds = device.id == id && target(&device, flow.disk_install) == Target::Split && agreed.holds(layout);
            match agreed {
                // The whole disk, with no second round into DFU mode: the
                // install's worker reads it again as all room, and EnvReady
                // brings that (as "Erase iPadOS" from the install system).
                Agreed::Whole(ref named) if holds && rules::whole_ipad(&device) => {
                    flow.approval = Some(Box::new(agreed::Approval { device: device.id.clone(), whole: Some(named.clone()), place: None }));
                    flow.whole_ipad = true;
                    flow.agreed_holds = true;
                    flow.state = State::CreateAccount { device, account, env: None, erase_approved: false, slow: false };
                    return Ok((flow, Vec::new()));
                }
                // The place as it was shown, with what it erases: approved.
                Agreed::As(_) if holds => {
                    flow.erase_for = Some(Box::new((device.id.clone(), layout.clone())));
                    flow.agreed_holds = true;
                    flow.state = State::CreateAccount { device, account, env: None, erase_approved: true, slow: false };
                }
                Agreed::Beside | Agreed::Made { .. } if holds => flow.agreed_holds = true,
                // Not the storage that was named. Its own system gone
                // already (a run before this one) changes nothing for
                // anyone; neither does "beside" where something is in the
                // way: both are simply asked.
                Agreed::Whole(_) => flow.storage_changed = layout.ipados_gb > 0,
                Agreed::As(_) => flow.storage_changed = true,
                Agreed::Beside => {}
                // The room isn't as this run made it: said, and asked.
                Agreed::Made { .. } => flow.storage_changed = true,
            }
            Err((flow, event))
        }
        other => Err((flow, other)),
    }
}

/// The board is known: what the route in effect needs beside the tools
/// and the boot files started with it. Noted is what those were started
/// for ([`Flow::tools`], [`Flow::chain`]), and the ramdisk route's files
/// start where it is the helper.
fn first_route_files(app: App, flow: &mut Flow, out: &mut Vec<Effect>) {
    if flow.assets.tools_for.is_some() {
        return;
    }
    flow.assets.tools_for = Some(flow.tools(app));
    if app == App::Launcher || !flow.options.only_room {
        flow.assets.chain_for = Some(flow.chain());
    }
    if app == App::Installer && flow.helper() == Some(Helper::Ramdisk) {
        out.extend(flow.assets.start(&[Asset::Ramdisk]).into_iter().map(Effect::Fetch));
    }
}

/// After every step, once the board's files were started: what the route
/// in effect needs as the route changes.
///
/// The Options closed with Done (`route_changed`; the terminal's route
/// question sends it with its answer): what was fetched or under way for
/// the choice before is no longer this choice's. The tools start over (as
/// they always did there), the start's boot files where the start is
/// another ([`Flow::chain`], in either program), and the ramdisk route's
/// files start where
/// it is the helper now and are dropped where it no longer is. The runtime
/// stops the fetch each replaces; what came of it stays in the cache for
/// the choice coming back. A choice in the Options alone fetches nothing:
/// the dialog changes them one at a time.
///
/// A sighting that changes the route (`route_changed` too): the device
/// turns up in pwned DFU mode, from where only iBSS starts it, or says
/// which iOS it runs and another helper fits. What the start will need
/// then is fetched at once, in place of what was for the route before.
///
/// A round into DFU mode for the split begins: the overlay, which the
/// start of iPadOS waits for.
fn route_files(app: App, flow: &mut Flow, effects: &mut Vec<Effect>, route_changed: bool, settle_ramdisk: bool) {
    if flow.assets.tools_for.is_none() || flow.state.device().is_none() || matches!(flow.state, State::Unsupported { .. }) {
        return;
    }
    let program = flow.app_for(app);
    let helper = if program == App::Installer { flow.helper() } else { None };
    if route_changed {
        // Started over, unless this step fetches it already (Done fetches
        // the tools itself; another board brings its boot files).
        let mut again = |flow: &mut Flow, asset: Asset| {
            if !effects.contains(&Effect::Fetch(asset)) {
                flow.assets.set(asset, AssetState::NotStarted);
                effects.extend(flow.assets.start(&[asset]).into_iter().map(Effect::Fetch));
            }
        };
        let tools = flow.tools(program);
        if flow.assets.tools_for.as_ref() != Some(&tools) {
            flow.assets.tools_for = Some(tools);
            again(flow, Asset::Palera1n);
        }
        if program == App::Launcher || !flow.options.only_room {
            let chain = flow.chain();
            if flow.assets.chain_for != Some(chain) {
                flow.assets.chain_for = Some(chain);
                again(flow, Asset::Chain);
            }
        }
        match helper {
            Some(Helper::Ramdisk) => effects.extend(flow.assets.start(&[Asset::Ramdisk]).into_iter().map(Effect::Fetch)),
            _ => flow.assets.set(Asset::Ramdisk, AssetState::NotStarted),
        }
    }
    let mut fetch = |flow: &mut Flow, asset: Asset| effects.extend(flow.assets.start(&[asset]).into_iter().map(Effect::Fetch));
    // The ramdisk route's files are under way for as long as it is the
    // helper in effect: put back by whatever replaced what they were for
    // (the unit as another board, a channel with another orchard), they
    // are asked for again here. Not while the Options are open: Done does.
    if settle_ramdisk && helper == Some(Helper::Ramdisk) {
        fetch(flow, Asset::Ramdisk);
    }
    // (An app is on the device while iOS runs: no round, no overlay.)
    let splits = matches!(&flow.state, State::DfuAgain { why, .. } if !why.installs());
    if splits && matches!(helper, Some(Helper::Palera1n | Helper::Checkra1n)) {
        fetch(flow, Asset::Overlay);
    }
}

/// What a step may need of the screen before it, to bind an approval to
/// what was shown there.
struct ApprovedBefore {
    whole: bool,
    /// The layout an install's screen showed (the account form, the erase
    /// question, "not prepared").
    env: Option<Layout>,
    /// The layout the split screen showed.
    split: Option<Layout>,
    /// An install had failed: whatever leaves that screen (Try again, DFU
    /// mode by hand) starts from a choice.
    failed: bool,
    /// The layout this step's event brings from the helper.
    fresh: Option<Layout>,
}

/// The layout an install's screen shows.
fn env_shown(state: &State) -> Option<&Layout> {
    match state {
        State::CreateAccount { env: Some(layout), .. } | State::NotPrepared { env: Some(layout), .. } | State::ConfirmErase { layout, .. } => Some(layout),
        _ => None,
    }
}

impl ApprovedBefore {
    fn of(flow: &Flow, event: &Event) -> ApprovedBefore {
        let split = match &flow.state {
            State::ChooseSplit { layout, .. } => Some(layout.clone()),
            _ => None,
        };
        let fresh = match event {
            Event::IpadosReady { layout } | Event::IpadosRead { layout, .. } => Some(layout.clone()),
            _ => None,
        };
        ApprovedBefore { whole: flow.whole_ipad, env: env_shown(&flow.state).cloned(), split, failed: matches!(flow.state, State::InstallFailed { .. }), fresh }
    }

    /// After every step, the one place that says what the install may do
    /// to the storage ([`agreed::Approval`], which the runtime hands the
    /// install's worker):
    /// - it lives only on the way to the install and to its end, for the
    ///   device it was given for; any other screen, another device, and
    ///   Try again after a failed install void it, and with it the whole
    ///   disk (`whole_ipad`) and an approved erase;
    /// - the whole disk holds only with what was named for it: the layout
    ///   of the screen it was approved on, or the agreement that held;
    /// - writes (PrepareInstall, StartInstall) are for one layout, the one
    ///   the install's screen shows: the worker refuses any other reading.
    /// A run that only makes room has none, and nothing of an install
    /// leaves the flow.
    fn settle(self, flow: &mut Flow, effects: &mut Vec<Effect>) {
        use agreed::{Approval, Whole};
        if flow.options.only_room {
            effects.retain(|e| !matches!(e, Effect::BootInstallEnv(_) | Effect::PrepareInstall | Effect::StartInstall(_) | Effect::RestartStream));
        }
        let device = match &flow.state {
            State::DfuAgain { device, why, .. } | State::WaitPwned { device, why, .. } | State::EnteringKdfu { device, why, .. } | State::KdfuPassword { device, why, .. } if why.installs() => Some(device.id.clone()),
            State::CreateAccount { device, .. } | State::ConfirmErase { device, .. } | State::NotPrepared { device, .. } | State::Installing { device, .. } | State::InstallFailed { device } | State::Starting { device, .. } => Some(device.id.clone()),
            _ => None,
        };
        self.settle_split(flow, effects);
        // A preparation or an install that waits for its files waits for
        // the storage it was asked on: once no screen of that reading is
        // up (the start failed, the install system went away), nothing of
        // it goes out when the files come.
        if !matches!(flow.state, State::CreateAccount { env: Some(_), .. } | State::ConfirmErase { .. } | State::Installing { .. }) {
            flow.write_waiting = false;
            flow.start_waiting = None;
        }
        let again = self.failed && !matches!(flow.state, State::InstallFailed { .. });
        let device = device.filter(|_| !again && !flow.options.only_room);
        if flow.approval.as_ref().is_some_and(|a| Some(&a.device) != device.as_ref()) {
            flow.approval = None;
        }
        if flow.erase_for.as_deref().is_some_and(|(id, _)| Some(id) != device.as_ref()) {
            flow.erase_for = None;
        }
        let Some(device) = device else {
            flow.whole_ipad = false;
            return;
        };
        // The whole disk, approved in this step on a screen: what that
        // screen showed is what was named. (An agreement names its own.)
        if flow.whole_ipad && !self.whole && flow.approval.as_ref().is_none_or(|a| a.whole.is_none()) {
            let named = self.env.as_ref().map(|shown| Whole { ipados_gb: Some(shown.ipados_gb), outside: shown.outside.iter().map(|p| (p.name.clone(), p.gb)).collect() });
            if let Some(named) = named.or_else(|| self.split.as_ref().map(Whole::by_size)) {
                flow.approval = Some(Box::new(Approval { device: device.clone(), whole: Some(named), place: None }));
            }
        }
        // Never the whole disk without what was named for it. (Once the
        // install is under way the switch only words what happened; what
        // the worker does goes by the approval alone.)
        let under_way = matches!(flow.state, State::Installing { .. } | State::InstallFailed { .. } | State::Starting { .. });
        if flow.whole_ipad && !under_way && flow.approval.as_ref().is_none_or(|a| a.whole.is_none()) {
            flow.whole_ipad = false;
        }
        if !flow.whole_ipad {
            if let Some(approval) = flow.approval.as_mut() {
                approval.whole = None;
            }
        }
        // What is written is written on the layout the screen shows (or
        // showed, as the install began).
        let writes = flow.write_waiting || flow.start_waiting.is_some() || effects.iter().any(|e| matches!(e, Effect::PrepareInstall | Effect::StartInstall(_)));
        let shown = env_shown(&flow.state).cloned();
        let place = match (writes, shown, under_way) {
            // (Install pressed while its files still download: no screen
            // shows the layout any more, and it is still the one approved.)
            (true, shown, _) => shown.or(self.env).or_else(|| flow.approval.as_ref().and_then(|a| a.place.clone())),
            // Prepared for this layout, and it is still the one shown.
            (false, Some(shown), _) => flow.approval.as_ref().and_then(|a| a.place.clone()).filter(|place| *place == shown),
            (false, None, true) => flow.approval.as_ref().and_then(|a| a.place.clone()),
            (false, None, false) => None,
        };
        match (flow.approval.as_mut(), place) {
            (Some(approval), place) => approval.place = place,
            (None, Some(place)) => flow.approval = Some(Box::new(Approval { device, whole: None, place: Some(place) })),
            (None, None) => {}
        }
        if flow.approval.as_ref().is_some_and(|a| a.whole.is_none() && a.place.is_none()) {
            flow.approval = None;
        }
    }
}

impl ApprovedBefore {
    /// What the helper may change of the storage ([`agreed::SplitApproval`],
    /// which the runtime hands the companion's worker): a split, a resize
    /// or a snapshot's removal goes out for the layout the split screen
    /// showed as it was confirmed (the one this step's event brought, where
    /// a resize waited for its snapshot to go), on the flow's device; a
    /// split a restart interrupted goes on for the device alone. Void once
    /// the split's screens are left.
    fn settle_split(&self, flow: &mut Flow, effects: &[Effect]) {
        let device = match &flow.state {
            State::ChooseSplit { device, .. } | State::Splitting { device, .. } => Some(device.id.clone()),
            _ => None,
        };
        let Some(device) = device else {
            flow.split_approval = None;
            return;
        };
        let changes = effects.iter().any(|e| matches!(e, Effect::StartSplit { .. } | Effect::Resize { .. } | Effect::RemoveSnapshot { .. } | Effect::RenameSnapshot { .. }));
        if changes {
            let layout = self.fresh.clone().or_else(|| self.split.clone());
            flow.split_approval = Some(Box::new(agreed::SplitApproval { device, layout }));
        } else if effects.iter().any(|e| matches!(e, Effect::ContinueSplit { .. })) {
            flow.split_approval = Some(Box::new(agreed::SplitApproval { device, layout: None }));
        } else if flow.split_approval.as_ref().is_some_and(|a| a.device != device) {
            flow.split_approval = None;
        }
    }
}

/// After every step: a running Linux of ours is asked for its storage
/// once, for a program that settles the storage there; what it listed goes
/// when it no longer runs it; an agreement lives only on the way from
/// where it was made to the install system, for its device; and what the
/// install system's storage said of it only while that storage is up.
fn settle_storage(app: App, flow: &mut Flow, effects: &mut Vec<Effect>) {
    let installer = flow.app_for(app) == App::Installer && flow.options.settles_storage;
    match (flow.state.device().map(|d| d.id.clone()), flow.ctx().at) {
        (Some(id), Some(UsbMode::Installed)) if installer => {
            if flow.storage_for.as_ref() != Some(&id) {
                flow.storage_for = Some(id.clone());
                flow.storage = None;
                flow.reading_storage = true;
                effects.push(Effect::ReadStorage(id));
            }
        }
        _ => {
            flow.storage_for = None;
            flow.storage = None;
            flow.reading_storage = false;
        }
    }
    let on_the_way = match (&flow.state, &flow.agreed) {
        (State::DfuAgain { device, why, .. } | State::WaitPwned { device, why, .. } | State::EnteringKdfu { device, why, .. } | State::KdfuPassword { device, why, .. }, Some(agreement)) => {
            why.installs() && device.id == agreement.device
        }
        (State::CreateAccount { device, env: None, .. }, Some(agreement)) => device.id == agreement.device,
        // The room just made, until the round for the install begins.
        (State::SplitDone { device, .. }, Some(agreement)) => device.id == agreement.device && matches!(agreement.agreed, agreed::Agreed::Made { .. }),
        _ => false,
    };
    if !on_the_way {
        flow.agreed = None;
    }
    // The install system started again reads the storage again.
    // A silent device is one the flow works on none beside.
    if !matches!(flow.state, State::Connect | State::Several { .. }) {
        flow.silent = None;
    }
    let restarted = effects.iter().any(|e| matches!(e, Effect::BootInstallEnv(_)));
    if restarted || !matches!(flow.state, State::CreateAccount { .. } | State::ConfirmErase { .. }) {
        flow.agreed_holds = false;
        flow.storage_changed = false;
    }
}

/// The split screen's marks in bytes and what a resize says of itself: the
/// events only a frontend that marks a size in bytes sends, and the
/// companion's answers to them. Err: not one of them, handed back.
fn split_marks(mut flow: Flow, event: Event) -> Result<(Flow, Vec<Effect>), (Flow, Event)> {
    let mut out = Vec::new();
    match event {
        // A layout that names its device: another unit's helper, still
        // answering, is nothing to this flow.
        Event::IpadosRead { device, layout } => {
            return match flow.state.device() {
                Some(known) if known.id == device => Err((flow, Event::IpadosReady { layout })),
                _ => Ok((flow, out)),
            };
        }
        // Read again by itself (its connection came back). The same storage
        // but for what iPadOS uses, and the size chosen still fits: the
        // screen takes the new figures and keeps the choice and its
        // approval, so that confirming it goes through, for the layout as
        // it is now. Anything else is a new layout, chosen anew.
        Event::LayoutRefreshed { device, layout } => {
            let State::ChooseSplit { device: known, layout: shown, omarchy_gb, approved } = &flow.state else { return Ok((flow, out)) };
            if known.id != device {
                return Ok((flow, out));
            }
            let (a, b) = (shown.bytes(), layout.bytes());
            let same = shown.outside == layout.outside && shown.total_gb == layout.total_gb && shown.ipados_gb == layout.ipados_gb && (a.total, a.ipados) == (b.total, b.ipados) && shown.snapshot == layout.snapshot && shown.stays == layout.stays;
            let fits = match flow.split_bytes {
                Some(bytes) => split_fits(&layout, bytes, flow.snapshot_marked && layout.offers_snapshot_removal(), &flow.options, &flow.space),
                None => *omarchy_gb <= layout.max_omarchy_gb(),
            };
            if !same || !fits || flow.snapshot_busy() {
                return Err((flow, Event::IpadosReady { layout }));
            }
            flow.state = State::ChooseSplit { device: known.clone(), layout, omarchy_gb: *omarchy_gb, approved: *approved };
        }
        // Nothing starts while the snapshot is on its way out.
        Event::Continue if matches!(flow.state, State::ChooseSplit { .. }) && flow.snapshot_busy() => {}
        // The marked snapshot goes first: removed now, or (iPadOS runs from
        // it) renamed for the restart without it. The size approved waits
        // for the storage as it is without it. As any split, only with the
        // companion there and what it erases confirmed.
        Event::Continue
            if flow.snapshot_marked
                && flow.companion
                && !flow.refusing()
                && matches!(&flow.state, State::ChooseSplit { layout, approved: true, .. } if layout.offers_snapshot_removal() && (flow.confirming_split || layout.outside.is_empty())) =>
        {
            let State::ChooseSplit { layout, omarchy_gb, .. } = &flow.state else { unreachable!() };
            let exact = layout.bytes();
            let bytes = flow.split_bytes.unwrap_or_else(|| exact.total.saturating_sub(u64::from(*omarchy_gb) * GB));
            if !split_fits(layout, bytes, true, &flow.options, &flow.space) {
                return Ok((flow, out));
            }
            let Some((snapshot, offer)) = layout.snapshot_offer() else { unreachable!() };
            flow.split_smallest = bytes == layout.least_ipados(true);
            flow.split_after_snapshot = Some(bytes);
            flow.snapshot_problem = None;
            match offer {
                SnapshotOffer::Remove => {
                    out.push(Effect::RemoveSnapshot { name: snapshot.name.clone() });
                    flow.removing_snapshot = true;
                }
                _ => {
                    out.push(Effect::RenameSnapshot { name: snapshot.name.clone() });
                    flow.renaming_snapshot = true;
                    flow.snapshot_approved = true;
                }
            }
        }
        Event::SetIpadosBytes(bytes) => {
            if let State::ChooseSplit { layout, omarchy_gb, .. } = &mut flow.state {
                let exact = layout.bytes();
                let bytes = bytes.min(exact.total);
                // (The disk's own size is a few blocks short of whole GB.)
                *omarchy_gb = ((exact.total + 50_000_000).saturating_sub(bytes) / GB) as u32;
                flow.split_bytes = Some(bytes);
                flow.split_problem = None;
            }
        }
        Event::MarkSnapshot(marked) => {
            if let State::ChooseSplit { layout, .. } = &flow.state {
                flow.snapshot_marked = marked && layout.offers_snapshot_removal() && !flow.snapshot_busy();
            }
        }
        // Only a resize under way can be cancelled, and once.
        Event::CancelSplit => {
            if matches!(flow.state, State::Splitting { .. }) && !flow.split_cancelling {
                flow.split_cancelling = true;
                out.push(Effect::CancelSplit);
            }
        }
        // The cancel's own answer: for the resize it was asked of. One
        // that comes late, with another resize under way, ends nothing.
        Event::SplitCancelled => {
            if matches!(flow.state, State::Splitting { .. }) && flow.split_cancelling {
                flow.split_problem = Some(SPLIT_CANCELLED.into());
                return Err((flow, Event::SplitFinished { ok: false }));
            }
        }
        Event::SplitCancelFailed(why) => {
            if matches!(flow.state, State::Splitting { .. }) {
                flow.split_cancelling = false;
                flow.split_problem = Some(why);
            }
        }
        Event::SplitUnchanged => flow.split_unchanged = matches!(flow.state, State::Splitting { .. }),
        other => return Err((flow, other)),
    }
    Ok((flow, out))
}

/// What a step that may bring a new layout needs to know of the split
/// screen before it.
struct SplitBefore {
    /// What the split screen showed after iPadOS when a size was approved
    /// with the snapshot marked: only that goes without being asked again.
    named_outside: Option<Vec<Partition>>,
    was_splitting: bool,
}

impl SplitBefore {
    fn of(flow: &mut Flow, event: &Event) -> SplitBefore {
        // A size in whole GB (the window's slider) takes the mark's place.
        if matches!(event, Event::SetOmarchySize(_)) {
            flow.split_bytes = None;
        }
        let named_outside = match &flow.state {
            State::ChooseSplit { layout, .. } if flow.split_after_snapshot.is_some() => Some(layout.outside.clone()),
            _ => None,
        };
        SplitBefore { named_outside, was_splitting: matches!(flow.state, State::Splitting { .. }) }
    }

    /// After the step: what of the marks and of a resize's own words still
    /// holds, and the resize that waited for its snapshot to go.
    fn after(self, flow: &mut Flow, fresh_layout: bool, out: &mut Vec<Effect>) {
        // The size approved with the snapshot marked lives as long as the
        // approval to remove it: on the split's way.
        if !matches!(flow.state, State::ChooseSplit { .. } | State::DfuAgain { why: Again::Prepare | Again::RetryPrepare, .. } | State::WaitingForIpados { .. }) {
            flow.split_after_snapshot = None;
        }
        if flow.split_after_snapshot.is_none() {
            flow.split_smallest = false;
        }
        // A layout read anew starts at its own suggestion, nothing marked.
        if fresh_layout || !matches!(flow.state, State::ChooseSplit { .. }) {
            flow.split_bytes = None;
            flow.snapshot_marked = false;
        }
        // The snapshot is gone: the resize at the size approved with it, if
        // iPadOS can still be that small and what goes with it is what was
        // named; else the size is asked again.
        if fresh_layout && !flow.snapshot_busy() {
            if let (Some(bytes), State::ChooseSplit { device, layout, .. }) = (flow.split_after_snapshot, flow.state.clone()) {
                if layout.snapshot.is_none() {
                    flow.split_after_snapshot = None;
                    let least = layout.least_ipados(false);
                    let bytes = if flow.split_smallest && least.abs_diff(bytes) <= GB { least } else { bytes };
                    flow.split_smallest = false;
                    if bytes < least {
                        flow.split_problem = Some(for_model(device.model, &format!("iPadOS needs {} GB without its snapshot too: choose its size again.", in_gb(least))));
                    } else if self.named_outside.as_ref() == Some(&layout.outside) && split_fits(&layout, bytes, false, &flow.options, &flow.space) {
                        let omarchy_gb = ((layout.bytes().total + 50_000_000).saturating_sub(bytes) / GB) as u32;
                        flow.state = State::Splitting { device, omarchy_gb, link: Link::Up, reopened: false, progress: None };
                        out.push(Effect::Resize { ipados_bytes: bytes });
                    }
                } else if !layout.offers_snapshot_removal() {
                    // It stays after all: nothing to wait for.
                    flow.split_after_snapshot = None;
                }
            }
        }
        // What a split said of itself belongs to it.
        if !matches!(flow.state, State::Splitting { .. }) {
            flow.split_cancelling = false;
        }
        if !matches!(flow.state, State::Splitting { .. } | State::SplitDone { .. }) || (!self.was_splitting && matches!(flow.state, State::Splitting { .. })) {
            flow.split_unchanged = false;
        }
    }
}

/// The waits that end by the runtime's clock, and not with a failure: a
/// running Linux that took the restart and stays up, and a device macOS
/// holds back.
fn waits_that_end(mut flow: Flow, event: Event) -> Result<(Flow, Vec<Effect>), (Flow, Event)> {
    match event {
        // The restart went out and Linux is still on USB: it didn't take
        // it after all. The round is the buttons' from here, as where the
        // restart is refused, and the program says that it didn't restart.
        Event::LinuxRestartSent => {
            flow.linux_restart_sent = matches!(flow.state, State::DfuAgain { seen: Some(UsbMode::Installed), recovery: None, by_hand: false, started: true, .. });
            Ok((flow, Vec::new()))
        }
        Event::Timeout if flow.linux_restarting() => {
            if let State::DfuAgain { awaits_start, by_hand, started, .. } = &mut flow.state {
                (*awaits_start, *by_hand, *started) = (false, true, false);
            }
            flow.linux_stayed = true;
            flow.linux_restart_sent = false;
            Ok((flow, Vec::new()))
        }
        // Held back for as long as the timer said: the replug first,
        // then the end of the wait for Allow.
        Event::HeldLong => {
            match (flow.held_back, flow.held_long) {
                (false, _) => {}
                (true, false) => flow.held_long = true,
                (true, true) => flow.held_over = true,
            }
            Ok((flow, Vec::new()))
        }
        event => Err((flow, event)),
    }
}

/// The A11, before palera1n or the ramdisk route starts the helper: its
/// owner answers for the passcode first ([`Options::asks_passcode_history`]),
/// as early as Continue on Found leads there. Err: not about it, handed
/// back. `app`: the program whose flow runs.
fn a11_question(app: App, mut flow: Flow, event: Event) -> Result<(Flow, Vec<Effect>), (Flow, Event)> {
    let mut out = Vec::new();
    match event {
        // Nothing goes on while it is open.
        Event::Continue if flow.confirming_a11 => {}
        Event::Continue
            if app == App::Installer
                && !flow.welcome
                && !flow.refusing()
                && flow.asks_a11()
                && matches!(&flow.state, State::Found { device, mode, confirm_skip: false, restart: false }
                    if matches!(rules::found(app, &flow.options, device, *mode, false), rules::FoundView { can_continue: true, next: rules::Next::RoomAfterRestart | rules::Next::RoomGuided | rules::Next::RoomFromDfu, .. })) =>
        {
            flow.confirming_a11 = true;
        }
        // Never: the round goes on (a start that waited for it starts).
        Event::ConfirmA11(false) if flow.confirming_a11 => {
            flow.confirming_a11 = false;
            flow.a11_confirmed = flow.state.device().map(|d| d.id.clone());
            out.push(Effect::ConfirmA11);
            if std::mem::take(&mut flow.a11_waiting) {
                if let State::WaitingForIpados { device, .. } = &flow.state {
                    let start = Effect::BootIpadosWithOverlay(device.id.clone());
                    route(&mut flow, vec![start], &mut out);
                }
                return Ok((flow, out));
            }
            let (flow, more) = step(app, flow, Event::Continue);
            out.extend(more);
            return Ok((flow, out));
        }
        // Yes, or not sure (or the question left): nothing is started. A
        // device that waits in DFU mode for it is found there again.
        Event::ConfirmA11(_) | Event::Cancel if flow.confirming_a11 => {
            flow.confirming_a11 = false;
            if let (true, State::WaitingForIpados { device, .. }) = (std::mem::take(&mut flow.a11_waiting), flow.state.clone()) {
                let ctx = flow.ctx();
                flow.state = start_over(device, ctx.at).0;
            }
        }
        Event::ConfirmA11(_) => {}
        other => return Err((flow, other)),
    }
    Ok((flow, out))
}

/// From "Choose a system" on, the system settled: Found as the installer's
/// with the device where it is now (off USB: Connect, the choice kept), or
/// the steps into download mode for a board chosen on its way there.
fn leave_list(app: App, mut flow: Flow, mut out: Vec<Effect>) -> (Flow, Vec<Effect>) {
    let State::ChooseSystem { device, .. } = flow.state.clone() else { return (flow, out) };
    // Chosen on the way into download mode (1.2's link): its steps
    // next (5.23), with the board's files fetched meanwhile.
    if device.id.0.is_empty() && device.model.download_mode() {
        flow.state = State::DownloadSteps { device };
        let (flow, more) = step_inner(app, flow, Event::Continue);
        out.extend(more);
        return (flow, out);
    }
    let (state, effects) = match flow.ctx().at {
        Some(mode) => found(device, mode),
        None => (State::start(), Vec::new()),
    };
    flow.state = state;
    out.extend(effects);
    (flow, out)
}

/// orchard's list, read for the terminal. A system it named is taken as
/// the list comes in: its channel as named, else its only one, else (a
/// program that asks) the version is the one question left; a program that
/// doesn't ask takes its first. One the list doesn't have, or a channel it
/// doesn't have, is a problem said with what there is. Where the system is
/// asked for, the first one every board can take is fetched ahead, also
/// before a device is there.
fn terminal_systems(app: App, mut flow: Flow, list: Vec<System>) -> (Flow, Vec<Effect>) {
    let listed_before = !flow.systems.is_empty();
    let only = flow.only_system.clone();
    let known: Vec<String> = list.iter().map(|s| s.id.clone()).collect();
    flow.systems = list.into_iter().filter(|s| only.as_ref().is_none_or(|id| s.is(id))).collect();
    flow.systems_problem = None;
    if let Some(id) = &only {
        let Some(system) = flow.systems.first().cloned() else {
            flow.systems_problem = Some(format!("orchard lists no system {id} (it lists {})", known.join(", ")));
            return (flow, Vec::new());
        };
        let channel = match flow.channel {
            Some(wanted) => match system.named(wanted) {
                Some(channel) => channel,
                None => {
                    flow.systems_problem = Some(format!("{} has no {} channel", system.name, wanted.name()));
                    return (flow, Vec::new());
                }
            },
            // Chosen on the list before the list was read again: kept.
            None => flow.system.as_ref().filter(|c| c.id == system.id).map_or_else(|| system.pick(None), |c| c.channel),
        };
        if flow.system_chosen {
            return (flow, Vec::new());
        }
        let chosen = Chosen { id: system.id.clone(), channel };
        let (mut flow, out) = if flow.system.as_ref() == Some(&chosen) { (flow, Vec::new()) } else { use_system(flow, chosen) };
        let settled = flow.channel.is_some() || system.channels.len() <= 1 || !flow.asks_system;
        if settled {
            flow.system_chosen = true;
            // The wait for the list is over: on from there, and a system
            // the device can't take stops as it does on Found.
            if matches!(flow.state, State::ChooseSystem { .. }) {
                let (mut flow, out) = leave_list(app, flow, out);
                if app == App::Installer {
                    not_for_device(&mut flow);
                }
                return (flow, out);
            }
        } else if let State::ChooseSystem { selected, channel: shown, .. } = &mut flow.state {
            *selected = 0;
            *shown = channel;
        } else if app == App::Installer {
            // The version is asked once the device is there.
            if let State::Found { device, mode, .. } = flow.state.clone() {
                flow.state = State::ChooseSystem { device, mode, selected: 0, channel };
            }
        }
        return (flow, out);
    }
    if !flow.asks_system || flow.system_chosen {
        return (flow, Vec::new());
    }
    if let State::ChooseSystem { device, selected, channel, .. } = &flow.state {
        let mut at = (*selected).min(flow.systems.len().saturating_sub(1));
        if flow.unavailable_at(at, device) {
            at = flow.first_available(device).unwrap_or(at);
        }
        let wanted = if listed_before { Some(*channel) } else { flow.system.as_ref().map(|c| c.channel).or(flow.channel) };
        let picked = flow.channel_of(at, wanted);
        if let State::ChooseSystem { selected, channel, .. } = &mut flow.state {
            *selected = at;
            *channel = picked;
        }
        return ahead(flow, at);
    }
    // No device yet: the first system every board can take, on a guess.
    if flow.system.is_none() && flow.state.device().is_none() {
        if let Some(at) = flow.systems.iter().position(|s| s.unavailable.none()) {
            return ahead(flow, at);
        }
    }
    (flow, Vec::new())
}

/// Stops on a device the system to install isn't available for
/// ([`State::Unsupported`] with its reason): the list rules out its
/// architecture, or the release read is for other boards.
fn not_for_device(flow: &mut Flow) {
    if matches!(flow.state, State::Unsupported { .. }) {
        return;
    }
    let Some(device) = flow.state.device().cloned() else { return };
    let by_list = flow.system_to_install().and_then(|system| Some(NotFor { system: system.name.clone(), why: system.unavailable_on(&device)?.to_owned() }));
    let by_release = || {
        let release = flow.release.as_ref().filter(|r| !r.has_board(&device.board))?;
        Some(NotFor { system: release.name.clone(), why: format!("{} {} is for these boards: {}.", release.name, release.version, release.boards.join(", ")) })
    };
    // A disk file's system is started from the file by the install's own
    // kernel; a system that brings its kernel can't be.
    let by_disk = || {
        let release = flow.release.as_ref().filter(|r| r.own_kernel && flow.disk_install)?;
        Some(NotFor { system: release.name.clone(), why: no_disk_text(&release.name) })
    };
    if let Some(not_for) = by_list.or_else(by_release).or_else(by_disk) {
        flow.state = State::Unsupported { device, not_for: Some(not_for) };
    }
}

/// What the iPad's copy of the split's record says (installer-app.pen note
/// `g72vG`): S1 and S2 from Found, or from the split this run watched; on
/// the way back to a helper only the split to continue is noted.
fn split_checked(app: App, mut flow: Flow, check: SplitCheck) -> (Flow, Vec<Effect>) {
    let mut out = Vec::new();
    // Kept whichever program runs: the one app decides on Found later.
    flow.split_check = Some(check.clone());
    if app != App::Installer {
        return (flow, out);
    }
    let waiting = std::mem::take(&mut flow.continue_waiting);
    let Some(device) = flow.state.device().cloned() else { return (flow, out) };
    match check {
        SplitCheck::Interrupted(record) => {
            // The helper answered first and the split screen is up: S3 from there.
            if !record.stops() && flow.companion && matches!(flow.state, State::ChooseSplit { .. }) {
                let resume = Resume { record, in_free_space: false };
                flow.continuing = Some(resume.ipados_gb());
                flow.split_problem = None;
                flow.state = State::Splitting { device, omarchy_gb: resume.omarchy_gb(), link: Link::Up, reopened: false, progress: None };
                out.push(Effect::ContinueSplit { apfs_bytes: resume.apfs_bytes(), splittable_bytes: resume.record.splittable_bytes });
                return (flow, out);
            }
            let here = matches!(
                flow.state,
                State::Found { mode: UsbMode::Normal, .. } | State::Splitting { .. } | State::SplitInterrupted { .. } | State::ChooseSplit { .. }
            );
            let on_the_way = matches!(
                flow.state,
                State::WaitingForIpados { .. }
                    | State::HelperInstalling { .. }
                    | State::HelperSignIn { .. }
                    | State::HelperCode { .. }
                    | State::HelperSteps { .. }
                    | State::HelperInstallFailed { .. }
                    | State::Restarting { .. }
            );
            if record.stops() && (here || on_the_way) {
                flow.resume = None;
                flow.state = State::SplitStopped { device, record };
                return (flow, out);
            }
            if on_the_way {
                flow.resume = Some(Resume { record, in_free_space: false });
                return (flow, out);
            }
            if !here {
                return (flow, out);
            }
            // The route that started the helper, where it still fits and the
            // user chose none; the Options there change it for this round.
            if flow.options.helper.is_none() {
                let wanted: &[Helper] = match record.route {
                    Some(CopyRoute::Palera1n) => &[Helper::Palera1n],
                    Some(CopyRoute::Checkra1n) => &[Helper::Checkra1n],
                    Some(CopyRoute::App) => &[Helper::Dopamine, Helper::Amethyst],
                    None => &[],
                };
                flow.options.helper = wanted.iter().copied().find(|h| rules::helper_fit(&device, *h) == rules::Fit::Yes);
            }
            flow.resume = Some(Resume { record: record.clone(), in_free_space: false });
            flow.companion = false;
            let app_helper = rules::helper(&flow.options, &device).is_some_and(Helper::is_app);
            if app_helper {
                out.push(Effect::InstallHelper(device.id.clone()));
            }
            flow.state = State::SplitInterrupted { device, record };
        }
        // A split runs with its helper there (the installer was opened again
        // during it): watched, never restarted.
        SplitCheck::Running(record) => {
            if matches!(flow.state, State::Found { mode: UsbMode::Normal, .. }) {
                flow.state = State::Splitting { device, omarchy_gb: record.omarchy_gb(), link: Link::Up, reopened: true, progress: None };
            }
        }
        SplitCheck::Clear { helper } | SplitCheck::Unknown { helper } => {
            let read = matches!(check, SplitCheck::Clear { .. });
            match &flow.state {
                State::Found { mode: UsbMode::Normal, restart: false, .. } if waiting => {
                    return step_inner(app, flow, Event::Continue);
                }
                // Back in iPadOS without the helper ("Restart your iPad, then try
                // again", or the split screen's iPad restarted): from Found again,
                // which gets a helper going.
                State::ChooseSplit { .. } if !helper => flow.state = State::Found { device, mode: UsbMode::Normal, confirm_skip: false, restart: false },
                // Nothing to resume after all (the split ended): from Found again.
                State::Splitting { .. } | State::SplitInterrupted { .. } | State::SplitStopped { .. } if read && !helper => {
                    flow.resume = None;
                    flow.state = State::Found { device, mode: UsbMode::Normal, confirm_skip: false, restart: false };
                }
                _ => {}
            }
        }
        SplitCheck::Locked => {}
    }
    (flow, out)
}

/// The devices on USB besides the flow's changed ([`Event::Others`],
/// [`Event::Beside`]). A guided run not yet past its restart goes back to
/// Start while they keep the app from going on: the installer never
/// restarts a device behind "more than one device". With none left in the
/// way, the starts held for them go.
fn others_changed(flow: &mut Flow, out: &mut Vec<Effect>) {
    if flow.refusing() {
        let (without, run) = flow.state.clone().take_recovery();
        if let Some(run) = run.filter(|r| r.phase.running() && !r.phase.restarting()) {
            flow.state = without.with_recovery(recovery::Run { phase: recovery::Phase::ready(), ..run });
        }
    }
    // (Held again by `route` while any device is still beside it.)
    let held = std::mem::take(&mut flow.held);
    route(flow, held, out);
}

/// Sends the effects of a step, holding back what must wait: a boot of iPadOS
/// before its overlay is built, a write before its files are in, and any
/// start of the device while other Apple devices are on USB.
fn route(flow: &mut Flow, effects: Vec<Effect>, out: &mut Vec<Effect>) {
    let fetch = |assets: Vec<Asset>| assets.into_iter().map(Effect::Fetch);
    // Starts that are addressed to the device itself don't wait for other
    // devices to go: the ibss route (gaster's worker matches the ECID, chip
    // and board, and everything after it goes to the device's port), and
    // checkra1n's start of iOS, which waits by itself for the devices
    // checkra1n could take (access_checkra1n::start_ios). palera1n and
    // checkra1n as boot routes take the first device they find, and wait.
    // A boot ROM's download mode is taken by the device's own session too
    // (the mediatek-brom route goes by its ME_ID), and leaves soon.
    let (own_start, own_helper) = (flow.own_start(), flow.own_helper());
    // Devices beside a named or chosen one are as much in the way of
    // those tools as any others.
    let alone = flow.others.is_empty() && flow.beside.is_empty();
    for effect in effects {
        let addressed = match effect {
            Effect::BootIpadosWithOverlay(_) => own_helper,
            Effect::BootInstallEnv(_) | Effect::ListEntries(_) => own_start,
            _ => false,
        };
        match effect {
            Effect::BootIpadosWithOverlay(_) | Effect::BootInstallEnv(_) | Effect::ListEntries(_) if !alone && !addressed => {
                if matches!(effect, Effect::BootIpadosWithOverlay(_)) {
                    out.extend(fetch(flow.assets.start(&[Asset::Overlay])));
                }
                flow.held.push(effect);
            }
            // The A11: reached DFU mode with its question still open (by
            // hand, or on a round nothing asked before). The start waits for
            // the answer; what it needs is fetched meanwhile.
            Effect::BootIpadosWithOverlay(_) if flow.asks_a11() => {
                if flow.helper() != Some(Helper::Ramdisk) {
                    out.extend(fetch(flow.assets.start(&[Asset::Overlay])));
                }
                flow.confirming_a11 = true;
                flow.a11_waiting = true;
            }
            // The ramdisk route has no overlay, and its start fetches what
            // it lacks itself: it goes at once. Its files are fetched ahead
            // from where the route was taken; here at the latest.
            Effect::BootIpadosWithOverlay(_) if flow.helper() == Some(Helper::Ramdisk) => {
                out.extend(fetch(flow.assets.start(&[Asset::Ramdisk])));
                out.push(effect)
            }
            Effect::BootIpadosWithOverlay(_) => {
                out.extend(fetch(flow.assets.start(&[Asset::Overlay])));
                // Not before the overlay is built (and palera1n is here).
                if flow.assets.ready_to_boot_ipados() {
                    out.push(effect);
                } else {
                    flow.boot_waiting = Some(effect);
                }
            }
            Effect::PrepareInstall if !flow.assets.ready_to_write() => flow.write_waiting = true,
            // Never ahead of a preparation that still waits for its files.
            Effect::StartInstall(account) if flow.write_waiting => flow.start_waiting = Some(account),
            _ => out.push(effect),
        }
    }
}

impl State {
    pub fn start() -> State {
        State::Connect
    }

    /// The guided run from recovery mode, if the state has one.
    pub fn recovery(&self) -> Option<&recovery::Run> {
        match self {
            State::DfuAgain { recovery, .. } => recovery.as_ref(),
            _ => None,
        }
    }

    fn with_recovery(self, run: recovery::Run) -> State {
        match self {
            State::DfuAgain { device, why, seen, again, awaits_start, by_hand, started, .. } => State::DfuAgain { device, why, seen, recovery: Some(run), again, awaits_start, by_hand, started },
            other => other,
        }
    }

    /// The state without its run, and the run.
    fn take_recovery(self) -> (State, Option<recovery::Run>) {
        match self {
            State::DfuAgain { device, why, seen, recovery, again, awaits_start, by_hand, started } => (State::DfuAgain { device, why, seen, recovery: None, again, awaits_start, by_hand, started }, recovery),
            other => (other, None),
        }
    }

    /// The current wait is taking longer than usual: show the way out.
    pub fn slow(&self) -> bool {
        matches!(self, State::WaitingForIpados { slow: true, .. } | State::CreateAccount { slow: true, .. } | State::Restarting { slow: true, .. })
    }

    /// The device work goes on on. One whose work is over (its system
    /// starts by itself, nothing can be done on it, or it begins again from
    /// DFU mode) is the screen's, but free for other work.
    pub fn working(&self) -> Option<&Device> {
        use State::*;
        match self {
            Unsupported { .. } | InstallFailed { .. } | NothingInstalled { .. } | Starting { .. } => None,
            _ => self.device(),
        }
    }

    /// The device this state is about, if any.
    pub fn device(&self) -> Option<&Device> {
        use State::*;
        match self {
            Connect | Several { .. } | UsbAccessNeeded => None,
            Unsupported { device, .. }
            | Found { device, .. }
            | Restarting { device, .. }
            | HelperInstalling { device }
            | HelperSignIn { device, .. }
            | HelperCode { device, .. }
            | HelperInstallFailed { device, .. }
            | HelperSteps { device }
            | WaitingForIpados { device, .. }
            | ChooseSplit { device, .. }
            | Splitting { device, .. }
            | SplitDone { device, .. }
            | SplitInterrupted { device, .. }
            | SplitStopped { device, .. }
            | DfuAgain { device, .. }
            | WaitPwned { device, .. }
            | DownloadSteps { device }
            | EnteringKdfu { device, .. }
            | KdfuPassword { device, .. }
            | CreateAccount { device, .. }
            | ConfirmErase { device, .. }
            | NotPrepared { device, .. }
            | Installing { device, .. }
            | InstallFailed { device }
            | Starting { device, .. }
            | Launching { device }
            | ChooseEntry { device, .. }
            | ChooseSystem { device, .. }
            | NothingInstalled { device } => Some(device),
        }
    }
}

/// What a step knows besides the state: the Options, and the mode the
/// state's device was last seen in (None: off USB).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ctx {
    pub options: Options,
    pub at: Option<UsbMode>,
    /// The space the chosen system needs (its release).
    pub space: Space,
    /// An install into a disk file ([`Flow::disk_install`]): nothing of the
    /// device's own is erased.
    pub disk: bool,
    /// The size iPadOS is resized to, where the split screen set it in
    /// bytes ([`Flow::split_bytes`]).
    pub split_bytes: Option<u64>,
}

/// [`update_with`] with the Options as they start and the device off USB.
pub fn update(app: App, state: State, event: Event) -> (State, Vec<Effect>) {
    update_with(app, &Ctx::default(), state, event)
}

/// The only way the state changes. A guided run from recovery mode moves
/// first (it only knows its phase); the state then handles the event as it
/// would without one, USB events included, so its record of what is on USB
/// stays true; [`settle`] puts the two together.
pub fn update_with(app: App, ctx: &Ctx, state: State, event: Event) -> (State, Vec<Effect>) {
    use recovery::Next;
    let (without, run) = state.take_recovery();
    let Some(run) = run else {
        let (state, mut effects) = update_plain(app, ctx, without, event);
        let state = settle(state, None);
        // A device newly seen in recovery mode starts normally again from
        // here on, before anything else: the user may go into DFU mode by
        // hand without Start, and on A7 checkra1n boots the device's own
        // iBoot, which with auto-boot off stops in recovery mode instead of
        // reaching Pongo.
        if let Some(run) = state.recovery() {
            effects.push(Effect::PrepareRecovery(run.device.id.clone()));
        }
        return (state, effects);
    };
    let usb = matches!(event, Event::Attached { .. } | Event::Detached { .. });
    match recovery::next(run.phase.clone(), &run.device, &event) {
        Next::Run(phase, effects) if !usb => (settle(without, Some(recovery::Run { phase, ..run })), effects),
        Next::Run(phase, mut effects) => {
            let (state, more) = update_plain(app, ctx, without, event);
            effects.extend(more);
            (tried(settle(state, Some(recovery::Run { phase, ..run }))), effects)
        }
        Next::Over => {
            // Gone quiet after the restart and back in recovery: the steps
            // again. Any other way it ended leaves no run behind.
            let again = matches!(event, Event::Timeout).then(|| recovery::Run { phase: recovery::Phase::Ready { again: true, problem: None }, ..run });
            let (state, effects) = update_plain(app, ctx, without, event);
            (tried(settle(state, again)), effects)
        }
        Next::Pass => {
            let (state, effects) = update_plain(app, ctx, without, event);
            (tried(settle(state, Some(run))), effects)
        }
    }
}

/// A round whose run just ended without DFU mode: the next steps say that
/// it didn't work.
fn tried(state: State) -> State {
    match state {
        State::DfuAgain { device, why, seen, recovery: None, awaits_start, by_hand, started, .. } => State::DfuAgain { device, why, seen, recovery: None, again: true, awaits_start, by_hand, started },
        other => other,
    }
}

/// A round into DFU mode, given the run it had (if any): it has a run while
/// its device is in recovery mode, or is off USB because the run restarted
/// it. A device newly seen in recovery mode starts at the steps.
fn settle(state: State, had: Option<recovery::Run>) -> State {
    use recovery::{Phase, Run};
    match state {
        State::DfuAgain { device, why, seen, again, awaits_start, by_hand, started, .. } => {
            let (recovery, again, started) = match (had, seen) {
                (Some(run), Some(UsbMode::Recovery)) => (Some(run), again, started),
                (Some(run), _) if run.phase.restarting() => (Some(run), again, started),
                // Start was pressed in iOS: that press was the restart into
                // recovery mode. The steps wait for Start again, so they
                // can be read before anything counts down.
                (_, Some(UsbMode::Recovery)) if started => (Some(Run { device: device.clone(), phase: Phase::ready() }), false, false),
                (_, Some(UsbMode::Recovery)) => (Some(Run { device: device.clone(), phase: Phase::Ready { again, problem: None } }), false, started),
                _ => (None, again, started),
            };
            State::DfuAgain { device, why, seen, recovery, again, awaits_start, by_hand, started }
        }
        other => other,
    }
}

fn update_plain(app: App, ctx: &Ctx, state: State, event: Event) -> (State, Vec<Effect>) {
    use Event as E;
    use State as S;
    let none = Vec::new;

    match (state, event) {
        // ---- USB access (Linux) ----
        (_, E::UsbAccessDenied) => (S::UsbAccessNeeded, none()),
        (S::UsbAccessNeeded, E::Continue) => (S::UsbAccessNeeded, vec![Effect::RequestUsbAccess]),
        (S::UsbAccessNeeded, E::UsbAccessGranted) => (S::start(), none()),

        // ---- Connect ----
        // In a boot ROM's download mode, which it leaves when no host
        // answers soon: its install system starts at once.
        (S::Connect, E::Attached { device, mode: UsbMode::PwnedDfu }) if app == App::Installer && device.model.download_mode() && device.support == Support::Supported => {
            install_from_dfu(device)
        }
        (S::Connect, E::Attached { device, mode }) => found(device, mode),
        // 5.23: the board in download mode; nothing is pressed. Another
        // device is found as on Connect.
        (S::DownloadSteps { device: d }, E::Attached { device, mode: UsbMode::PwnedDfu }) if device.board == d.board && device.support == Support::Supported => {
            install_from_dfu(device)
        }
        (S::DownloadSteps { device: d }, E::Attached { device, .. }) if device.board == d.board => (S::DownloadSteps { device: d }, none()),
        (S::DownloadSteps { .. }, E::Attached { device, mode }) => found(device, mode),
        (S::Found { device: first, mode: at, .. }, E::Attached { device, mode }) if first.id != device.id => {
            (S::Several { devices: vec![Seen { device: first, mode: at }, Seen { device, mode }] }, none())
        }
        (S::Unsupported { device: first, .. }, E::Attached { device, mode }) if first.id != device.id => {
            (S::Several { devices: vec![Seen { device: first, mode: ctx.at.unwrap_or(mode) }, Seen { device, mode }] }, none())
        }
        (S::Several { mut devices }, E::Attached { device, mode }) => {
            devices.retain(|s| s.device.id != device.id);
            devices.push(Seen { device, mode });
            (S::Several { devices }, none())
        }
        (S::Several { mut devices }, E::Detached { id }) => {
            devices.retain(|s| s.device.id != id);
            match devices.len() {
                0 => (S::start(), none()),
                1 => {
                    let only = devices.remove(0);
                    found(only.device, only.mode)
                }
                _ => (S::Several { devices }, none()),
            }
        }
        (S::Found { device, .. } | S::Unsupported { device, .. }, E::Detached { id }) if device.id == id => (S::start(), none()),
        // "Choose a system" stays up whatever its device does; the mode it
        // is in is noted, and Continue finds it where it is then.
        (S::ChooseSystem { device: d, selected, channel, .. }, E::Attached { device, mode }) if d.id == device.id => {
            (S::ChooseSystem { device: carried(&d, device), mode, selected, channel }, none())
        }

        // ---- Found ----
        // The device in another mode. One that was asked to restart
        // normally goes on by itself once iOS runs.
        (S::Found { device: d, restart, .. }, E::Attached { device, mode }) if d.id == device.id => {
            let device = carried(&d, device);
            match (restart, mode) {
                // iOS came up by itself: nothing pressed sends it on.
            (true, UsbMode::Normal) => go_on(app, ctx, device, mode, false),
                (true, _) => (S::Found { device, mode, confirm_skip: false, restart: true }, none()),
                _ => found(device, mode),
            }
        }
        (S::Unsupported { device: d, .. }, E::Attached { device, mode }) if d.id == device.id => found(carried(&d, device), mode),
        // "Which iPadOS is on it?", while the device hasn't said.
        (S::Found { device, mode, confirm_skip, restart }, E::SelectVersion(os))
            if !matches!(device.os, OsVersion::Exact(_)) && matches!(os, OsVersion::AtLeast15 | OsVersion::Below15) =>
        {
            (S::Found { device: Device { os, ..device }, mode, confirm_skip, restart }, none())
        }
        // The installer was started again while the device still runs the
        // helper: pick up at the split.
        (S::Found { device, mode: UsbMode::Normal, .. }, E::IpadosReady { layout }) => {
            let omarchy_gb = suggested_size(&layout, &ctx.space);
            (S::ChooseSplit { device, layout, omarchy_gb, approved: false }, none())
        }
        // An install system already running when the installer started (or
        // came back): continue by its phase (the install worker reads it).
        // Nothing planned yet: the account form, as after a boot.
        // The whole device: no split to have room in, and nothing written
        // before 11.8f is approved.
        (S::Found { device, mode: UsbMode::Install, .. }, E::EnvReady { layout }) if target(&device, ctx.disk) == Target::WholeDevice => {
            (S::CreateAccount { device, account: Account::default(), env: Some(layout), erase_approved: false, slow: false }, none())
        }
        (S::Found { device, mode: UsbMode::Install, .. }, E::EnvReady { layout }) => {
            if !layout.has_room(&ctx.space) {
                return (S::NotPrepared { device, env: Some(layout) }, none());
            }
            let effects = if layout.erased().is_empty() { vec![Effect::PrepareInstall] } else { none() };
            (S::CreateAccount { device, account: Account::default(), env: Some(layout), erase_approved: false, slow: false }, effects)
        }
        (S::Found { device, mode: UsbMode::Install, .. }, event @ (E::Reconnected { .. } | E::AccountNeeded | E::InstallFinished { .. })) => match event {
            // The plan is written and the account staged: stream (again) from the start.
            E::Reconnected { stream_incomplete: true } => {
                (S::Installing { device, percent: 0, link: Link::Up, streamed: false, step: None }, vec![Effect::RestartStream])
            }
            // The image is in: the device finishes by itself (Streamed follows).
            E::Reconnected { stream_incomplete: false } => (S::Installing { device, percent: 100, link: Link::Up, streamed: false, step: None }, none()),
            E::AccountNeeded => (
                S::CreateAccount {
                    device,
                    account: Account::default(),
                    env: Some(Layout { total_gb: 0, ipados_gb: 0, ipados_used_gb: 0, ipados_floor_gb: 0, exact: None, snapshot: None, outside: Vec::new(), goes: None, outside_bytes: 0, stays: vec![] }),
                    erase_approved: true,
                    slow: false,
                },
                none(),
            ),
            E::InstallFinished { ok: true } => (S::Starting { device, title: system_name().into() }, vec![Effect::Notify(format!("{} is installed.", system_name()))]),
            _ => (S::InstallFailed { device }, none()),
        },
        (S::Found { device, mode, restart: false, .. }, E::Continue) => go_on(app, ctx, device, mode, true),
        // In pwned DFU mode the install comes next; making room needs iOS.
        (S::Found { device, mode: mode @ (UsbMode::PwnedDfu | UsbMode::M1n1), restart: false, .. }, E::MakeRoom) if app == App::Installer => {
            (S::Found { device, mode, confirm_skip: false, restart: true }, none())
        }
        (S::Found { device, mode, restart, .. }, E::Skip) => {
            let confirm_skip = rules::found(app, &ctx.options, &device, mode, restart).can_skip;
            (S::Found { device, mode, confirm_skip, restart }, none())
        }
        (S::Found { device, mode, restart, .. }, E::CancelSkip) => (S::Found { device, mode, confirm_skip: false, restart }, none()),
        (S::Found { device, mode, confirm_skip: true, .. }, E::ConfirmSkip) => match mode {
            UsbMode::Dfu => install_from_dfu(device),
            _ => to_dfu(ctx, device, Again::Install, Some(mode)),
        },

        // ---- The restart out of recovery mode ----
        (S::Restarting { device: d, .. }, E::Attached { device, mode: UsbMode::Normal }) if d.id == device.id => {
            go_on(app, ctx, carried(&d, device), UsbMode::Normal, false)
        }
        (S::Restarting { device, .. }, E::Timeout) => (S::Restarting { device, slow: true }, none()),
        (S::Restarting { device, slow: true }, E::Retry) => start_over(device, ctx.at),

        // ---- The helper app (Dopamine, Amethyst) ----
        (S::HelperInstalling { device }, E::HelperNeedsSignIn) => {
            (S::HelperSignIn { device, apple_id: Secret::default(), password: Secret::default(), problem: None, busy: false }, none())
        }
        (S::HelperInstalling { device }, E::HelperInstalled) => (S::HelperSteps { device }, none()),
        (S::HelperInstalling { device }, E::HelperFailed(reason)) => (S::HelperInstallFailed { device, reason }, none()),
        // Again only with the device there, running iOS.
        (S::HelperInstallFailed { device, .. }, E::Retry) if ctx.at == Some(UsbMode::Normal) => helper_setup(device),
        // "Install the app again": it got lost on the device.
        (S::HelperSteps { device }, E::Retry) => {
            let id = device.id.clone();
            (S::HelperInstalling { device }, vec![Effect::InstallHelperAgain(id)])
        }
        (S::HelperSignIn { device, problem, busy: false, .. }, E::EditSignIn { apple_id, password }) => {
            (S::HelperSignIn { device, apple_id, password, problem, busy: false }, none())
        }
        (S::HelperSignIn { device, apple_id, password, busy: false, .. }, E::Continue) if !apple_id.is_empty() && !password.is_empty() => {
            let effect = Effect::SignIn { apple_id: apple_id.clone(), password: password.clone() };
            (S::HelperSignIn { device, apple_id, password, problem: None, busy: true }, vec![effect])
        }
        (S::HelperSignIn { device, .. }, E::SignInNeedsCode) => (S::HelperCode { device, code: Secret::default(), problem: None, busy: false }, none()),
        (S::HelperSignIn { device, apple_id, password, .. }, E::SignInRefused(why)) => {
            (S::HelperSignIn { device, apple_id, password, problem: Some(why), busy: false }, none())
        }
        (S::HelperCode { device, problem, busy: false, .. }, E::EditCode(code)) => (S::HelperCode { device, code, problem, busy: false }, none()),
        (S::HelperCode { device, code, busy: false, .. }, E::Continue) if !code.is_empty() => {
            let effect = Effect::SubmitCode(code.clone());
            (S::HelperCode { device, code, problem: None, busy: true }, vec![effect])
        }
        (S::HelperCode { device, code, .. }, E::CodeRefused(why)) => (S::HelperCode { device, code, problem: Some(why), busy: false }, none()),
        (S::HelperSignIn { device, .. } | S::HelperCode { device, .. }, E::SignedIn) => helper_setup(device),
        // The helper app answers: the same from here as with any helper.
        (S::HelperSteps { device } | S::HelperInstalling { device }, E::IpadosReady { layout }) => {
            let omarchy_gb = suggested_size(&layout, &ctx.space);
            (S::ChooseSplit { device, layout, omarchy_gb, approved: false }, none())
        }

        // ---- Prepare ----
        (S::WaitingForIpados { device, .. }, E::IpadosReady { layout }) => {
            let omarchy_gb = suggested_size(&layout, &ctx.space);
            (S::ChooseSplit { device, layout, omarchy_gb, approved: false }, none())
        }
        // The iPad left the temporary iPadOS for DFU (e.g. restarted into it):
        // its companion is gone, so start from Found again.
        (S::ChooseSplit { device: d, .. }, E::Attached { device, mode: UsbMode::Dfu }) if d.id == device.id => found(carried(&d, device), UsbMode::Dfu),
        (S::ChooseSplit { device, layout, approved, .. }, E::SetOmarchySize(gb)) => {
            let omarchy_gb = gb.min(layout.max_omarchy_gb());
            (S::ChooseSplit { device, layout, omarchy_gb, approved }, none())
        }
        // "Check again": the companion reads the storage anew (IpadosReady).
        (state @ S::ChooseSplit { .. }, E::Retry) => (state, vec![Effect::RefreshLayout]),
        (S::ChooseSplit { device, layout, omarchy_gb, .. }, E::Approve(approved)) => (S::ChooseSplit { device, layout, omarchy_gb, approved }, none()),
        // The size marked in bytes: iPadOS is resized to exactly that, where
        // it can be that small and the system has its room.
        (S::ChooseSplit { device, layout, omarchy_gb, approved: true }, E::Continue) if ctx.split_bytes.is_some() => {
            let bytes = ctx.split_bytes.expect("checked");
            if !split_fits(&layout, bytes, false, &ctx.options, &ctx.space) {
                return (S::ChooseSplit { device, layout, omarchy_gb, approved: true }, none());
            }
            (S::Splitting { device, omarchy_gb, link: Link::Up, reopened: false, progress: None }, vec![Effect::Resize { ipados_bytes: bytes }])
        }
        (S::ChooseSplit { device, layout, omarchy_gb, approved: true }, E::Continue)
            // Below the release's recommendation it goes on too: the screens
            // ask first (Flow::space_check); only below its minimum not.
            // Nothing is installed (only_room): no least size either.
            if (ctx.options.only_room || omarchy_gb >= ctx.space.minimum_gb()) && omarchy_gb <= layout.max_omarchy_gb() =>
        {
            (S::Splitting { device, omarchy_gb, link: Link::Up, reopened: false, progress: None }, vec![Effect::StartSplit { omarchy_gb }])
        }
        (S::ChooseSplit { device, .. }, E::IpadosReady { layout }) => {
            // "Check again" after the user freed up space.
            let omarchy_gb = suggested_size(&layout, &ctx.space);
            (S::ChooseSplit { device, layout, omarchy_gb, approved: false }, none())
        }
        (S::Splitting { device, omarchy_gb, reopened, progress, .. }, E::Detached { id }) if device.id == id => {
            (S::Splitting { device, omarchy_gb, link: Link::Lost, reopened, progress }, none())
        }
        (S::Splitting { device, omarchy_gb, link, reopened, .. }, E::SplitProgress(progress)) => {
            (S::Splitting { device, omarchy_gb, link, reopened, progress: Some(progress) }, none())
        }
        (S::Splitting { device: d, omarchy_gb, reopened, progress, .. }, E::Attached { device, mode }) if d.id == device.id => {
            let device = carried(&d, device);
            match mode {
                // Still running iPadOS: re-attach, never restart the chain.
                UsbMode::Normal => (S::Splitting { device, omarchy_gb, link: Link::Up, reopened, progress }, none()),
                // It reset: the result is unknown until the installer looks.
                // (Nothing was pressed for this round: no restart goes out;
                // where only the buttons lead out, it is their run.)
                _ => to_dfu_held(ctx, device, Again::CheckSplit, Some(mode)),
            }
        }
        (S::Splitting { device, omarchy_gb, .. }, E::SplitFinished { ok: true }) => {
            let mut effects = vec![Effect::Notify("The storage is split.".into())];
            // checkra1n's helper app is on the device for the session only.
            if rules::helper(&ctx.options, &device) == Some(Helper::Checkra1n) {
                effects.push(Effect::RemoveHelper(device.id.clone()));
            }
            (S::SplitDone { device, omarchy_gb }, effects)
        }
        // The engine stopped without the iPad restarting: the storage is as
        // it was. The companion reads the layout again (IpadosReady) and the
        // split is chosen anew; the split screen shows why it stopped.
        (S::Splitting { device, link: Link::Up, .. }, E::SplitFinished { ok: false }) => (S::WaitingForIpados { device, slow: false }, none()),
        // Nothing was pressed: the round waits for Start, or DFU mode by hand.
        (S::Splitting { device, .. }, E::SplitFinished { ok: false }) => to_dfu_held(ctx, device, Again::CheckSplit, ctx.at),
        // A device only a board gets into: the board doesn't take it from
        // the helper's (jailbroken) iOS, so it is restarted normally first.
        // After the ramdisk route no iOS runs that could be asked into
        // recovery mode: the device restarts normally into iOS, and the
        // round into DFU mode goes from there (its Start, or DFU mode by
        // hand).
        // The run only made room: back into the device's own system, and done.
        (state @ S::SplitDone { .. }, E::Continue) if ctx.options.only_room => (state, vec![Effect::RestartIpad, Effect::Quit]),
        (S::SplitDone { device, .. }, E::Continue) if rules::helper(&ctx.options, &device) == Some(Helper::Ramdisk) => {
            let state = match dfu_round(device, Again::Install, None) {
                // Skip recovery chosen here: the buttons' steps once iOS is up.
                S::DfuAgain { device, why, seen, recovery, again, awaits_start, started, .. } => S::DfuAgain { device, why, seen, recovery, again, awaits_start, by_hand: ctx.options.skip_recovery, started },
                other => other,
            };
            (state, vec![Effect::RestartIpad])
        }
        (S::SplitDone { device, .. }, E::Continue) => to_install(ctx, device),
        // ---- A split a restart interrupted (8.16 to 8.19b) ----
        // 8.17: the helper app is there (or put there again); the user opens it.
        (state @ S::SplitInterrupted { .. }, E::HelperInstalled) => (state, none()),
        (S::SplitInterrupted { device, .. }, E::HelperNeedsSignIn) => {
            (S::HelperSignIn { device, apple_id: Secret::default(), password: Secret::default(), problem: None, busy: false }, none())
        }
        (S::SplitInterrupted { device, .. }, E::HelperFailed(reason)) => (S::HelperInstallFailed { device, reason }, none()),
        // Into DFU mode by hand from 8.16: the round that starts the helper.
        (S::SplitInterrupted { device: d, .. }, E::Attached { device, mode: UsbMode::Dfu }) if d.id == device.id => {
            reached_dfu(app, ctx, carried(&d, device), Again::CheckSplit)
        }
        (S::SplitInterrupted { device: d, record }, E::Attached { device, .. }) if d.id == device.id => {
            (S::SplitInterrupted { device: carried(&d, device), record }, none())
        }
        (S::SplitStopped { device: d, record }, E::Attached { device, .. }) if d.id == device.id => {
            (S::SplitStopped { device: carried(&d, device), record }, none())
        }
        (_, E::SplitRunning { device, omarchy_gb }) => (S::Splitting { device, omarchy_gb, link: Link::Lost, reopened: true, progress: None }, none()),

        // ---- A round into DFU mode ----
        // A helper app chosen in its Options (palera1n's start didn't work,
        // say): it needs iOS, not DFU mode. The device is found again as it
        // is, and Continue takes the app.
        (S::DfuAgain { device, why: Again::Prepare | Again::RetryPrepare, .. }, E::SetOptions(_))
            if rules::helper(&ctx.options, &device).is_some_and(Helper::is_app) =>
        {
            start_over(device, ctx.at)
        }
        (S::DfuAgain { device: d, why, .. }, E::Attached { device, mode: UsbMode::Dfu }) if d.id == device.id => reached_dfu(app, ctx, carried(&d, device), why),
        // Pwned DFU mode starts an install or a system, never the helper.
        (S::DfuAgain { device: d, why, .. }, E::Attached { device, mode: UsbMode::PwnedDfu })
            if d.id == device.id && (app == App::Launcher || why.installs()) =>
        {
            reached_dfu(app, ctx, carried(&d, device), why)
        }
        // Back in iOS (it restarted normally, or an attempt ended there):
        // the round's screen again, waiting for Start (nothing pressed sent
        // it on); DFU mode by hand is taken meanwhile. With Skip recovery,
        // the buttons' steps again.
        (S::DfuAgain { device: d, why, seen, again, by_hand, .. }, E::Attached { device, mode: UsbMode::Normal }) if d.id == device.id => {
            let device = carried(&d, device);
            let again = again || seen == Some(UsbMode::Recovery);
            (S::DfuAgain { device, why, seen: Some(UsbMode::Normal), recovery: None, again, awaits_start: !by_hand, by_hand, started: false }, none())
        }
        (S::DfuAgain { device: d, why, again, by_hand, started, .. }, E::Attached { device, mode }) if d.id == device.id => {
            // It shows up in a system the run can't restart (the install
            // system, a loader), or in a Linux of ours: for a program
            // that waits for Start, the round goes on as one that begins
            // there does. The buttons' steps with their countdown, or
            // Start for the restart of Linux; never a screen without a key.
            // Likewise in pwned DFU mode, where this round (the helper's:
            // an install's is taken above) starts nothing.
            let waits = ctx.options.wait_for_start && (rules::user_restarts(mode) || mode == UsbMode::PwnedDfu);
            let (awaits_start, by_hand) = match (waits, mode) {
                (true, UsbMode::Installed) => (!by_hand, by_hand),
                (true, _) => (false, true),
                (false, _) => (false, by_hand),
            };
            (S::DfuAgain { device: carried(&d, device), why, seen: Some(mode), recovery: None, again, awaits_start, by_hand, started: started && !waits }, none())
        }
        // Off USB: on its way between modes, or unplugged.
        (S::DfuAgain { device, why, again, by_hand, started, .. }, E::Detached { id }) if device.id == id => {
            (S::DfuAgain { device, why, seen: None, recovery: None, again, awaits_start: false, by_hand, started }, none())
        }
        // Start: into recovery mode (with Skip recovery: the buttons' steps).
        (S::DfuAgain { device, why, seen: Some(at), recovery: None, again, awaits_start: true, .. }, E::Continue) => match restart_for_round(ctx, device, why, at) {
            // The press also starts the guided run once it is in recovery mode.
            (S::DfuAgain { device, why, seen, recovery, awaits_start, by_hand, .. }, effects) => {
                let started = effects.iter().any(|e| matches!(e, Effect::EnterRecovery(_) | Effect::RestartLinuxIntoRecovery(_)));
                (S::DfuAgain { device, why, seen, recovery, again, awaits_start, by_hand, started }, effects)
            }
            other => other,
        },
        // Still in DFU mode after a start that didn't work: Start tries again.
        (S::DfuAgain { device, why, seen: Some(UsbMode::Dfu), recovery: None, .. }, E::Continue) => reached_dfu(app, ctx, device, why),
        // Left in pwned DFU mode by a start that got in and failed later:
        // Start goes on from there, where the round installs or starts a
        // system (never the helper, as when it is seen there). For a
        // program that waits for Start (the command line, whose "Try
        // again" is this); the window's round is as it was.
        (S::DfuAgain { device, why, seen: Some(UsbMode::PwnedDfu), recovery: None, .. }, E::Continue)
            if ctx.options.wait_for_start && (app == App::Launcher || why.installs()) =>
        {
            reached_dfu(app, ctx, device, why)
        }
        (S::WaitPwned { device: d, why, .. }, E::Attached { device, mode: UsbMode::PwnedDfu }) if d.id == device.id => reached_dfu(app, ctx, carried(&d, device), why),
        // iOS again after it had left: that try didn't work.
        (S::WaitPwned { device: d, why, failed, left, restarting }, E::Attached { device, mode: UsbMode::Normal }) if d.id == device.id => {
            // The installer's own restart is no try.
            let tried = left && !restarting;
            (S::WaitPwned { device: carried(&d, device), why, failed: failed + u32::from(tried), left: false, restarting: restarting && !left }, none())
        }
        // Anything on the way there is not a result.
        (S::WaitPwned { device: d, why, failed, restarting, .. }, E::Attached { device, .. }) if d.id == device.id => {
            (S::WaitPwned { device: carried(&d, device), why, failed, left: true, restarting }, none())
        }
        (S::WaitPwned { device, why, failed, restarting, .. }, E::Detached { id }) if device.id == id => {
            (S::WaitPwned { device, why, failed, left: true, restarting }, none())
        }

        // ---- kDFU from the device's own iOS (kloader) ----
        (S::EnteringKdfu { device: d, why, .. } | S::KdfuPassword { device: d, why, .. }, E::Attached { device, mode: UsbMode::PwnedDfu }) if same_unit(&d, &device) => {
            reached_dfu(app, ctx, carried(&d, device), why)
        }
        (S::EnteringKdfu { device, why, problem, .. }, E::Detached { id }) if device.id == id => (S::EnteringKdfu { device, why, left: true, problem }, none()),
        // Back in iOS after it had left: kloader didn't get it to kDFU.
        (S::EnteringKdfu { device: d, why, left: true, problem: None }, E::Attached { device, mode: UsbMode::Normal }) if d.id == device.id => {
            let problem = "It started iOS again instead of kDFU mode.".to_owned();
            (S::EnteringKdfu { device: carried(&d, device), why, left: false, problem: Some(problem) }, none())
        }
        (S::EnteringKdfu { device: d, why, problem, .. }, E::Attached { device, mode: UsbMode::Normal }) if d.id == device.id => {
            (S::EnteringKdfu { device: carried(&d, device), why, left: false, problem }, none())
        }
        (S::EnteringKdfu { device: d, why, problem, .. }, E::Attached { device, .. }) if d.id == device.id => {
            (S::EnteringKdfu { device: carried(&d, device), why, left: true, problem }, none())
        }
        (S::EnteringKdfu { device, why, .. }, E::KdfuNeedsPassword) => (S::KdfuPassword { device, why, password: Secret::default(), problem: None }, none()),
        (S::EnteringKdfu { device, why, .. }, E::KdfuRefused(problem)) => (S::KdfuPassword { device, why, password: Secret::default(), problem: Some(problem) }, none()),
        (S::EnteringKdfu { device, why, left, .. }, E::KdfuFailed(problem)) => (S::EnteringKdfu { device, why, left, problem: Some(problem) }, none()),
        (S::EnteringKdfu { device, why, left, problem: None }, E::Timeout) => {
            let problem = "It didn't show up in kDFU mode in time.".to_owned();
            (S::EnteringKdfu { device, why, left, problem: Some(problem) }, none())
        }
        // Again, from iOS: the device must be running it.
        (S::EnteringKdfu { device, why, problem: Some(_), .. }, E::Retry) if ctx.at == Some(UsbMode::Normal) => enter_kdfu(device, why),
        (S::EnteringKdfu { device, .. } | S::KdfuPassword { device, .. }, E::Cancel) => start_over(device, ctx.at),
        (S::KdfuPassword { device, why, problem, .. }, E::EditIosPassword(password)) => (S::KdfuPassword { device, why, password, problem }, none()),
        (S::KdfuPassword { device, why, password, .. }, E::Continue) if !password.is_empty() && ctx.at == Some(UsbMode::Normal) => {
            let id = device.id.clone();
            (S::EnteringKdfu { device, why, left: false, problem: None }, vec![Effect::EnterKdfu { id, password: Some(password) }])
        }
        (S::KdfuPassword { device: d, why, password, problem }, E::Attached { device, .. }) if d.id == device.id => {
            (S::KdfuPassword { device: carried(&d, device), why, password, problem }, none())
        }

        // ---- Install ----
        (S::CreateAccount { device, env, erase_approved, slow, .. }, E::EditAccount(account)) => {
            (S::CreateAccount { device, account, env, erase_approved, slow }, none())
        }
        (S::CreateAccount { device, account, erase_approved, .. }, E::EnvReady { layout }) if target(&device, ctx.disk) == Target::WholeDevice => {
            (S::CreateAccount { device, account, env: Some(layout), erase_approved, slow: false }, none())
        }
        (S::CreateAccount { device, account, erase_approved, .. }, E::EnvReady { layout }) => {
            if !layout.has_room(&ctx.space) {
                return (S::NotPrepared { device, env: Some(layout) }, none());
            }
            if !layout.erased().is_empty() && !erase_approved {
                // Nothing is written before the erase is approved, which is
                // asked when the user presses Install (no interruption while
                // typing).
                return (S::CreateAccount { device, account, env: Some(layout), erase_approved, slow: false }, none());
            }
            (S::CreateAccount { device, account, env: Some(layout), erase_approved, slow: false }, vec![Effect::PrepareInstall])
        }
        (S::ConfirmErase { device, account, layout, .. }, E::Approve(approved)) => (S::ConfirmErase { device, account, layout, approved }, none()),
        // Approved: prepare (write the plan, stage the files) and install.
        (S::ConfirmErase { device, account, approved: true, .. }, E::Continue) => (
            S::Installing { device, percent: 0, link: Link::Up, streamed: false, step: None },
            vec![Effect::PrepareInstall, Effect::StartInstall(account)],
        ),
        (S::ConfirmErase { device, account, layout, .. }, E::Cancel) => {
            (S::CreateAccount { device, account, env: Some(layout), erase_approved: false, slow: false }, none())
        }
        // Install with partitions to erase: confirm first (a dialog over the form).
        // The whole device: its own system goes too, always asked (11.8f).
        (S::CreateAccount { device, account, env: Some(layout), erase_approved: false, .. }, E::Continue)
            if account.valid() && (!layout.erased().is_empty() || target(&device, ctx.disk) == Target::WholeDevice) =>
        {
            (S::ConfirmErase { device, account, layout, approved: false }, none())
        }
        (S::CreateAccount { device, account, env: Some(_), .. }, E::Continue) if account.valid() => (
            S::Installing { device, percent: 0, link: Link::Up, streamed: false, step: None },
            vec![Effect::StartInstall(account)],
        ),
        // Back to the split, by the helper it takes. The device has to leave
        // the install system first.
        (S::NotPrepared { device, .. }, E::Continue) => {
            if rules::helper(&ctx.options, &device).is_some_and(Helper::is_app) {
                let mode = ctx.at.unwrap_or(UsbMode::Install);
                return (S::Found { device, mode, confirm_skip: false, restart: true }, none());
            }
            to_dfu(ctx, device, Again::Split, ctx.at)
        }
        // "Resize" on the storage the install system read (the terminal's
        // account step): out of it for the split, as from "not prepared".
        (S::CreateAccount { device, env: Some(_), .. }, E::MakeRoom) if app == App::Installer && ctx.options.settles_storage && !ctx.disk => {
            if rules::helper(&ctx.options, &device).is_some_and(Helper::is_app) {
                let mode = ctx.at.unwrap_or(UsbMode::Install);
                return (S::Found { device, mode, confirm_skip: false, restart: true }, none());
            }
            to_dfu(ctx, device, Again::Split, ctx.at)
        }
        // Already in DFU when the next step would ask for it: take the step.
        (S::NotPrepared { device: d, .. }, E::Attached { device, mode: UsbMode::Dfu }) if d.id == device.id => reached_dfu(app, ctx, carried(&d, device), Again::Split),
        (S::SplitDone { device: d, .. } | S::InstallFailed { device: d }, E::Attached { device, mode: UsbMode::Dfu | UsbMode::PwnedDfu }) if d.id == device.id => {
            install_from_dfu(carried(&d, device))
        }
        // The install system went away (restarted into DFU): boot it again,
        // keeping what was typed.
        (S::CreateAccount { device: d, account, env: Some(_), .. } | S::ConfirmErase { device: d, account, .. }, E::Attached { device, mode: UsbMode::Dfu })
            if d.id == device.id =>
        {
            let device = carried(&d, device);
            let id = device.id.clone();
            (S::CreateAccount { device, account, env: None, erase_approved: false, slow: false }, vec![Effect::BootInstallEnv(id)])
        }
        // The image was in and the installed system is up: the device's "done"
        // got lost on the way, the install finished anyway.
        (S::Installing { device: d, streamed: true, .. }, E::Attached { device, mode: UsbMode::Installed }) if d.id == device.id => (
            S::Starting { device: carried(&d, device), title: system_name().into() },
            vec![Effect::Notify(format!("{} is installed.", system_name()))],
        ),
        (S::Installing { device, link, streamed, step, .. }, E::InstallProgress(percent)) => {
            (S::Installing { device, percent: percent.min(100), link, streamed, step }, none())
        }
        (S::Installing { device, link, step, .. }, E::Streamed) => (S::Installing { device, percent: 100, link, streamed: true, step }, none()),
        (S::Installing { device, link, .. }, E::InstallStep(step)) => {
            (S::Installing { device, percent: 100, link, streamed: true, step: Some(step) }, none())
        }
        (S::Installing { device, percent, streamed, step, .. }, E::Detached { id }) if device.id == id => {
            (S::Installing { device, percent, link: Link::Lost, streamed, step }, none())
        }
        (S::Installing { device: d, percent, streamed, step, .. }, E::Attached { device, .. }) if d.id == device.id => {
            (S::Installing { device: carried(&d, device), percent, link: Link::Up, streamed, step }, none())
        }
        (S::Installing { device, streamed, step, .. }, E::Reconnected { stream_incomplete: true }) if !streamed => {
            (S::Installing { device, percent: 0, link: Link::Up, streamed, step }, vec![Effect::RestartStream])
        }
        (S::Installing { device, percent, streamed, step, .. }, E::Reconnected { .. }) => {
            (S::Installing { device, percent, link: Link::Up, streamed, step }, none())
        }
        (S::Installing { device, .. }, E::InstallFinished { ok: true }) => {
            (S::Starting { device, title: system_name().into() }, vec![Effect::Notify(format!("{} is installed.", system_name()))])
        }
        (S::Installing { device, .. }, E::InstallFinished { ok: false }) => (S::InstallFailed { device }, none()),
        // The install system couldn't be opened or prepared: no endless wait
        // on the account form.
        (S::CreateAccount { device, .. }, E::InstallFinished { ok: false }) => (S::InstallFailed { device }, none()),
        // Into download mode again, the way it went first (5.23): its
        // install system starts as soon as it is there.
        (S::InstallFailed { device }, E::Retry) if device.model.download_mode() => (S::DownloadSteps { device }, none()),
        (S::InstallFailed { device }, E::Retry) => to_dfu(ctx, device, Again::Retry, ctx.at),

        // ---- Launcher ----
        // Detaches while launching change nothing: the chain drops the device
        // off USB a few times, and only its own result moves on.
        (S::Launching { device }, E::EntriesListed(entries)) => match entries.len() {
            0 => (S::NothingInstalled { device }, none()),
            1 => {
                let entry = &entries[0];
                (S::Starting { device, title: entry.title.clone() }, vec![Effect::BootEntry(entry.id.clone())])
            }
            _ => {
                let selected = entries.iter().position(|e| e.default).unwrap_or(0);
                (S::ChooseEntry { device, entries, selected }, none())
            }
        },
        (S::ChooseEntry { device, entries, .. }, E::SelectEntry(i)) if i < entries.len() => (S::ChooseEntry { device, entries, selected: i }, none()),
        (S::ChooseEntry { device, entries, selected }, E::Continue) => {
            let entry = entries[selected].clone();
            (S::Starting { device, title: entry.title }, vec![Effect::BootEntry(entry.id)])
        }

        // ---- Waits that take long, starts that fail ----
        // Detaches while booting are normal (the device re-enumerates between
        // stages); a real loss shows up as a timeout.
        (S::WaitingForIpados { device, .. }, E::Timeout) => (S::WaitingForIpados { device, slow: true }, none()),
        // "Start over": the device is found again in whatever mode it is in.
        (S::WaitingForIpados { device, slow: true } | S::CreateAccount { device, env: None, slow: true, .. }, E::Retry) => start_over(device, ctx.at),
        (S::CreateAccount { device, account, env: None, erase_approved, .. }, E::Timeout) => {
            (S::CreateAccount { device, account, env: None, erase_approved, slow: true }, none())
        }
        // A start that didn't work: the round again, with its reason; its
        // Start tries again (through recovery mode), or DFU mode by hand.
        (S::WaitingForIpados { device, .. }, E::ChainFailed(_)) => to_dfu_held(ctx, device, Again::RetryPrepare, ctx.at),
        (S::CreateAccount { device, env: None, .. }, E::ChainFailed(_)) => to_dfu_held(ctx, device, Again::Retry, ctx.at),
        (S::Launching { device } | S::Starting { device, .. }, E::ChainFailed(_)) if app == App::Launcher => to_dfu_held(ctx, device, Again::Retry, ctx.at),
        (state @ S::Starting { .. }, E::Continue) => (state, vec![Effect::Quit]),
        // Quitting from the temporary iPadOS restarts the iPad into normal iPadOS.
        (state @ (S::WaitingForIpados { .. } | S::ChooseSplit { .. } | S::SplitDone { .. }), E::Quit) => (state, vec![Effect::RestartIpad, Effect::Quit]),
        // Quit on a round's screen with the device in recovery mode, for a
        // program whose run ends there (the command line): it is restarted
        // into its own system first, rather than left in recovery mode.
        // (Auto-boot is back on since it was seen there, PrepareRecovery.)
        // Not once its run restarted it with the buttons held: it is on its
        // way into DFU mode then, and off USB.
        (state @ S::DfuAgain { seen: Some(UsbMode::Recovery), .. }, E::Quit) if ctx.options.leaves_recovery => {
            let id = state.device().expect("a round's device").id.clone();
            (state, vec![Effect::RestartFromRecovery(id), Effect::Quit])
        }
        // Quit with the entries listed, or with nothing to start: m1n1
        // holds the device in its proxy, with a black screen. For a program
        // whose run ends there it restarts into its own system first.
        (state @ (S::ChooseEntry { .. } | S::NothingInstalled { .. }), E::Quit) if ctx.options.leaves_proxy => {
            let id = state.device().expect("the launcher's device").id.clone();
            (state, vec![Effect::LeaveProxy(id), Effect::Quit])
        }
        (state, E::Quit) => (state, vec![Effect::Quit]),

        // Anything else leaves the state as it is.
        (state, _) => (state, none()),
    }
}

/// What a new sighting of the same device says of it, with what was known
/// before: the version and passcode state it told in iOS, or the user's
/// answer, stay.
fn carried(before: &Device, now: Device) -> Device {
    let os = if matches!(now.os, OsVersion::Exact(_)) { now.os } else { before.os };
    let passcode = now.passcode.or(before.passcode);
    Device { os, passcode, ..now }
}

/// While "Choose a system" is up: the selected system's first channel (a
/// link's, if it names one), fetched ahead while the user decides; Continue
/// takes the choice (the runtime stops what it no longer needs).
fn ahead(flow: Flow, at: usize) -> (Flow, Vec<Effect>) {
    let Some(system) = flow.systems.get(at) else { return (flow, Vec::new()) };
    let wanted = flow.system.as_ref().filter(|c| c.id == system.id).map(|c| c.channel).or(flow.channel);
    ahead_with(flow, at, wanted)
}

/// [`ahead`] with the channel the user picked: its release fetched ahead
/// instead of the one before.
fn ahead_with(flow: Flow, at: usize, wanted: Option<Channel>) -> (Flow, Vec<Effect>) {
    let Some(system) = flow.systems.get(at) else { return (flow, Vec::new()) };
    // Nothing of a system the device can't install.
    if flow.state.device().is_some_and(|d| system.unavailable_on(d).is_some()) {
        return (flow, Vec::new());
    }
    let chosen = Chosen { id: system.id.clone(), channel: system.pick(wanted) };
    if flow.system.as_ref() == Some(&chosen) {
        return (flow, Vec::new());
    }
    use_system(flow, chosen)
}

/// The system chosen (or its channel changed): its release from now on,
/// and what came from another one fetched again. A channel whose orchard
/// differs takes that orchard, and orchard's parts with it.
fn use_system(mut flow: Flow, chosen: Chosen) -> (Flow, Vec<Effect>) {
    let mut out = Vec::new();
    let orchard = flow.systems.iter().find(|s| s.id == chosen.id).map(|s| s.orchard_of(chosen.channel));
    if let Some(orchard) = orchard.filter(|o| !flow.orchard_pinned && *o != flow.options.orchard) {
        flow.options.orchard = orchard;
        // Orchard's parts (the board's layer, firmware, Pongo and m1n1) and
        // the kernel package follow it.
        for asset in [Asset::PlatformLayer, Asset::Firmware, Asset::Chain, Asset::KernelPackage] {
            flow.assets.set(asset, AssetState::NotStarted);
        }
        // (Its kernel patcher is orchard's; fetched again where the
        // ramdisk route is the helper, `route_files`.)
        flow.assets.set(Asset::Ramdisk, AssetState::NotStarted);
    }
    // Another system: its root and its package repository's kernel package.
    // Only another channel of the same system: its root (both channels share
    // the system's packages; the kernel follows orchard's channel). A kernel
    // package still on its way is fetched again too: the runtime stops every
    // download of the system before, and the account step waited for it
    // for good ("Still downloading", with nothing downloading). One that
    // failed reading the other channel's release is tried again with this one.
    let kernel_again = matches!(flow.assets.get(Asset::KernelPackage), AssetState::Fetching | AssetState::Failed(..));
    let again: &[Asset] = match &flow.system {
        Some(c) if c.id != chosen.id => &assets::FROM_SYSTEM,
        Some(c) if c.channel != chosen.channel && kernel_again => &assets::FROM_SYSTEM,
        Some(c) if c.channel != chosen.channel => &[Asset::RootImage],
        _ => &[],
    };
    for &asset in again {
        flow.assets.set(asset, AssetState::NotStarted);
    }
    // Its release is read anew: nothing of the one before is said of it.
    if flow.system.as_ref() != Some(&chosen) {
        flow.release = None;
    }
    flow.system = Some(chosen.clone());
    flow.assets.held = false;
    out.push(Effect::UseSystem(chosen));
    if !flow.root_waits() {
        out.extend(flow.assets.start(&assets::AT_START).into_iter().map(Effect::Fetch));
    }
    if flow.assets.board.is_some() {
        out.extend(flow.assets.start(&assets::WITH_BOARD).into_iter().map(Effect::Fetch));
    }
    (flow, out)
}

/// Whether `now` is the device `before` was: the same id, or `before` was
/// known only by its UDID (iOS didn't say its ECID) and `now` is a device
/// of the same board, which DFU mode names by its ECID.
fn same_unit(before: &Device, now: &Device) -> bool {
    // Not seen on USB yet (5.23: a board described before it is there) is
    // known by its board alone, like one iOS named by its UDID only.
    let by_board = before.id.0.starts_with("udid-") || before.id.0.is_empty();
    before.id == now.id || (by_board && !before.board.is_empty() && before.board == now.board)
}

/// One device is on USB, in `mode`.
fn found(device: Device, mode: UsbMode) -> (State, Vec<Effect>) {
    if device.support == Support::Unsupported {
        return (State::Unsupported { device, not_for: None }, Vec::new());
    }
    (State::Found { device, mode, confirm_skip: false, restart: false }, Vec::new())
}

/// "Start over": back to the device as it is now.
fn start_over(device: Device, at: Option<UsbMode>) -> (State, Vec<Effect>) {
    match at {
        Some(mode) => found(device, mode),
        None => (State::start(), Vec::new()),
    }
}

/// Continue on Found (`pressed`), or the device reaching iOS after it was
/// asked to restart: what [`rules::found`] announced. Only a press sends it
/// into recovery mode.
fn go_on(app: App, ctx: &Ctx, device: Device, mode: UsbMode, pressed: bool) -> (State, Vec<Effect>) {
    let to_dfu = |ctx: &Ctx, device, why, at| if pressed { to_dfu(ctx, device, why, at) } else { to_dfu_held(ctx, device, why, at) };
    let stay = |device| (State::Found { device, mode, confirm_skip: false, restart: false }, Vec::new());
    if !rules::found(app, &ctx.options, &device, mode, false).can_continue {
        return stay(device);
    }
    let id = device.id.clone();
    // Starting a system, or the install from pwned DFU mode or from the
    // device's own iOS through kDFU.
    // Waiting in m1n1's proxy (Options::from_proxy): the install system
    // goes through it.
    if app == App::Installer && mode == UsbMode::M1n1 {
        return install_from_dfu(device);
    }
    // A 32-bit board in pwned DFU mode, where only room is made: the
    // ramdisk route starts from there.
    if rules::ramdisk_from_pwned(app, &ctx.options, &device, mode) {
        return reached_dfu(app, ctx, device, Again::Prepare);
    }
    // kDFU from its own iOS leads into the install only where nothing makes
    // room on the device first ([`rules::found`]).
    let installs_through_kdfu = rules::kdfu_from_ios(&ctx.options, &device, mode) && rules::helper(&ctx.options, &device).is_none();
    if app == App::Launcher || mode == UsbMode::PwnedDfu || installs_through_kdfu {
        return match mode {
            // Pongo is where a start from DFU mode gets to: it goes on from there.
            UsbMode::Dfu | UsbMode::PwnedDfu | UsbMode::Pongo => reached_dfu(app, ctx, device, Again::Install),
            // In m1n1's proxy already: its entries are read from there.
            UsbMode::M1n1 if app == App::Launcher && ctx.options.leaves_proxy => launch(device),
            _ => to_dfu(ctx, device, Again::Install, Some(mode)),
        };
    }
    match (mode, rules::helper(&ctx.options, &device)) {
        (_, None) => stay(device),
        (UsbMode::Normal, Some(h)) if h.is_app() => helper_setup(device),
        // Out of recovery mode the installer restarts the device itself.
        (UsbMode::Recovery, Some(h)) if h.is_app() => {
            (State::Restarting { device, slow: false }, vec![Effect::PrepareRecovery(id.clone()), Effect::RestartFromRecovery(id)])
        }
        // Out of DFU mode it can't: the user restarts it.
        (_, Some(h)) if h.is_app() => (State::Found { device, mode, confirm_skip: false, restart: true }, Vec::new()),
        (UsbMode::Dfu, Some(_)) => reached_dfu(app, ctx, device, Again::Prepare),
        (_, Some(_)) => to_dfu(ctx, device, Again::Prepare, Some(mode)),
    }
}

/// The helper app is signed and installed; the runtime says whether that
/// needs a sign-in first.
fn helper_setup(device: Device) -> (State, Vec<Effect>) {
    let id = device.id.clone();
    (State::HelperInstalling { device }, vec![Effect::InstallHelper(id)])
}

/// The state of a round into DFU mode for a device last seen in `at`,
/// where nothing sends it on (a device running iOS or Orchard Linux waits
/// for Start).
fn dfu_round(device: Device, why: Again, at: Option<UsbMode>) -> State {
    let awaits_start = matches!(at, Some(UsbMode::Normal | UsbMode::Installed));
    State::DfuAgain { device, why, seen: at, recovery: None, again: false, awaits_start, by_hand: false, started: false }
}

/// Begins a round into DFU mode after a button for it (Continue, Skip,
/// Try again, Start): the installer sends a device running iOS into
/// recovery mode, and the guided run follows there. With "Skip recovery"
/// chosen in that screen's Options it doesn't: the round shows how to enter
/// DFU mode with the buttons straight from iOS. Where running the command
/// is no press for it (the command line, Options::wait_for_start), the
/// round waits for Start (Enter) first. One that runs something the
/// installer can't leave (the install system, a loader) is the user's to
/// restart first; the round's screen says so. A device the installer can't
/// take from DFU mode into a loader is the user's to bring into pwned DFU
/// mode. DFU mode entered by hand is taken all along.
fn to_dfu(ctx: &Ctx, device: Device, why: Again, at: Option<UsbMode>) -> (State, Vec<Effect>) {
    round(ctx, device, why, at, !ctx.options.wait_for_start)
}

/// A round into DFU mode that nothing pressed begins (a start that
/// didn't work, the split stopped with the device away, iOS come up by
/// itself): the device is never restarted into recovery mode before Start.
fn to_dfu_held(ctx: &Ctx, device: Device, why: Again, at: Option<UsbMode>) -> (State, Vec<Effect>) {
    round(ctx, device, why, at, false)
}

/// [`to_dfu`]; `go`: the restart into recovery mode goes out now.
fn round(ctx: &Ctx, device: Device, why: Again, at: Option<UsbMode>, go: bool) -> (State, Vec<Effect>) {
    // A device that enters kDFU from its own iOS goes there from iOS.
    if why.installs() && at == Some(UsbMode::Normal) && rules::kdfu_from_ios(&ctx.options, &device, UsbMode::Normal) {
        return enter_kdfu(device, why);
    }
    // A 32-bit board's ramdisk starts from a patched iBSS: the device's own
    // iOS takes it into kDFU where the Options allow it, else the user's
    // board takes it into pwned DFU mode. Nothing is restarted for it.
    if !why.installs() && rules::ramdisk_needs_pwned(&ctx.options, &device) {
        if at == Some(UsbMode::Normal) && rules::kdfu_from_ios(&ctx.options, &device, UsbMode::Normal) {
            return enter_kdfu(device, why);
        }
        let failed = u32::from(why == Again::RetryPrepare && at == Some(UsbMode::Normal));
        return (State::WaitPwned { device, why, failed, left: at != Some(UsbMode::Normal), restarting: false }, Vec::new());
    }
    // `orchard dfu enter` ends in plain DFU mode, where the user's board
    // takes over: Linux is restarted into recovery mode as on any board.
    if why.installs() && device.routes.needs_pwned() && !ctx.options.stop_in_dfu && !(at == Some(UsbMode::Installed) && !go) {
        // The user's board takes the device as it is, running iOS: nothing
        // is restarted. Back in iOS after a start that didn't work, that
        // try counts. A launch from the installed system restarts it into
        // recovery mode first, where the board takes it as from iOS; where
        // that fails the wait for pwned DFU mode goes on all the same.
        let failed = u32::from(matches!(why, Again::Retry | Again::RetryPrepare) && at == Some(UsbMode::Normal));
        let effects = match at {
            Some(UsbMode::Installed) => vec![Effect::RestartLinuxIntoRecovery(device.id.clone())],
            _ => Vec::new(),
        };
        return (State::WaitPwned { device, why, failed, left: at != Some(UsbMode::Normal), restarting: false }, effects);
    }
    let id = device.id.clone();
    let (effects, by_hand) = match at {
        Some(UsbMode::Normal) if go && ctx.options.skip_recovery => (Vec::new(), true),
        Some(UsbMode::Normal) if go => (vec![Effect::EnterRecovery(id)], false),
        // Only `orchard dfu enter` and a launch of another entry go on
        // from Linux (rules::found). "Buttons only" chosen on the round's
        // screen: its steps, as from iOS.
        Some(UsbMode::Installed) if go && ctx.options.skip_recovery => (Vec::new(), true),
        Some(UsbMode::Installed) if go => (vec![Effect::RestartLinuxIntoRecovery(id)], false),
        // Where only the buttons lead out (the install system, a loader):
        // for a program that counts their steps down (the command line),
        // the round is the buttons' run, not a wait for a restart.
        Some(mode) if ctx.options.wait_for_start && rules::user_restarts(mode) && !(mode == UsbMode::Installed && !go) => (Vec::new(), true),
        // Left in pwned DFU mode with a round for the helper, which never
        // starts from it (its start got in and failed later): only the
        // buttons lead out, and the same program counts their steps.
        Some(UsbMode::PwnedDfu) if ctx.options.wait_for_start && !why.installs() => (Vec::new(), true),
        _ => (Vec::new(), false),
    };
    let state = match dfu_round(device, why, at) {
        State::DfuAgain { device, why, seen, recovery, again, awaits_start, started, .. } => {
            State::DfuAgain { device, why, seen, recovery, again, awaits_start: awaits_start && effects.is_empty() && !by_hand, by_hand, started }
        }
        other => other,
    };
    (state, effects)
}

/// Start on the round's screen, the device running iOS (or Orchard Linux):
/// the restart into recovery mode, or with Skip recovery the buttons' steps.
fn restart_for_round(ctx: &Ctx, device: Device, why: Again, at: UsbMode) -> (State, Vec<Effect>) {
    round(ctx, device, why, Some(at), true)
}

/// From iPadOS on to the install, after "Your iPad is ready" (8.15) or
/// "Erase iPadOS" (8.21): where the user's board takes the device, iPadOS
/// restarts for it; elsewhere the round into DFU mode.
fn to_install(ctx: &Ctx, device: Device) -> (State, Vec<Effect>) {
    if device.routes.needs_pwned() {
        return (State::WaitPwned { device, why: Again::Install, failed: 0, left: false, restarting: true }, vec![Effect::RestartIpad]);
    }
    to_dfu(ctx, device, Again::Install, ctx.at)
}

/// Into kDFU from the device's own iOS: kloader, with a key of ours or the
/// password given before.
fn enter_kdfu(device: Device, why: Again) -> (State, Vec<Effect>) {
    let id = device.id.clone();
    (State::EnteringKdfu { device, why, left: false, problem: None }, vec![Effect::EnterKdfu { id, password: None }])
}

/// How long the device may take from kloader's start to kDFU.
pub const KDFU_WAIT: std::time::Duration = std::time::Duration::from_secs(600);

/// DFU mode is reached: what the round was for.
fn reached_dfu(app: App, ctx: &Ctx, device: Device, why: Again) -> (State, Vec<Effect>) {
    // `orchard dfu enter`: DFU mode is where it ends; nothing starts there.
    if ctx.options.stop_in_dfu {
        return (State::Found { device, mode: UsbMode::Dfu, confirm_skip: false, restart: false }, Vec::new());
    }
    if app == App::Launcher {
        return launch(device);
    }
    if why.installs() {
        return install_from_dfu(device);
    }
    // The helper app (Dopamine, Amethyst; the only route on A12/A13) runs in
    // the device's own iPadOS, which DFU mode can't start: the user restarts
    // it, and the split is looked at there (it used to boot palera1n here,
    // which fails on those chips).
    if why == Again::CheckSplit && rules::helper(&ctx.options, &device).is_some_and(Helper::is_app) {
        return (State::Found { device, mode: UsbMode::Dfu, confirm_skip: false, restart: true }, Vec::new());
    }
    let id = device.id.clone();
    (State::WaitingForIpados { device, slow: false }, vec![Effect::BootIpadosWithOverlay(id)])
}

/// The launcher starts the device in DFU mode, then what's installed.
fn launch(device: Device) -> (State, Vec<Effect>) {
    let id = device.id.clone();
    (State::Launching { device }, vec![Effect::ListEntries(id)])
}

/// The device is in DFU and the storage is (believed to be) split: boot the
/// install environment and ask for the account meanwhile.
fn install_from_dfu(device: Device) -> (State, Vec<Effect>) {
    let id = device.id.clone();
    (
        State::CreateAccount {
            device,
            account: Account::default(),
            env: None,
            erase_approved: false,
            slow: false,
        },
        vec![Effect::BootInstallEnv(id)],
    )
}

/// Whether iPadOS can be resized to `bytes` on `layout`: not below its
/// smallest size (`removing`: without its snapshot, which goes first), not
/// above the storage, and with the least room the system needs after it
/// (none where the run only makes room).
fn split_fits(layout: &Layout, bytes: u64, removing: bool, options: &Options, space: &Space) -> bool {
    let total = layout.bytes().total;
    let needs = if options.only_room { 0 } else { u64::from(space.minimum_gb()) * GB };
    bytes >= layout.least_ipados(removing) && bytes <= total && bytes + needs <= total
}

/// A size in GB as the screens say it: "16", "5.3".
fn in_gb(bytes: u64) -> String {
    let gb = (bytes + GB / 2) / GB;
    if (gb * GB).abs_diff(bytes) <= GB / 20 { gb.to_string() } else { format!("{:.1}", bytes as f64 / GB as f64) }
}

/// The split the slider opens at: the existing one if the storage was split
/// before, otherwise the recommended size if it fits.
/// Where the divider starts: the existing split when there is one; else half
/// the storage, leaving iPadOS what it uses plus [`SUGGESTED_BUFFER_GB`], and
/// never below the minimum (within what fits at all).
pub fn suggested_size(layout: &Layout, space: &Space) -> u32 {
    let max = layout.max_omarchy_gb();
    if layout.outside_gb() > 0 {
        return layout.outside_gb().min(max);
    }
    let half = layout.total_gb / 2;
    let leaving = layout.total_gb.saturating_sub(layout.ipados_kept_gb() + SUGGESTED_BUFFER_GB);
    half.min(leaving).max(space.minimum_gb()).min(max)
}

#[cfg(test)]
mod system_name_tests {
    use super::SystemName;

    // A slot of its own: the global one is read by tests running alongside.
    #[test]
    fn a_later_choice_replaces_the_name() {
        let name = SystemName::new("the system");
        assert_eq!(name.get(), "the system");
        name.set("Omarchy A");
        name.set("Minimal Alpine");
        assert_eq!(name.get(), "Minimal Alpine");
        name.set("Omarchy A");
        assert_eq!(name.get(), "Omarchy A");
        // Choosing a name again reuses it instead of leaking another copy.
        name.set("Minimal Alpine");
        assert_eq!(name.0.lock().unwrap().1.len(), 2);
    }
}

#[cfg(test)]
mod device_words {
    use super::*;

    #[test]
    fn a_start_that_didnt_work_keeps_its_reason_for_dfu_mode_again() {
        let device = Device { id: DeviceId("e".into()), board: "j71b".into(), name: "iPad".into(), model: Model::IpadHome, sequence: Sequence::HomePower, support: Support::Supported, os: OsVersion::Unknown, routes: Routes::default(), arm: false, a11: false, passcode: None, whole_device: false };
        let flow = Flow { state: State::WaitingForIpados { device, slow: false }, ..Flow::new() };
        let (flow, _) = step(App::Installer, flow, Event::StartAttempt(3));
        assert_eq!(flow.start_attempt, 3);
        let (flow, _) = step(App::Installer, flow, Event::ChainFailed("palera1n: Unable to perform checkm8".into()));
        assert!(matches!(flow.state, State::DfuAgain { why: Again::RetryPrepare, .. }));
        assert_eq!(flow.start_problem.as_deref(), Some("palera1n: Unable to perform checkm8"));
        assert_eq!(flow.start_attempt, 0);
    }

    #[test]
    fn texts_follow_the_device() {
        assert_eq!(words_for(1, "Your iPad restarts into iPadOS."), "Your iPhone restarts into iOS.");
        assert_eq!(words_for(0, "Your iPad restarts into iPadOS."), "Your iPad restarts into iPadOS.");
        assert_eq!(words_for(3, "Reconnect the cable at your iPad. iPadOS starts."), "Reconnect the cable at your iPod touch. iOS starts.");
        assert_eq!(words_for(4, "Reconnect the cable at your iPad. iPadOS starts."), "Reconnect the cable at your Apple TV. tvOS starts.");
        // An Apple TV has no Lock Screen: the words about it are dropped.
        assert_eq!(
            words_for(4, "Your iPad hasn't answered yet. If it shows the Lock Screen or Home Screen and nothing happens, start over."),
            "Your Apple TV hasn't answered yet. If it shows the Home Screen and nothing happens, start over."
        );
        assert_eq!(words_for(4, "Leave it connected and unlock your iPad when the Lock Screen appears."), "Leave it connected.");
        assert_eq!(words_for(4, "Unlock your iPad and tap Trust, so the installer can restart it."), "");
        // A Fire TV Stick: no Lock Screen either, and its boot ROM's mode is download mode.
        assert_eq!(words_for(5, "Your iPad is getting ready in the meantime."), "Your Fire TV Stick is getting ready in the meantime.");
        assert_eq!(words_for(5, "Put your iPad in pwned DFU mode with your board."), "Put your Fire TV Stick in download mode with your board.");
        assert_eq!(words_for(5, "in DFU mode"), "in download mode");
        // A Galaxy with lk2nd: fastboot mode, Android, and no Lock Screen step.
        assert_eq!(words_for(6, "Put your iPad in pwned DFU mode with your board."), "Put your Galaxy in fastboot mode with your board.");
        assert_eq!(words_for(6, "Leave it connected and unlock your iPad when the Lock Screen appears."), "Leave it connected.");
        assert_eq!(words_for(6, "iPadOS stays as it is."), "Android stays as it is.");
        assert_eq!(words_for(5, "Leave it connected and unlock your iPad when the Lock Screen appears."), "Leave it connected.");
        assert_eq!(
            words_for(0, "Your iPad hasn't answered yet. If it shows the Lock Screen or Home Screen and nothing happens, start over."),
            "Your iPad hasn't answered yet. If it shows the Lock Screen or Home Screen and nothing happens, start over."
        );
    }
}
