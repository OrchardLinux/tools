# Orchard on a jailbroken iPhone or iPad (iOS host)

Orchard's command line can run *on* a jailbroken device and boot Linux on a
*second* device over USB, with no computer. This is the same `orchard` you run
on a Mac or on Linux, built for `aarch64-apple-ios` and signed for a rootless
jailbreak.

## What you need

- A **host** device jailbroken with **Dopamine** (iOS/iPadOS 15–16, rootless;
  `/var/jb`). A terminal app (NewTerm) or SSH to it.
- A **target** device with an **A8–A11** chip (iPhone 6/6s/7/8/X, matching
  iPads), for the palera1n route. The other routes are untested from iOS.
- A **Lightning-to-USB camera adapter** on the host (ideally the model with a
  power passthrough port), and a normal cable to the target.

## Install

Install `orchard-iphoneos-arm64.deb` with your package manager (Sileo: add the
file, or `Filza`/`dpkg -i` on the host). Then, in a terminal on the host:

```
orchard devices
```

## Boot a device

Plug the target in and unlock it, then run one of these. Orchard talks to a
target running iOS itself (iOS has no usbmuxd): tap Trust on it, and follow
the steps into DFU mode as on the desktop, or put it into DFU mode by hand.
An iPhone 8 (iOS 16.7.12, Dopamine) started the Linux installed on an iPhone X
this way with `orchard launch --palera1n` on 2026-12-27.

- `orchard launch` — start a Linux system already installed on the target.
- `orchard install <distribution>` — install one into space iOS already gave
  up (untested from iOS).
- `orchard run --no-build <payload>` — boot a RAM payload a computer built.

The default boot route is `ibss`, which takes m1n1's Mach-O build. A plain
m1n1 (`--m1n1 m1n1.bin`) needs `--palera1n`.

`orchard shell` / `orchard exec` reach a running Linux system over its USB
network, as on the desktop (untested from iOS).

## What does not work on the host

- **Building images.** The kernel, m1n1 and the rest compile in Podman
  containers, which iOS has no equivalent of. `orchard build`, and `orchard
  run` without `--no-build`, stop with a message pointing you to a computer.
  Build there, copy the payload or distribution over, and boot it here.

- **Making room for Linux.** `orchard resize` and `install --split` need the
  companion or the ramdisk programs, whose pins `build-ios.sh` does not write,
  or xtool, which has no iOS build. Split the storage from a computer once.

## Notes

- Keep the terminal app in the foreground during a boot. iOS suspends a
  backgrounded app, which would kill the exploit mid-run; Orchard takes a
  display-sleep assertion to stop the screen locking, but a manual switch away
  still suspends it.
- palera1n's official iOS build is fetched and run exactly as the desktop runs
  its own, pinned by size and SHA-256.
- Two devices on one cable: run against one target at a time.
