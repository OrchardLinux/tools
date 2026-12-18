# Orchard tools

<!-- platform:start -->
For the whole Apple A-series platform: iPads and iPhones from A5 to A13.
<!-- platform:end -->

## Install

```sh
curl -fsSL https://github.com/OrchardLinux/tools/releases/latest/download/install.sh | sh
```

installs Orchard, one app: the installer and the launcher in its window, and
`orchard`, the command line. On macOS it is `Orchard.app` in
`~/Applications`, built for your Mac (Apple silicon or Intel), with
`~/.local/bin/orchard` leading into it; on Linux with a
display, `~/.local/bin/orchard` with a menu entry. The latest release,
checked against its checksums (`sh -s -- --cli`: the command line on its own, without the
window, as on Linux without a display). On Linux it then offers what this
computer lacks for installing (in WSL usbipd-win; the window's libraries), asking first; usbmuxd is not needed. Orchard updates itself:
the window takes a newer release for its next start, and `orchard update`
replaces it at once. Every change merged to main is released. A distribution's own install.sh
(`curl -fsSL https://github.com/OrchardLinux/omarchy-a/releases/latest/download/install.sh | sh`)
is the same, and then opens the window to install that system. With
an iPad or iPhone connected, unlocked and trusted:

```sh
orchard app                   # the window: install, or start what is installed
orchard install omarchy-a     # install a distribution in the terminal
orchard launch                # start what is installed
orchard doctor                # what this computer has and lacks
```

[`docs/`](docs/README.md) has every command.

To try your own kernel or Mesa in a system, run `orchard build` in its
source tree: in a kernel tree it builds the connected board's kernel, in a
Mesa tree Omarchy A with that Mesa (`--device BOARD` names the board).
After an edit only what changed compiles
([docs/build.md](docs/build.md#mesa-and-kernel-trees)).

To work on it, build it instead (Rust 1.98):

```sh
git clone https://github.com/OrchardLinux/tools && cd tools
cargo build --release -p orchard-cli    # target/release/orchard
```

## Tested installs

| Device | Distribution | Computer | With |
| --- | --- | --- | --- |
| iPad (7th generation) | Omarchy A | Linux (Omarchy on an Apple M1) | `orchard install` |
| iPad (6th generation) Wi-Fi | Omarchy A | Linux | the installer window |

## What is here

The programs that run on your computer to put Linux on an iPad or iPhone and
start it, built in Rust on shared libraries:

- **Orchard**, one app for every distribution:
  - its window installs a distribution such as
    [Omarchy A](https://github.com/OrchardLinux/omarchy-a) (splitting the
    device's storage first), and later starts the installed system;
  - it is the command line (`orchard`) too: the same building blocks for
    scripts and development. Its documentation is in [`docs/`](docs/README.md).
- **orchard**, the command line on its own, without the window, for computers
  without a display.

They build on [orchard](https://github.com/OrchardLinux/orchard), which holds
what runs on the device. macOS (Apple Silicon and Intel) and Linux (x86_64 and
aarch64).

## Layout

| Path | What it is |
| --- | --- |
| `crates/app` | The installer and Orchard windows (GPUI) |
| `crates/flow` | Their state: one statechart, one update function, no I/O |
| `crates/runtime` | Runs the flow: downloads, boots, the companion link (usbmux), the install |
| `crates/usb` | USB transports: DFU, recovery, Pongo, m1n1 |
| `crates/boards` | Device descriptions and firmware recipes |
| `crates/formats` | File formats Apple devices and Linux boots use |
| `crates/cache` | Pinned downloads and the cache |
| `crates/build` | `build`: the component cache and orchard's producers |
| `crates/remote` | `shell`, `exec`, `push`, `pull`: a running system over SSH or the serial console |
| `crates/device`, `crates/cli` | The command line |
| `docs` | What `orchard` does, command by command |
| `TODO.md` | What is decided but not done |
| `companion` | The iPad app that splits the storage, with its helper |
| `crates/inapp`, `ios-installer` | The installer that runs on the device itself: its engine, app and helper ([`ios-installer/README.md`](ios-installer/README.md)) |
| `packaging` | Release builds, promotion, and a distribution's `install.sh` (`distribution-install.sh`) |
| `vendor` | Patched or pinned third-party code (see each `PATCHED.md`) |

## Build

```sh
cargo build --release -p orchard-installer-app   # orchard-app, the app (published as orchard)
cargo build --release -p orchard-cli             # orchard, the command line on its own
cargo test --workspace
```

Linux needs libxkbcommon and the Wayland, X11 (xcb), Vulkan, fontconfig,
FreeType, ALSA and OpenSSL headers for the windows
(`packaging/linux/Containerfile` lists the packages); the command line alone
needs none of them, and nothing needs libusb. The companion needs Xcode
(`companion/build.sh`); it is not built into Orchard: a published build pins
one companion and downloads it when the storage split needs it (from the
`companion` release, `packaging/companion.sh`), and a build of your own takes
`companion/out` from its checkout (`orchard app --companion DIR`: another). Release artifacts:
`packaging/build-macos.sh ZIP PROGRAM`, `packaging/build-linux.sh <arch>`
(Podman) and `packaging/package-linux.sh <arch>`.

## License

GPL-2.0-or-later (`LICENSE`). Vendored code keeps its own license, in its
directory.

## Name and logo

The Orchard Linux name and the pear logo are not covered by the code
licenses; see [TRADEMARKS.md](TRADEMARKS.md) and [NOTICE](NOTICE).
