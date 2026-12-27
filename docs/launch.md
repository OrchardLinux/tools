# launch

```sh
orchard launch
```

starts a system installed on the connected device, as Orchard (the
launcher) does. The device is taken to m1n1, which reads the boot entries on
the device's own boot partition and starts one by itself, as at power-on.

- **One system installed**: it starts.
- **Several**: m1n1's boot picker shows on the device for five seconds, then
  the default starts.
- **A volume key held until the picker shows**: it waits for a choice, iOS
  included. The volume keys choose, power starts. It also opens when the
  default can't start, with the reason
  ([orchard's boot contract](https://github.com/OrchardLinux/orchard/blob/main/docs/boot-contract.md#boot-picker)).
- **An m1n1 that doesn't start systems by itself**: the computer starts the
  default. Only where none is the default they are listed: ↑ and ↓ (or j and
  k) move the mark and Enter starts that system; a number starts that row;
  Esc or q leaves without starting. Without a terminal the first starts.
  Each row names the system once: its title, with the word of its kernel
  release that tells it apart from an entry of the same title (a kernel
  `orchard kernel add` put there: "Omarchy A dev-flip2"), then the release,
  then "(default)". Rows fit the terminal's width (COLUMNS, else the
  terminal's own; where neither says, nothing is cut): a long release is
  cut in the middle with "…".
- `--list` prints the systems (id, name, kernel where the id doesn't carry
  it, which is the default) and starts nothing. The device stays in m1n1.
- `--from-proxy` uses an already connected m1n1. Run `orchard launch --from-proxy --list`, then
  `orchard launch --from-proxy --entry ID` to start the chosen entry in the same session.
  With `--m1n1 FILE` or `--index SOURCE` the device restarts into iOS and
  starts again with that m1n1.
- `--entry ID` starts exactly that entry. An unknown id ends the run with
  exit status 2.
- **Nothing installed**: exit status 6.
- **More than one Apple device on USB** and none named with `--device`,
  `--ecid` or `--location`: on a terminal the run asks which one
  ([devices.md](devices.md#naming-a-device)); without one (or with
  `--json`), before it touches or holds any, the run lists them all, in
  whatever state each is (iOS, DFU or kDFU, recovery, Pongo, m1n1, a
  running system), and ends with exit status 5: it can't know which one is
  meant. Name it with `--ecid` (`orchard devices` lists them) or unplug the
  others. With one device the run is for that one alone, at its USB port, as
  with `--location`: a device that shows up or changes state elsewhere while
  it runs is neither taken nor waited for.
- **None of the entries can start** (each has a problem, such as an m1n1
  that predates 32-bit entries): the run says each entry's problem and which
  m1n1 read them.
- **Waiting in m1n1's proxy** (where an earlier start ended): a plain launch
  goes on from it when the m1n1 that runs can start the entry; otherwise it
  restarts the device into iOS and goes on from there.
- **The installed system runs already**: a plain launch says so and ends
  (status 0). With `--entry ID` or `--list`, after Enter (the DFU steps
  show meanwhile, and DFU mode by hand counts too), it restarts the system
  straight into recovery mode, as `orchard dfu enter` does (iBoot's auto-boot off
  over SSH with `sudo -n`, then a restart), and goes on from there. Where
  that can't be done (no SSH, sudo wants a password, the kernel keeps
  iBoot's settings read-only) it says why, shows the button steps and goes
  on as soon as the device is in recovery or DFU mode.
- Whenever m1n1 came up and the start can't go on, the device restarts into
  its own system rather than waiting in the proxy. On a board entered by
  kDFU a failed start ends the run with the reason (status 6), the phone
  taken back to iOS where it waits in m1n1 or recovery mode.

The run ends once m1n1 has the device and shows no need for the computer
(up to 12 seconds after it was sent), or when the start command is out; the
system continues on the device by itself.

Finding the device, DFU mode, naming one device, the boards it works on and
how the device is entered are the same as for
[install](install.md#finding-the-device), with `--palera1n-version` and
`--port-reset`:
`--boot ROUTE`, with `--ibss`, `--palera1n` and `--checkra1n` as its short
forms here, where a route can only mean the boot route. A board entered by
kDFU is taken there from its own iOS
([install](install.md#kdfu-from-the-devices-own-ios)), with `--no-kloader`,
`--kloader`, `--ios-key`, `--ios-password-file` and `--ios-password`
(`--ios-resize` only matters to install).
A 32-bit board starts the m1n1 of the release its system came from, and
only a build that starts the system's 32-bit entries (`architecture arm`).
The choice is made while the phone is still in iOS: where there is none,
the run ends there with the reason. In order:
`--m1n1 FILE`; the release's, with `--index SOURCE` (as install's SOURCE);
the one kept for this device by its last install or `--index` launch
(`<cache>/private/installed/<ecid>/`); the newest release build for the
board this computer downloaded; Orchard's published build for the board.
An m1n1 named with `--m1n1` or `--index` that can't start 32-bit entries
is refused, not passed over.
That includes the guided run from recovery mode in a terminal, and the
usual DFU steps without one.
`--wait SECONDS` and `--log FILE` too.

Any Ctrl-C ends the run (exit status 8).

## From a disk file

```sh
orchard launch --disk [FILE]
```

starts a system that was installed into a disk file on this computer
(`orchard install NAME --disk`, [install.md](install.md#into-a-disk-file))
and serves the file to the device until the system shuts down. The device
must be in DFU mode; `--wait SECONDS` waits for it.

- Without `FILE` it is the disks folder's disk file made with this device
  (the ECID its boot partition records). None, or several, are listed with
  what to pass instead.
- A file made with another device of the same model starts only after a
  question in a terminal: what the system read from that device (its
  calibration, addresses) may not fit this one.
- The entry comes from the file's own boot partition: loader.conf's default,
  or `--entry ID`. `--disk FILE --list` lists them without a device.
- The entry's kernel and device tree start through m1n1 by the board's
  route, its initrd (orchard's) with a hook behind it that attaches the file
  over USB before the root is looked for. Serial and USB network come up as
  on every start.
- The run keeps serving the file until the system shuts down, which it tells
  the computer, and then ends. A dropped cable only pauses the system: plug
  it back in, at any port, and it carries on. The first Ctrl-C only warns;
  a second one stops serving, like pulling the power.
- On the 32-bit boards the device starts by the `ibss` route as `launch`
  does; the disk file's hook has not run on one.

Events and exit statuses: [reference.md](reference.md#install-and-launch).

## Development kernels

```sh
orchard kernel add --kernel arch/arm/boot/zImage --modules out/lib/modules/RELEASE
orchard launch --entry dev-TOKEN-RELEASE
orchard kernel remove RELEASE
```

puts a kernel you built beside the installed system's own, over SSH as the
user the install let this computer sign in as (`--user`, `--host` as for
`orchard shell`); sudo asks for that user's password at a terminal.
Without one (a script, `--json`), give it with `--password-file FILE`
(`-` for stdin), never on the command line; if sudo refuses, its reason is
in the error. Its entry, `dev-TOKEN-RELEASE`, titled the system's title and a
short word from the kernel's own release part (`Omarchy A dev-flip2`), takes the system's own device
tree unless `--dtb` gives another, and the system's kernel arguments with
`--options ARGS` after them. Its initrd is the one `--initrd` gives, or else
made from the system's own: the same BusyBox and init, with the storage and
USB modules it loads taken from `--modules` (they must match the kernel). A
kernel that has the root's storage driver neither as a module nor built in
gets no entry, and the error says which driver; the system's own initrd is
never reused, since it holds only its own kernel's modules. The device tree keeps
the board's file name (`t8010-j71b.dtb`), whichever file `--dtb` names, and
the entry is checked against m1n1's rules before `kernel add` reports it,
so `orchard launch --entry` finds it. The system's own entry stays the
default: a plain `orchard launch`, or a restart, starts it as before. The
entry stays out of the system's kernel updates (`boot-entries sync`), and
its modules directory is marked as its own: a release the system installed
itself, and the running one, are refused. `orchard kernel list` lists them.
A system an older installer made, without `/etc/orchard/boot-entry`, is
found by its entry on the boot partition, and the file is written from it
once, as `boot-entries` does.

```sh
orchard kernel update --kernel TREE
```

replaces the system's own kernel instead, with one built from the kernel tree
TREE for the connected board, as an install puts it down: its modules, device
trees and platform files, and the start-up files made from them. The rest of
the system and its data stay. It starts with the next restart. If the new
start-up files can't be made, the old kernel goes back. A kernel that a
package installed under the same release is refused: that one is updated with
the system.
