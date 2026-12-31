use clap::{Args, Parser, Subcommand, ValueEnum};
use orchard_device::select::{Hooks, Selector};
use orchard_usb::Mode;

/// The version, and in a published build the commit it was built from.
pub(crate) fn version() -> &'static str {
    orchard_version::with_commit()
}

#[derive(Parser)]
#[command(
    name = "orchard",
    version = version(),
    about = "Boot Linux on iPhones and iPads over USB"
)]
pub struct Cli {
    #[command(flatten)]
    pub global: Global,
    #[command(subcommand)]
    pub command: Command,
}

/// Options every command takes.
#[derive(Args, Clone)]
pub struct Global {
    /// Print one JSON document instead of text
    #[arg(long, global = true)]
    pub json: bool,
    /// Orchard data directory, the one containing devices/; defaults to a
    /// copy of orchard's main branch
    #[arg(long, global = true, env = "ORCHARD_DATA")]
    pub data: Option<std::path::PathBuf>,
    /// Cache directory; defaults to the platform's cache directory
    #[arg(long, global = true, env = "ORCHARD_CACHE")]
    pub cache: Option<std::path::PathBuf>,
    #[command(flatten)]
    pub device: DeviceArgs,
}

/// How a running system is reached.
#[derive(Args, Debug, Clone)]
pub struct ReachArgs {
    /// An installed system's user (default: the one its install let this
    /// computer sign in as)
    #[arg(long, conflicts_with = "ram")]
    pub user: Option<String>,
    /// An SSH address, instead of the device on USB
    #[arg(long)]
    pub host: Option<String>,
    /// With --host: a RAM payload, reached as root
    #[arg(long, requires = "host")]
    pub ram: bool,
}

/// Which device to work on. Every command uses these same flags, and
/// chooses its device with [`Global::selector`].
#[derive(Args, Default, Clone)]
pub struct DeviceArgs {
    /// Only devices of this board, as `orchard devices` names them (e.g.
    /// j71b, tank); for build, run and install also the board to build for
    #[arg(long = "device", value_name = "BOARD", global = true)]
    pub board: Option<String>,
    /// Device ECID, in any hex spelling
    #[arg(long, global = true)]
    pub ecid: Option<String>,
    /// USB location, as `orchard devices` prints it
    #[arg(long, global = true)]
    pub location: Option<String>,
}

impl Global {
    /// The device flags as the one selector every command that works on one
    /// device chooses it with: `--device`, `--location` and `--ecid` narrow
    /// down what is connected; where several devices still match and a
    /// person is at the terminal (no --json), they choose one from a list,
    /// else the command says how to name one.
    pub fn selector(&self, mode: Option<Mode>) -> Selector {
        let (data, cache) = (self.data.clone(), self.cache.clone());
        let pick = (!self.json && crate::commands::term::interactive()).then(|| crate::commands::pick::picker(data.clone(), cache.clone()));
        Selector {
            ecid: self.device.ecid.clone(),
            location: self.device.location.clone(),
            mode,
            board: self.device.board.clone(),
            hooks: Hooks::new(move || crate::commands::pick::catalog(data.as_deref(), cache.as_deref()), pick).asking(crate::commands::pick::told()),
        }
    }
}

#[derive(Subcommand)]
pub enum Command {
    /// Install a system on your connected iPad or iPhone (as the
    /// graphical installer does); --json prints one event per line
    Install(crate::commands::install::InstallArgs),
    /// Start a system installed on your connected iPad or iPhone (as
    /// Orchard, the launcher, does)
    Launch(crate::commands::install::LaunchArgs),
    /// Build a project: DIRECTORY/init and optional DIRECTORY/rootfs into a
    /// RAM payload for every board of one platform; in a distribution
    /// checkout (orchard.toml [release]), its release
    Build(crate::commands::build::BuildArgs),
    /// Resolve what a distribution build takes from orchard finished
    /// (kernels, m1n1, Pongo, tools) into one JSON document
    Inputs(crate::commands::build::InputsArgs),
    /// Write the source keys of the components a dev build publishes
    /// (component-keys.json), from the data's files alone
    #[command(hide = true)]
    ComponentKeys {
        /// Where to write the document
        #[arg(long)]
        output: std::path::PathBuf,
        /// Platforms (default: every arm64 platform)
        platform: Vec<String>,
    },
    /// Start m1n1 from DFU mode, alone or with a Linux it boots in RAM
    Run(crate::commands::run::Args),
    /// Resize iOS or iPadOS on the device to make room for Linux, from
    /// Apple's restore system or with the Resize APFS app
    Resize(crate::commands::resize::Args),
    /// Experimental: commands for the program in Apple's restore ramdisk
    /// (orchard run --apple-ramdisk --ramdisk-program), one line given or a
    /// prompt
    #[command(hide = true)]
    RamdiskShell {
        /// One command line to run; without it, a prompt
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        line: Vec<String>,
    },
    /// orchard's own usbmux server, for Linux without usbmuxd: orchard
    /// starts it detached itself where it needs one
    #[command(hide = true)]
    Usbmuxd,
    /// Pipe stdin and stdout to a port on a device running iOS, through
    /// usbmuxd (an ssh ProxyCommand for the checkra1n access route)
    #[command(hide = true)]
    UsbmuxProxy {
        port: u16,
        udid: String,
    },
    /// Pass stdin and stdout to an address through one network interface
    /// (an ssh ProxyCommand that tells apart devices on USB, which all have
    /// the same address)
    #[command(hide = true)]
    NetProxy {
        /// The interface to connect through
        #[arg(long, required_unless_present = "unit", conflicts_with = "unit")]
        interface: Option<String>,
        /// The device by its unit, or `any` for the only one connected
        #[arg(long)]
        unit: Option<String>,
        host: String,
        port: u16,
    },
    /// List connected devices
    Devices(DevicesArgs),
    /// Wait until one device shows up in a mode
    Wait {
        /// The mode to wait for
        mode: ModeArg,
        #[command(flatten)]
        timeout: TimeoutArgs,
    },
    /// Open a shell on the running RAM payload or installed system
    Shell {
        #[command(flatten)]
        reach: ReachArgs,
    },
    /// Run a command on the running RAM payload or installed system:
    /// orchard exec -- CMD...
    Exec {
        #[command(flatten)]
        reach: ReachArgs,
        /// The command and its arguments, after `--`
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Copy a file of this computer to the running RAM payload or installed
    /// system, checked by SHA-256
    Push {
        /// The file here
        local: std::path::PathBuf,
        /// Where it goes on the device
        remote: String,
        #[command(flatten)]
        reach: ReachArgs,
        /// Over the USB serial console (a payload without SSH; up to 16 MiB)
        #[arg(long, conflicts_with_all = ["host", "ram"])]
        serial: bool,
    },
    /// Copy a file of the running RAM payload or installed system to this
    /// computer, checked by SHA-256
    Pull {
        /// The file on the device
        remote: String,
        /// Where it goes here
        local: std::path::PathBuf,
        #[command(flatten)]
        reach: ReachArgs,
        /// Over the USB serial console (a payload without SSH; up to 16 MiB)
        #[arg(long, conflicts_with_all = ["host", "ram"])]
        serial: bool,
    },
    /// Let this computer sign in over SSH to an installed system that was
    /// installed without it: signs in once on its USB serial console with
    /// the user's password
    SshAccess {
        /// The installed system's user (default: the one remembered, else asked)
        #[arg(long)]
        user: Option<String>,
    },
    /// Save Apple's device tree (ADT) of the device a RAM payload runs on,
    /// read over its USB serial console; for bringing up a board
    CaptureAdt {
        /// Where to save it; must not exist. The file names the unit: keep
        /// it private
        #[arg(long)]
        output: std::path::PathBuf,
    },
    /// Keep one device locked while a command runs; orchard commands in it
    /// work on that device
    Session {
        /// Seconds all device work in the session may take together
        #[arg(long, value_parser = seconds)]
        timeout: Option<std::time::Duration>,
        /// The command to run, after `--`
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// A development kernel beside the installed system's own, over SSH
    /// with sudo: `orchard launch --entry dev-…` starts it, and the system's
    /// own entry stays the default
    Kernel {
        #[command(subcommand)]
        command: KernelCommand,
        #[command(flatten)]
        reach: ReachArgs,
        /// A file whose first line is the device user's password for sudo
        /// (- for stdin), so no terminal is needed; never the password itself
        #[arg(long, value_name = "FILE", global = true)]
        password_file: Option<std::path::PathBuf>,
    },
    /// Look inside firmware archives (IPSWs)
    Fw(FwArgs),
    /// List the boards in the orchard data
    Boards,
    /// Show what the orchard data says about one board
    Board {
        /// Board name, as `boards` lists them
        name: String,
    },
    /// Show where board data comes from, or refresh it
    Data {
        #[command(subcommand)]
        command: Option<DataCommand>,
    },
    /// Open Orchard's window: the installer and the launcher (the app
    /// only; this command line on its own has no window)
    App {
        /// What the window takes (--system ID, --channel stable|dev)
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Replace this program with its latest release
    Update {
        /// The newest build of main instead of the latest release
        #[arg(long)]
        dev: bool,
    },
    /// Show what this computer has of what orchard uses, and what each is
    /// needed for; changes nothing
    Doctor,
    /// Get one of the things doctor lists as missing; without a name, show
    /// them
    Setup {
        /// What to get, as doctor names it: usb, usbmuxd, usbipd (WSL),
        /// window, podman, git, python
        names: Vec<String>,
        /// Only what is missing, after asking on the terminal (for the
        /// install scripts; never fails)
        #[arg(long)]
        ask: bool,
    },
    /// Show the cache, or delete from it: downloaded files and build
    /// components
    Cache {
        /// Default: ls
        #[command(subcommand)]
        command: Option<CacheCommand>,
    },
    /// Talk to a device in DFU mode
    Dfu {
        #[command(flatten)]
        timeout: TimeoutArgs,
        #[command(subcommand)]
        command: DfuCommand,
    },
    /// Talk to a device in recovery mode (iBoot)
    Recovery {
        #[command(flatten)]
        timeout: TimeoutArgs,
        #[command(subcommand)]
        command: RecoveryCommand,
    },
    /// Talk to a device running PongoOS
    Pongo {
        #[command(flatten)]
        timeout: TimeoutArgs,
        #[command(subcommand)]
        command: PongoCommand,
    },
    /// Talk to the m1n1 proxy
    M1n1 {
        #[command(flatten)]
        timeout: TimeoutArgs,
        #[command(subcommand)]
        command: M1n1Command,
    },
}

/// What a boot chain's firmware is built with, where a chain is prepared.
#[derive(Args)]
pub struct FirmwareArgs {
    /// Firmware key file (also ORCHARD_FIRMWARE_KEYS)
    #[arg(long)]
    pub keys: Option<std::path::PathBuf>,
    /// IM4M manifest; defaults to the bundled chip manifest
    #[arg(long)]
    pub im4m: Option<std::path::PathBuf>,
}

/// What m1n1 is to boot, packed behind it.
#[derive(Args)]
pub struct PayloadArgs {
    /// Kernel image
    #[arg(long, requires = "dtb")]
    pub kernel: Option<std::path::PathBuf>,
    /// Device tree; repeat for several, which keep their order
    #[arg(long, requires = "kernel")]
    pub dtb: Vec<std::path::PathBuf>,
    /// Initramfs archive, compressed or not
    #[arg(long, requires = "kernel")]
    pub initramfs: Option<std::path::PathBuf>,
    /// Kernel command line
    #[arg(long, requires = "kernel")]
    pub bootargs: Option<String>,
    /// Boot logo in m1n1's own format
    #[arg(long, requires = "kernel")]
    pub logo: Option<std::path::PathBuf>,
}

/// How long one device action may take.
#[derive(Args)]
pub struct TimeoutArgs {
    /// Seconds the action may take
    #[arg(long, global = true, default_value = "30", value_parser = seconds)]
    pub timeout: std::time::Duration,
}

fn seconds(text: &str) -> Result<std::time::Duration, String> {
    let seconds: f64 = text.parse().map_err(|_| "not a number of seconds")?;
    std::time::Duration::try_from_secs_f64(seconds).map_err(|_| "not a time span".into())
}

/// A number in decimal, or in hex with `0x`.
fn number(text: &str) -> Result<u64, String> {
    let parsed = match text.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => text.parse(),
    };
    parsed.map_err(|_| "not a decimal or 0x hex number".into())
}

#[derive(Subcommand)]
pub enum DfuCommand {
    /// Bring the connected device into DFU mode, as palera1n -D: from iOS
    /// through recovery mode, then the button steps; from Orchard Linux the
    /// same, restarted into recovery mode with auto-boot off; starts nothing
    /// there
    Enter {
        /// Seconds to wait for the device; 0 waits for ever
        #[arg(long, default_value = "0")]
        wait: u64,
        /// Go through it with a pretend device: linux (its password; "wrong"
        /// is refused), no-answer, ios or again; touches nothing on USB
        #[arg(long, value_enum, value_name = "CASE", num_args = 0..=1, require_equals = true, default_missing_value = "linux", conflicts_with = "wait")]
        demo: Option<DemoDfu>,
    },
    /// Read the DFU status and state
    Status,
    /// Clear an error status; the device returns to idle
    ClearStatus,
    /// Abandon a transfer in progress; the device returns to idle
    Abort,
    /// Send an image and make the boot ROM run it
    Send {
        /// The image file
        file: std::path::PathBuf,
    },
    /// Reset the device's USB port
    Reset,
}

/// What the pretend device of `orchard dfu enter --demo` does.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemoDfu {
    /// Runs a system that wants its password
    Linux,
    /// Runs one that doesn't answer over USB at first
    NoAnswer,
    /// Runs its own system
    Ios,
    /// Comes back in recovery mode after the first try
    Again,
    /// Starts its own system again after the first try
    Back,
    /// Runs its own system and is locked
    Locked,
}

/// What the pretend device of `orchard resize --demo` has on its storage.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemoResize {
    /// Its own system has all of it: the ramdisk through DFU mode
    Ramdisk,
    /// A system snapshot holds space (iOS 12 to 14)
    Snapshot,
    /// An earlier system after it, which a resize erases
    Linux,
    /// Hardly any room: its own system can't get much smaller
    Full,
    /// It restarts while its storage is resized: the resize is continued
    Interrupted,
    /// The first try to enter DFU mode ends in its own system again
    Missed,
    /// The first start of the ramdisk doesn't work
    Retry,
}

/// What the pretend device of `orchard launch --demo` has installed.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemoLaunch {
    /// One system: it starts
    Start,
    /// Several systems: which one is asked
    Choose,
    /// Nothing: an install is offered in the same run
    Nothing,
    /// One system, and the first start doesn't get into DFU mode
    Again,
    /// One system, and the first try to enter DFU mode ends in its own system again
    Missed,
    /// One system, and its first start doesn't work
    Retry,
}

/// What the pretend device of `orchard install --demo` has on its storage.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemoInstall {
    /// Room beside its own system
    Fresh,
    /// A running Debian, which is replaced
    Existing,
    /// Two installed systems, of which one stays
    Several,
    /// No room: its own system has to get smaller first
    Shrink,
    /// No room, and its own system is erased instead
    Erase,
    /// The first start doesn't work
    Retry,
    /// The first start fails with the device still in DFU mode
    RetryDfu,
    /// The first try to enter DFU mode ends in iPadOS again
    Missed,
    /// It doesn't come back on USB until its plug is put in again
    Lost,
    /// An iPhone 5: 32-bit, started from its own iOS
    Phone32,
    /// Two devices connected, the second known three seconds later
    Devices,
    /// An iPhone 4s whose storage can't be read: a disk file instead
    Unreadable,
    /// A Fire TV Stick: all of its storage
    Firetv,
    /// The system sets no account: nothing is asked
    NoAccount,
    /// The system lets this computer in by USB debugging
    UsbDebugging,
    /// The system brings its own kernel: installed, not started
    OwnKernel,
    /// All three, as an Android image has them
    Android,
}

#[derive(Subcommand)]
pub enum RecoveryCommand {
    /// Upload a file into iBoot's load buffer
    Send {
        /// The file to upload
        file: std::path::PathBuf,
    },
    /// Run one iBoot command
    Command {
        /// The command line, as one argument
        command: String,
    },
    /// Read one iBoot environment variable
    Getenv {
        /// Variable name
        name: String,
    },
    /// Set auto-boot and save it; `on` also restarts the device into iOS
    AutoBoot {
        /// on: start the system by itself; off: stay in recovery mode
        state: OnOff,
        /// With `on`: don't restart the device
        #[arg(long)]
        no_reboot: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

#[derive(Subcommand)]
pub enum PongoCommand {
    /// Read the shell's new output and whether it is busy
    Output,
    /// Upload a file into Pongo's load buffer
    Send {
        /// The file to upload
        file: std::path::PathBuf,
    },
    /// Send one command line to the shell
    Command {
        /// The command line, as one argument
        command: String,
    },
}

#[derive(Subcommand)]
pub enum M1n1Command {
    /// Pack m1n1 and what it is to boot into one image file; needs no device
    Pack {
        /// m1n1 itself
        file: std::path::PathBuf,
        #[command(flatten)]
        payload: PayloadArgs,
        /// Where to write the image
        #[arg(long, short)]
        out: std::path::PathBuf,
    },
    /// Check that the proxy answers
    Ping,
    /// Run one proxy operation and print its result
    Call {
        /// Operation number
        #[arg(value_parser = number)]
        operation: u64,
        /// Up to six arguments
        #[arg(value_parser = number, num_args = 0..=6)]
        args: Vec<u64>,
    },
    /// Read device memory
    Read {
        /// Start address
        #[arg(value_parser = number)]
        address: u64,
        /// Number of bytes
        #[arg(value_parser = number)]
        size: u64,
    },
    /// Write a file into device memory
    Write {
        /// Start address
        #[arg(value_parser = number)]
        address: u64,
        /// The file to write
        file: std::path::PathBuf,
    },
}

#[derive(Subcommand)]
pub enum DataCommand {
    /// Fetch orchard's main branch now, and which m1n1 and Pongo are current
    Update,
    /// Fetches main's newer copy for the next command (orchard runs it itself).
    #[command(hide = true)]
    FetchNext,
}

#[derive(Subcommand)]
pub enum CacheCommand {
    /// List cached files and build components
    Ls,
    /// Delete all cached files
    Clear,
    /// Delete build components
    Rm {
        /// COMPONENT (all of its entries) or COMPONENT/KEY-PREFIX, such as
        /// kernel-j71b/0bd1204e
        #[arg(required = true)]
        entries: Vec<String>,
    },
    /// Keep only the most recently used build components of each kind
    Prune {
        /// Entries per component to keep
        #[arg(long, default_value = "5")]
        keep: usize,
    },
}

#[derive(Args)]
pub struct FwArgs {
    #[command(subcommand)]
    pub command: Fw,
}

#[derive(Subcommand)]
pub enum KernelCommand {
    /// Put a kernel and its modules on the system as an entry of its own
    /// (dev-TOKEN-RELEASE). Its release must differ from the system's own
    /// kernels'
    Add {
        /// The kernel image (arch/arm/boot/zImage, arch/arm64/boot/Image)
        #[arg(long)]
        kernel: std::path::PathBuf,
        /// Its modules as make modules_install leaves them: lib/modules/RELEASE
        #[arg(long)]
        modules: std::path::PathBuf,
        /// An initrd made for this kernel (default: one made from the
        /// system's own, with this kernel's modules)
        #[arg(long)]
        initrd: Option<std::path::PathBuf>,
        /// The device tree (default: the system's own entry's)
        #[arg(long)]
        dtb: Option<std::path::PathBuf>,
        /// Kernel arguments after the system's own
        #[arg(long, value_name = "ARGS")]
        options: Option<String>,
    },
    /// Replace the system's own kernel with one built from a kernel tree. The
    /// rest of the system and its data stay; it starts with the next restart
    Update {
        /// The kernel tree to build
        #[arg(long, value_name = "TREE")]
        kernel: std::path::PathBuf,
    },
    /// Take a development kernel off again: its entry, files and modules
    Remove {
        /// Its release
        release: String,
    },
    /// The development kernels on the system
    List,
}

#[derive(Subcommand)]
pub enum Fw {
    /// Show the version, the boards a firmware covers, and a board's recipe
    Info {
        #[command(flatten)]
        source: SourceArgs,
    },
    /// List archive members, or a directory inside a disk image with --image
    Ls {
        #[command(flatten)]
        source: SourceArgs,
        /// Directory inside the disk image
        #[arg(default_value = "/")]
        path: String,
        #[command(flatten)]
        image: ImageArgs,
    },
    /// Build a board's boot or peripheral firmware into a directory
    Build {
        /// Board name from the orchard data
        board: String,
        #[arg(long = "type", value_enum, default_value = "boot")]
        kind: KindArg,
        /// Boot chain; defaults to the board's sole chain
        #[arg(long)]
        chain: Option<String>,
        /// Firmware key file (also ORCHARD_FIRMWARE_KEYS)
        #[arg(long)]
        keys: Option<std::path::PathBuf>,
        /// IM4M manifest; defaults to the bundled chip manifest
        #[arg(long)]
        im4m: Option<std::path::PathBuf>,
        /// Directory to write into; files go below it at their destinations
        #[arg(long)]
        out: std::path::PathBuf,
        /// Acquire missing boot keys from the selected DFU device (may run gaster)
        #[arg(long)]
        device_keys: bool,
        /// Build what this version can, and list the outputs it cannot make
        #[arg(long)]
        skip_unsupported: bool,
    },
    /// Print a recipe input, an archive member, or a file inside a disk image with --image
    Cat {
        #[command(flatten)]
        source: SourceArgs,
        /// Recipe input name (with a board), member name, or file path inside the disk image
        path: String,
        #[command(flatten)]
        image: ImageArgs,
    },
}

/// Which firmware to open.
#[derive(Args)]
pub struct SourceArgs {
    /// A board name from the orchard data, an https:// URL, or a local file
    pub firmware: String,
    /// With a board name: the boot recipe or the peripheral firmware recipe
    #[arg(long = "type", value_enum, default_value = "boot")]
    pub kind: KindArg,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum KindArg {
    Boot,
    Peripheral,
}

impl From<KindArg> for orchard_boards::catalog::Kind {
    fn from(k: KindArg) -> Self {
        match k {
            KindArg::Boot => Self::Boot,
            KindArg::Peripheral => Self::Peripheral,
        }
    }
}

/// Which disk image of a firmware to look into.
#[derive(Args)]
pub struct ImageArgs {
    /// Manifest component holding the disk image, such as OS
    #[arg(long)]
    pub image: Option<String>,
    /// Board, as `fw info` lists them; needed when the firmware covers several
    #[arg(long, requires = "image")]
    pub board: Option<String>,
    /// Volume name; needed when the disk image has several
    #[arg(long, requires = "image")]
    pub volume: Option<String>,
}

#[derive(Args)]
pub struct DevicesArgs {
    /// Only devices in this mode
    #[arg(long)]
    pub mode: Option<ModeArg>,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum ModeArg {
    Dfu,
    Recovery,
    Pongo,
    M1n1,
    Linux,
}

impl From<ModeArg> for Mode {
    fn from(m: ModeArg) -> Mode {
        match m {
            ModeArg::Dfu => Mode::Dfu,
            ModeArg::Recovery => Mode::Recovery,
            ModeArg::Pongo => Mode::Pongo,
            ModeArg::M1n1 => Mode::M1n1,
            ModeArg::Linux => Mode::Linux,
        }
    }
}

impl Global {
    /// The board data directory: `--data`, or the copy of orchard's main
    /// branch, fetched or refreshed as needed.
    pub fn data_dir(&self) -> orchard_cache::Result<std::path::PathBuf> {
        let store = orchard_cache::store::Store::open(self.cache.as_deref())?;
        Ok(crate::commands::data::resolve(self.data.as_deref(), &store)?.dir)
    }
}


#[cfg(test)]
mod documented {
    use super::*;
    use clap::CommandFactory;

    /// Every command and every option is in `docs/`, which the published
    /// documentation is made from.
    #[test]
    fn every_command_and_option_is_in_the_docs() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs");
        let mut docs = String::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "md") {
                docs.push_str(&std::fs::read_to_string(path).unwrap());
            }
        }
        // A name counts where it stands by itself: `--keep` is not `--keep-going`.
        let stands = |name: &str| {
            docs.match_indices(name).any(|(at, _)| {
                let after = docs[at + name.len()..].chars().next();
                let before = docs[..at].chars().next_back();
                !after.is_some_and(|c| c.is_ascii_alphanumeric() || c == '-') && !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '-')
            })
        };
        let mut missing = Vec::new();
        let mut open = vec![(String::new(), Cli::command())];
        while let Some((path, command)) = open.pop() {
            for arg in command.get_arguments().filter(|arg| !arg.is_hide_set()) {
                if let Some(long) = arg.get_long().filter(|long| !matches!(*long, "help" | "version")) {
                    if !stands(&format!("--{long}")) {
                        missing.push(format!("{path} --{long}"));
                    }
                }
            }
            for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set() && sub.get_name() != "help") {
                let name = format!("{path} {}", sub.get_name()).trim().to_owned();
                if !stands(&name) {
                    missing.push(name.clone());
                }
                open.push((name, sub.clone()));
            }
        }
        missing.sort();
        assert!(missing.is_empty(), "not in docs/: {missing:#?}");
    }
}
