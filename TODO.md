# To do

What is decided but not done, with why. Remove an entry when it is done.

## Routes

`install`, `launch` and `run` take a boot route: one function each in
`crates/runtime` (`chain.rs`: palera1n and checkra1n into Pongo; `ibss.rs`:
gaster and a patched iBoot), chosen from `routes.toml` in the board data,
and following the device through a session (`crates/device`). The planner
that `prep`, `load` and `boot` ran on is gone. Still to do:

- **Access routes** (`access.*` in `routes.toml`): `resize` and the
  installer app on palera1n, checkra1n and Dopamine. Today the storage is
  split through palera1n only (`chain::boot_ipados`); checkra1n's and
  Dopamine's ways are in resize-apfs's scripts.
- **The old data formats.** `boards` still reads `boot-paths.toml` into the
  copy of the data and `boot.json` schema 2 (chains with patch steps,
  `loaders.cascadia`). Only the 32-bit autogo chain and the A12 and A13
  patches use the steps; the 32-bit `ibss` route needs none of it (the open
  patcher on the chip's stages, as on the 64-bit boards). What stays is
  decided with autogo, which stays as it is for now.
- **A device in use has words, not a screen of its own.** The flow gives
  the title and the hint (`Flow::in_use`), and the windows show them on the
  "more than one device" screen's layout. Not looked at in a window yet.
- **The USB session files' old place.** `build` reads `usb-session` and
  `usb-identity` from `boot/session/` in the data and still falls back to
  `src/orchard/` (`crates/build/src/ram.rs`). Drop the fallback once a
  dev build has them in `boot/session/`.

## macOS asks before a new accessory connects

Seen on a MacBook on 2026-11-27, twice: the first time a device shows up
with USB ids this Mac has not seen at that port (Pongo, then a RAM-booted
Linux), macOS asks "Allow accessory to connect?". Until it is answered the
device is in the system's USB list (`ioreg -p IOUSB`) but is not handed to
programs: `devices` does not list it, and `run` waited its whole time for
Linux and ended with a timeout while Linux was up.

To do: tell the two apart and say so ("macOS is asking whether to allow
this accessory; click Allow") in `devices`, in a route's waits and on the
windows' screens. What marks a held-back device in the registry has to be
read off one while the question is open; the next new identity (the install
system, an installed system) will ask again.

## Not run on a device yet

These came in with the cut-over from orchard's Python and were checked with
tests and the scripted demo only:

- the firmware of the 32-bit boards in `install`: `fw build --type
  peripheral` makes every output of the j2a, k93, n42 and p105 recipes from
  Apple's restore images (the encrypted system image read in place, the
  IMG3 kernel with its published key); no install has run past that step
  with it;
- `--ecid` and `--location` for `install` and `launch`;
- the guided run from recovery mode in `install` and `launch` (the steps,
  Enter and Esc, the countdown): seen in the demo
  (`ORCHARD_DEMO_RECOVERY=1 orchard launch --demo`), not with a device;
- the lock in the runtime;
- the `checkra1n` boot route (`install`, `launch` and `run` by the `ibss`
  route ran on a j71b);
- the `autogo` route; the `ibss` route on the 32-bit boards from a boot
  ROM that checkm8 from a Pico entered; `install` and `launch` on them (the
  `ibss` sequence from kDFU booted an iPhone 5, OrchardLinux/m1n1#17);
- `run` in a distribution checkout (its boot is `install`'s);
- `devices` asking a device that runs iOS for its name and ECID;
- that `install --ssh` knows the unit (`user-UNIT`, the old host key
  forgotten): it takes the id from the install environment's USB serial,
  else makes it from the serial number seen in recovery mode. DFU mode
  gives no serial number (seen on a j71b). Unchecked: that the install
  environment's serial has `ID:`, and that recovery's `SRNM` is the device
  tree's `serial-number`. If neither holds, a reinstalled unit's old host
  key stays and the error says which line to remove;
- `capture-adt`: the parser and the partition lookup are tested on made
  trees and tables; no real tree was captured. Its check of the unit id
  on USB against the tree's serial number is a note, not a refusal, until
  one capture shows it holds;
- `ssh-access`: the login is tested against a scripted one, never against
  a system's real serial login;
- `shell`, `exec`, `push` and `pull` (`crates/remote`) reached an installed
  system on a j71b; no RAM payload yet, whose host key is read over the
  serial console.

Not run on Linux at all (written on macOS): the udev rule (`setup usb`, and
what `install` and `launch` install when access is refused), and `setup`'s
package installs with apt, dnf and pacman.

## A username of the user's choice (backlog)

Today the release names its one user (`user` under `[install.account]`) and
the image must already have it; the window shows it read-only. Wanted
eventually: the user picks the name, checked against rules the release gives
(for Omarchy, from its setup form: `^[a-z_][a-z0-9_-]*[$]?$`, at most 32
characters, its list of reserved names; suggested keys `username_pattern`,
`reserved_usernames`), in the window and with `--username`.

Decided (2026-11-29): don't rename a baked-in user. Its per-user setup
leaves the old name in the home folder and in system settings (greetd's
configuration names it, written by `omarchy-system-login`), so a rename
needs a fix-up from the distribution anyway. Instead the image ships no
regular user; orchard's finish step creates it and runs the setup command
the release declares, in the installed root (for full Omarchy:
`omarchy-apply-system --install-user NAME` and `omarchy-system-login NAME
--autologin`, which the image build runs for `tablet` today). A release that
still names a baked-in user keeps today's behaviour.

Backlogged because that setup then runs in the install environment on the
device, written for a full system (it may need `/proc`, `/dev`, a network),
and fails late if it fails. Needs: orchard (finish step, schema), tools
(form field, `--username`, rules), omarchy-orchard (build without `tablet`,
manifest).
