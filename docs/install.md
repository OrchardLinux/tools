# install

```sh
orchard install NAME
```

installs a distribution on the connected iPad or iPhone. It is the flow of
Orchard's window (`orchard app`) on a terminal: it shows the same steps, asks the same
questions, and takes an option where a script cannot answer.

At a terminal every run goes step by step, on every device: the device, the
system (where none is named; one the device can't run says why), the
storage, DFU mode, the account, which is typed while the device starts, and
the install. An option answers its question before it is asked. The sections
below say what each step does. A run without a terminal asks nothing, and
`--json` keeps its own text and events.

The storage comes before DFU mode, so making room takes two rounds into DFU
mode (the resize, then the install) and erasing iPadOS one. The question has
the same four rows on every device and in every mode it is found in; a row
that can't be taken on this device is greyed, and the first that can is lit:

- **Split the storage**, the first install's way: iPadOS gives up space, with the code of [`orchard resize`](resize.md)
  from the ramdisk, or with an app where the ramdisk doesn't start
  ([The helper that resizes](#the-helper-that-resizes)). The run goes on with
  the install by itself. Greyed where no helper fits the device or its iOS
  (the 32-bit boards, an A12 or A13 outside iOS or with an iOS the app
  doesn't cover).
- **Erase iPadOS**: the system gets the whole storage
  ([Erasing iPadOS](#erasing-ipados)). Greyed on the 32-bit boards. On a
  Fire TV Stick or a Galaxy it is the one way onto the device, approved
  with the typed word once the install system has read the storage.
- **A disk file on this computer**: what `--disk` does
  ([Into a disk file](#into-a-disk-file)); the device's own system stays as
  it is. A file of that name that is there already is asked about. Greyed
  for a system that brings its own kernel.
- **Skip this step**, only for a device that has been set up before: into the
  space that was split off then. It is asked once more, as nothing tells
  before DFU mode whether there is any. Nothing is erased without another
  question.

Where the install system can't read the device's storage (an iPhone 4s,
whose flash its kernel doesn't show), nothing was written and the same
question comes back, with every row that needs that storage greyed: the disk
file can be taken in the same run, with what was typed and downloaded. The
install system that runs was started for the device's own storage, so the
device goes into DFU mode once more for the one that takes the file. With
`--yes`, `--split`, `--no-split` or without a terminal the run ends there
instead, and says that nothing was written.

A Fire TV Stick is asked before its case is opened, so that a disk file is
known before its install system starts; one found in download mode starts at
once and is asked on its install system.

Where the disk is shown as bars (a running Orchard system, or the storage as
the install system read it), the same ways are keys under it, always in the
same order: Enter install, r resize, e erase, d disk file, Esc cancel. One
that can't be taken there is greyed.

A device that runs an Orchard system lists its partitions over SSH, and the
step shows the whole disk at once: iPadOS, the boot partition, the new system
and every other system, each with whether it stays, is new or will be erased.
iPadOS doesn't say how the disk is split, so nothing is said about it there.
What counts is the disk as the install system reads it:
it is compared with what you approved, and where it differs you are asked
again. Only what is really replaced is erased, after typing `erase`. The
system is downloaded while you put the device into DFU mode.

In a development build `--demo` goes through the steps with a pretend device
and touches nothing on USB: `--demo=fresh` (the default), `--demo=existing`
(a running Debian that is replaced), `--demo=several` (two systems, one
stays), `--demo=shrink` (no room), `--demo=erase` (no room, iPadOS is erased),
`--demo=retry` (the first start fails), `--demo=lost` (it doesn't come back on
USB until its plug is put in again), `--demo=phone32` (an iPhone 5, from
its own iOS: the rows it can't take are greyed), `--demo=unreadable` (an
iPhone 4s whose storage can't be read, and a disk file instead),
`--demo=firetv` (a Fire TV Stick), or a system that sets no
account (`--demo=no-account`), lets this computer in by USB debugging
(`--demo=usb-debugging`), brings its own kernel (`--demo=own-kernel`) or all
three, as an Android image does (`--demo=android`).

What it prints fits the terminal's width, as it is at that moment (`COLUMNS`
where it is set, else the terminal's own): long lines are wrapped between
words under their indent, the storage's bars get shorter or put their
legend on the row below, and the progress line drops what doesn't fit
instead of wrapping. Without a terminal, or where the width isn't known,
nothing is wrapped or cut.

## The source

`orchard install [SOURCE]`, or `--index SOURCE`:

| SOURCE | Is |
| --- | --- |
| a system's name | a system of orchard's list (`distributions.toml`, as the Orchard app lists them; a name it had before, its `formerly`, still finds it): its first channel, or `--channel NAME` (asked where it has several). A system names its channels as it likes; the list says what is behind each, its latest release or its newest build of main, and may give it a title and a description, shown as they are (`edge` and `dev` stand in for each other). The channel names the orchard the device gets |
| an `https://` URL | a release index, or one release's manifest |
| a file | the same, with the files it names read from beside it |
| nothing, in a distribution checkout | the release its last `orchard build` made |

A release index (`kind = "orchard.index"`) pins one release's manifest by
size and SHA-256; a manifest (`kind = "orchard.install"`) pins every file of
the release. Each file is checked before it is used.

## What happens

1. **The device.** Connect it running iPadOS or iOS, unlocked and trusted.
   The run says what it found and in which mode
   ([Finding the device](#finding-the-device)).
2. **The storage.** The system goes into the space after iPadOS.
   `--split [GB]` resizes iPadOS first to make that space: with a number it
   is the system's size, without one it is asked: the storage is shown as a
   bar with a line for each part of it, and the new size is chosen on a
   second bar whose handle the arrow keys move (left gives the system more;
   up and down go ten times as far; a number can be typed; without colours
   the size is typed). `--no-split` installs into
   the existing split. With a terminal and neither, the run offers both to
   choose from. How much the system needs is its release's: at least its
   `minimum_bytes` plus a 512 MiB boot partition (10 GB in all for a release
   that states none), and below its `recommended_bytes` the run asks
   "This is less than the recommended N GB … Install anyway? (y/N)" before
   it goes on (`--yes` answers it; without a terminal it goes on). Resizing runs a helper in
   iPadOS ([The helper that resizes](#the-helper-that-resizes)).
   On iPadOS 12 to 14 a system snapshot (iPadOS's update snapshot, or
   checkra1n's orig-fs) can keep APFS from shrinking far below its size
   although iPadOS uses much less. The run shows what iPadOS uses and what
   the snapshot holds, and asks before the size whether to remove it,
   whatever the room (it can't be undone; apps and data stay). Where iPadOS
   runs from the snapshot, it asks whether to restart and remove it: the
   snapshot is renamed, the device restarts without it, the round into DFU
   mode and the start follow, and the run removes it without asking again.
   `--remove-snapshot` or `--yes` answer the question for scripts.
3. **DFU mode.** To start the install system, the device goes into DFU
   mode: put it there with its buttons, or press Enter and orchard restarts
   it into recovery mode and guides it from there ([DFU mode](#dfu-mode)).
4. **Erasing.** The system that is replaced is erased, and no other. A
   resize erases every partition after iPadOS. What goes is listed, and the
   run goes on after a typed `erase`, or with `--yes`.
5. **The account.** The user's password (8 characters or more) and the lock
   screen PIN (6 digits) are asked twice each, or read from
   `--password-file FILE` and `--pin-file FILE` (`-`: the next line of
   stdin, password first). `--ssh` lets this computer sign in over SSH with
   its keys, and remembers the user for `orchard shell`
   ([remote.md](remote.md)); `--no-ssh` doesn't and doesn't ask. A system
   that has no account for the installer to set (its release says
   `account = false`: Android asks its owner on the device) is asked none of
   this. Where the system's way in is USB debugging (`access = "adb"`),
   `--usb-debugging` allows that from this computer, with its adb key
   (`~/.android/adbkey`, made if adb hasn't yet); `--ssh` means the same
   there, and `--no-ssh` doesn't allow it and doesn't ask. For a system
   whose way in is SSH, `--usb-debugging` is refused with the way it has.
6. **Writing.** The system is written and finished on the device, which then
   starts it. A system that brings its own kernel (`base = "none"`) is
   installed and not started: the device restarts, and `orchard launch`
   starts the system. It can't be installed into a disk file (`--disk`).
   A release with any of these keys (`boards`, `base = "none"`,
   `account = false`, `access`) says `schema = 3`; one that says them under
   schema 2 is refused.

A storage that is not split, with no `--split`, ends the run with exit
status 5 and says so.

## Erasing iPadOS

Where a device starts by the ibss route, its own system can be erased for
the new one, at a terminal: "Erase iPadOS" at the storage, also when there is
no room beside it. Every 64-bit device the installer starts that way offers
it; the 32-bit boards don't. `--yes` never answers it.

- iPadOS, your apps and your data go, and every other partition. Back up
  first. To get iPadOS back, restore the device with Finder or Apple Devices.
- After a restart the device comes up in recovery mode; `orchard launch`
  starts the system from there.
- Touch ID on an A8 to A10 device with a home button needs that device's own
  calibration (`FSCl.bin`). Save it first: only restoring iPadOS brings it
  back (orchard's `docs/remove-ios.md`).

## Into a disk file

`--disk [FILE]` installs the system into a disk file on this computer
instead of the device's storage: the device and iPadOS stay as they are.
The run is the same until the install system is up; then the file is
named, made and served to the device over the USB cable, and the install
system installs onto it as onto its own storage. The device then restarts
into iPadOS.

- Without `FILE` (`orchard install omarchy-a --disk`) the file is
  `<distribution>-<board>.img`, such as `omarchy-a-j71b.img`, in Orchard's
  disks folder: `~/Library/Application Support/Orchard/disks` on macOS,
  `~/.local/share/orchard/disks` on Linux. It holds the user's data, so it
  is not in the cache.
- A file of that name already there is never overwritten without asking:
  the run asks whether to make another one beside it (`-2`, `-3` …, the
  default) or replace it, which erases it and asks again. `--another` and
  `--replace` answer without a terminal.
- A new file is 32 GB (`ORCHARD_DISK_GB` changes it) and sparse: it takes
  only the space written. It is a whole disk with a GPT, laid out as an
  install on the device; its boot partition says which device and system
  it was made for (`orchard/disk.json`).

`--disk` takes the place of `--split` and `--no-split`. At a terminal the
storage question offers the same as "A disk file on this computer", with
Orchard's own name for the file.

## Without a terminal

Nothing is asked. What no option answers ends the run with exit status 5 and
names the option: `--yes`, `--password-file`, `--pin-file`, `--split GB`,
`--replace` or `--another` (with `--disk`),
`--apple-id` with `--apple-password-file`. Apple's sign-in code can only be
typed, so a first sign-in with the Dopamine or Amethyst helper needs a terminal.
Resizing and SSH are off unless their options are given, and a system
snapshot stays unless `--remove-snapshot` or `--yes` is given.

```sh
orchard --json install NAME --yes --no-ssh \
    --password-file pw --pin-file pin --wait 600
```

## Finding the device

- **Nothing is connected**: the run asks for the device and waits.
- **Running iPadOS or iOS**: the run goes on from there.
- **In recovery or DFU mode**: the run goes on too. The device can't say
  which iPadOS it has then, so with `--split` the run asks whether it is 15
  or later, or 12 to 14; `--ios VERSION` answers that.
- **In pwned DFU mode**: the install comes next. With `--split` the run asks
  for a normal restart first, since resizing needs iPadOS.
- **Waiting in m1n1's proxy** (where a start ended): the run restarts it
  into its own system and goes on from there.
- **Running the installed system**: the run restarts it into its own system
  first (`sudo systemctl reboot` over SSH, as the user the install let this
  computer sign in as; at a terminal sudo may ask that user's password) and
  goes on from there. Where that fails it ends with the reason.
- **In another loader** (Pongo): the run says how to restart it normally
  and goes on once it runs iPadOS.
- **A device that needs a board of its own to start** (iPhone XR and the
  other A12 devices): the run says so, and later waits for the
  device in pwned DFU mode, which you bring it into with that board.
- **More than one iPhone or iPad is connected**: at a terminal the run asks
  once which one ("Device"), with what each runs. It says "Reading the
  connected devices" until each has said which one it is, for six seconds
  at most; one that stays silent (locked, not trusted) is listed greyed.
  The other devices can stay plugged in: only a start that takes the first
  device it finds (palera1n, checkra1n as the start, the ramdisk through
  Pongo) asks for them to be unplugged, at that moment and by name. A
  device plugged in later never takes the run from the one it is for.
  Without a terminal nothing goes on until only one is connected.
  `--ecid` or `--location` names the one a run is for, and
  `--device BOARD` the attached device of that board (`orchard install
  --disk --device tank`: the Fire TV Stick, whatever else is connected);
  then no other is found or started
  ([devices.md](devices.md#one-device-for-install-and-launch)).
  `--demo=devices` plays two devices.
- **Another orchard works on the device**: it is shown as in use, and the
  run goes on when that has finished ([devices.md](devices.md#session)).
- `--wait SECONDS` ends the run with exit status 3 when no device shows up
  in that time; 0, the default, waits for ever.

## The helper that resizes

`--access ROUTE` names how iPadOS is entered for the resize; without it the
first route that fits the device and its version is taken. Naming a route also
answers "Next, make room": the run goes to the split screen without asking
whether to split. `--dopamine`,
`--amethyst` and `--ramdisk` are short forms, as `orchard resize` has them.
palera1n and checkra1n are boot routes too, so they have no short form here:
`--access palera1n` or `--boot palera1n` says which is meant.

| Route | Is |
| --- | --- |
| `palera1n` | the device goes through DFU mode, and palera1n starts iPadOS with the helper (iPadOS 15 and later) |
| `checkra1n` | the same with checkra1n (iOS 12 to 14) |
| `dopamine` | a helper app is signed with your Apple ID and installed while iPadOS runs; no DFU mode for this step |
| `amethyst` | the same in the Amethyst app, for iOS 12.0 to 13.7 (where the data puts it); the device restarts once on the way |
| `ramdisk` | the device goes through DFU mode into Apple's own restore system, and iOS is resized from there without starting it and without a jailbreak. The first choice on A7 to A10X with iOS 12 and later ([resize.md](resize.md)) |

With `dopamine` and `amethyst` the run asks for the Apple ID and its password
(`--apple-id ID`, `--apple-password-file FILE`), then for the code Apple
sends to your devices, where Apple asks for one. They go only to Apple. A
sign-in that Xcode or an earlier run left on this computer is used without
asking. The run then lists the steps on the device (Developer Mode,
trusting the Apple ID, opening the app) and goes on when the app answers;
`r` installs the app again.

The helper, its iPad app and the helper app are Orchard's iPad companion. It
is not part of Orchard itself: the first resize downloads the one this
Orchard was built and tested with (a few MB), checks it against the checksum
Orchard carries and keeps it in Orchard's cache. A build of your own takes the
companion built in its checkout (`companion/build.sh`; `orchard app --companion DIR` takes another).

`amethyst` always signs with xtool: Xcode builds nothing for iOS 12 and 13,
so an Xcode sign-in is not used, and a computer xtool has no build for
can't take this route (the run says so). iOS 12 and 13 have no Developer
Mode: the steps are trusting the Apple ID and opening the app. The first
time, the device restarts once: open Orchard again when it is back
and tap Continue again.

A device that is **jailbroken already** can resize with its own jailbreak
instead: install Resize APFS from its package manager, make room there
([resize.md](resize.md#already-jailbroken)), then install with `--no-split`
(Skip at "make room" in the installer app).

## DFU mode

- **Nothing restarts the device into recovery mode by itself**: not the
  command, not `--split`, not a start that failed, not the device showing
  up in iOS again. Its DFU steps show, and the run waits for DFU mode
  reached by hand, or for Enter, which restarts it into recovery mode.
  `--yes` presses Enter once per round (not again after the restart didn't
  go through).
- **In a terminal**: after Enter, a guided run takes it from recovery mode
  into DFU mode. Enter starts it; the lit step counts
  down while you hold the buttons, and orchard restarts the device at the
  right moment. Esc (or q) stops it until that restart has gone out. When
  the device comes back in recovery mode instead, the steps stand again.
  DFU mode reached by hand counts as before; t shows tips.
- **Left in recovery mode**: `orchard recovery auto-boot on` switches
  auto-boot back on, saves it and restarts the device into iOS
  ([low-level.md](low-level.md#recovery)).
- **Without a terminal** (stdin or stderr is piped or redirected): nobody
  can press Enter, so the DFU steps show, and the run waits for DFU mode
  reached by hand (with `--yes`, the restart into recovery mode goes out
  and it waits there for DFU mode by hand). With `--json` the `recovery` events are written either
  way ([reference.md](reference.md#install-and-launch)).
- **A start that fails** asks for DFU mode again (by hand, or Enter) and
  tries again.
- `--wait SECONDS` also limits this wait.

## Which devices

A board the orchard data marks supported. A board it does
not know, or one it marks otherwise, is refused with exit status 4 before
anything is started on it. The release must cover the board: for a 32-bit
board (iPad mini, iPad 2) it needs a 32-bit root. An index with two roots
names it as `[releases.armv7]` beside the 64-bit one; an index of one
release names it as `[release]`, which a 32-bit board takes only when its
manifest is a 32-bit one (`architecture = "armv7"`, or platforms for 32-bit
boards).

### The 32-bit boards

The 32-bit boards (A5 to A6X) install and start the same way as every other
board; only the way in differs. The device has to be in DFU mode from a
Raspberry Pi Pico (checkm8), or in kDFU from its jailbroken iOS, before
`install` or `launch` runs, as for [`run`](run.md#the-32-bit-boards):
nothing of ours enters their boot ROM, and no helper runs in their iOS.

- The install system starts behind m1n1's 32-bit build by the `ibss`
  route.
- The disk is iOS's, partitioned with LwVM. The system goes into free
  space of at least its release's minimum (10 GB less the boot partition
  where it states none), or replaces a Linux partition; nothing of iOS is
  resized or touched, so the free space has to be there already.
- The install adds two entries to the partition header: a boot partition
  of 512 MiB, which m1n1 starts the system from, and the root. The boot
  partition goes into the smallest other free run that holds it, so that
  the root keeps the whole chosen free space (on an iPhone 5, the piece of
  Data's released tail that lies apart from the rest), else into the first
  chunks of the chosen free space. The install
  system writes the new header only if it adds exactly these over free
  space and changes nothing else.
- A Linux partition that already holds all of Linux's space is split
  instead: the boot partition takes its last chunks where they lie in one
  piece, else the last run of its chunks that does (m1n1 reads a boot
  partition only in one piece), and the root keeps the rest. The partition
  may lie in several pieces on the flash, as iOS 8 and 9 make one: the
  device's kernel shows it on its second disk, `applesftlNlwvm`, and the
  install system writes the root there; its kernel needs the NAND writer
  (OrchardLinux/linux#333).
- `launch` then starts m1n1 by the same route, which boots the boot
  partition's default entry, as on every other board.
- A board whose firmware recipe takes files from iOS's kernel or root file
  system cannot have its firmware made yet: their IMG3 kernel and encrypted
  disk image are not read yet (TODO.md), and the install stops there.

### kDFU from the device's own iOS

A board whose data enters it by kDFU (`[boot] entries = ["kdfu"]`, such as
the iPhone 5) is taken there from its own jailbroken iOS: connect it running
iOS, unlocked, with OpenSSH installed. The run signs in over the cable as
root (port 22 through usbmuxd, with the system's `ssh`), copies kloader and
the board's patched iBSS (the `ibss.raw` that `fw build` makes) to `/tmp`,
and starts kloader. kloader schedules RTC wakes first (12 s to 7 min ahead;
the phone stays dark after its sleep until one comes) and then starts the
iBSS. The phone leaves iOS within seconds and shows up in kDFU 12 to 100 s
later; the run waits up to 10 minutes, then goes on as from pwned DFU mode.
The same holds for `launch`.

- Right after iOS starts, the phone is on USB before the jailbreak has
  started its SSH server: the run says "Waiting for iOS's SSH server" and
  waits up to 90 s for it. Only then does it end the try with the advice to
  install OpenSSH from Cydia.
- The sign-in tries a key first: `--ios-key FILE` (or `ORCHARD_IOS_KEY`),
  Orchard's key for this computer, and ssh's own. Then iOS's root password:
  `--ios-password-file FILE` (or `-` for the next line of stdin, after the
  account's), `--ios-password PASSWORD`, else `alpine`, iOS's default. Only
  when iOS turns that down is the password asked; without a terminal the
  run then ends with exit status 5.
- Orchard carries the kloader copied to the device: Orchard's reproducible
  build of winocm's and xerub's kloader (GPL-2.0-or-later) with the wake
  patch. `--kloader FILE` or `ORCHARD_KLOADER` (the file, or the folder
  `ios-kloader/build.sh` built it into) overrides the embedded build for
  development.
- In a terminal the run asks "How to start it" first: kDFU as above, or DFU
  mode, where your board (a Raspberry Pi Pico with checkm8) opens the phone
  and the run waits for it. `--no-kloader` answers DFU mode; `--yes` and
  scripts take kDFU.
- Where iOS still holds the whole disk, `--split` is the consent to shrink
  iOS's Data to 3 GiB first: over the same sign-in, `--ios-resize FILE` (or
  `ORCHARD_IOS_RESIZE`), the `resize-hfs-n42` helper, shrinks the filesystem
  and checks it, and only then does the install system release Data's tail.
  A Data that is shrunk already is checked again the same way; without the
  helper such a disk is refused.
- When it comes back in iOS instead, or not at all, the run says why; in a
  terminal `r` tries again with the device in iOS.

## How the device is entered

A **boot route** takes the device from DFU mode to the install system. Which
routes a device has follows from its chip, by `routes.toml` in the board
data; the first that fits is taken: `ibss` wherever it works (A5 to A13,
where the board data has the board's iBoot firmware), with palera1n and
checkra1n as alternatives. A route the data marks `named = true`,
for the whole route or for a chip's fit, is taken there only when asked
for (`--boot ROUTE` or its short form, such as `--palera1n`).

| Route | Is |
| --- | --- |
| `ibss` | gaster enters the boot ROM, and Apple's own iBSS (and iBEC, where the chip loads one), patched, takes the install system. The firmware is fetched from Apple, and its keys are read from the device the first time |
| `palera1n` | palera1n runs the boot ROM exploit and starts Pongo, which takes the install system |
| `checkra1n` | the same with checkra1n |

`--boot ROUTE` names one, else `ORCHARD_BOOT`
([reference.md](reference.md#environment)). `--ibss` is short for
`--boot ibss`. A route that does not work on the device's chip ends the run
and says which do. palera1n and checkra1n are pinned by size and SHA-256 and
kept in the cache, as is gaster.

Resizing iPadOS has its own route, whatever the boot route
([The helper that resizes](#the-helper-that-resizes)).

`--palera1n-version 3` (the 3.0 beta, the default) or `2.4` names the
palera1n that runs, else `ORCHARD_PALERA1N_BETA`. `launch` takes it too.

### When the device doesn't come back

On some Linux computers the device drops off USB after the exploit and
stays away. orchard then switches its USB port off and on again, 10 seconds
after it dropped. `--port-reset SECONDS` sets that wait (up to 15), and 0
turns the reset off; else `ORCHARD_PORT_RESET_SECONDS`. `launch` takes it
too.

### When the exploit never gets in

On some Linux computers palera1n and checkra1n keep trying the boot ROM
exploit without ever getting in while the computer is idle, and get in
within seconds while it is under load. `--busy-cpu` (or `ORCHARD_BUSY_CPU=1`,
which the installer and launcher windows read too) makes that load: the
exploit tool runs on one CPU core of its own and every other core is kept
busy until the tool has ended (palera1n and checkra1n: when PongoOS is up;
gaster, which gets the same: when it is in the boot ROM). The fans may spin
up for that time. `install`, `launch` and `run` take it.

`--m1n1 FILE` starts a local m1n1 instead of the published one: the plain
build for palera1n and checkra1n, the Mach-O build for ibss. `launch` takes
it too.

Board data from before `routes.toml` has the one route there was then,
palera1n; to name another, use newer data (`--data DIR`).

### On an Apple silicon Mac

If the device never reaches PongoOS while it is plugged straight into a
USB-C port of an Apple silicon Mac, connect it through a USB 2.0 hub, such
as a USB-C dock, and start again. Seen on a MacBook Pro (M1 Pro) with an
iPad 6 (Wi-Fi) on iPadOS 17.7.11: plugged in directly, it never got into
DFU mode; with the same cable through a dock whose ports sit behind a
USB 2.0 hub (1a40:0801), palera1n reached PongoOS on the first try.

## Which Orchard

```sh
orchard install NAME [--orchard dev|latest|v0.3.25]
```

decides which build of orchard the device gets: its kernel, modules, device
trees, initrd, install tools, board data, Pongo and m1n1, all from that one
build. The distribution's release gives only the root. Without it, the
system's channel decides (orchard's list names each channel's orchard; dev
where it says nothing).

- **dev** (the default): orchard's newest dev build, every change merged
  into the mains of orchard, linux and m1n1. The device installs
  `linux-orchard-dev-PLATFORM` and keeps following the dev builds with its
  updates.
- **latest**: orchard's newest release. The device installs
  `linux-orchard-PLATFORM` and follows the releases.
- **v0.3.25**: that release, with its kernel package, which the package
  repository keeps for every release. The device then follows the releases.

Without `--orchard`, `ORCHARD_VERSION` decides, else dev. Nobody is asked:
the system's channel decides which Orchard goes with it, and the flag is
for development.

## A kernel of your own

```sh
orchard install NAME --kernel DIR [--device BOARD]
```

installs the published release with the kernel built from the kernel tree
DIR: the release's root image as it is, and in place of its platform layer
(kernel, modules, device trees, initrd) one made here.

- **Which board**: `--device BOARD`, else the device attached in DFU mode.
  The kernel is built for that board's platform, so with neither the run
  ends and asks for one. A device of another platform that then shows up is
  refused.
- **The build** comes first and is [`build`](build.md#the-kernel)'s: the
  same cache, the same recipes (`--data DIR`, else orchard's newest dev build), the
  tree built as it is, inside itself. What the recipes print goes to
  stderr. The layer is then made by the recipe a release's layers come from
  and kept in the cache (`work/platform-layer/`).
- **The install** goes on as any other. The layer is checked by size and
  SHA-256 like a download, the install system starts with its kernel, and
  its files go into the system as they are: no published kernel package
  wraps a layer built here, so the system's package manager does not own or
  update this kernel.

A board that no release covers yet can be installed on this way: `--data
DIR` with board data that describes it, `--kernel DIR` with a kernel that
has its device tree, and `--m1n1 FILE` where the published m1n1 does not
start it. The layer covers every board the data lists for the platform.

## Install tools from an orchard checkout

```sh
ORCHARD_DATA=~/orchard orchard install NAME --kernel DIR [--device BOARD]
orchard install NAME --data ~/orchard --install-tools checkout [--device BOARD]
```

The install system's tools (its boot hook `run`, the USB receiver
`orchard-install-usb`, `install_device.py` and the rest of
`install-tools.tar.gz`, or `install-tools-armv7.tar.gz` for a 32-bit
board) come from the chosen Orchard's published build. To install a change
to them before orchard publishes it, `--install-tools checkout` makes them
here from the orchard checkout that `--data` or `ORCHARD_DATA` names:

- **The same recipe as orchard's CI**: the checkout's own
  `producers/platforms_index.py` packs the static tools that `build` uses
  for the board's architecture (built from the checkout's recipe where they
  differ from the dev build's) with the checkout's `boot/initramfs/install`.
  The archive is reproducible and kept under its SHA-256
  (`work/install-tools/ARCH/SHA256/`) in the cache.
- **Which board**: `--device BOARD`, else the device attached in DFU mode,
  as for `--kernel`.
- **The default**: with `--kernel DIR` and data that is an orchard git
  checkout, the tools come from that checkout too, so the install system
  and the layer built from its recipes fit each other. `--install-tools
  published` keeps the published ones.
- **No fallback**: data that is not an orchard git checkout, or a recipe
  that fails, ends the run; the published tools are never taken instead.
- **Said either way**: the run names the install tools it uses, the
  checkout with its commit (and whether it has uncommitted changes) and the
  archive's SHA-256, or the build they are published with (on a terminal
  its name, such as `Orchard dev-20261216.0416`; otherwise its URL). With
  `--json` this is the event `install_tools`, with the URL.

`orchard launch --disk` still takes the published install tools.

## What it uses

- The release's root image and logo.
- From the chosen Orchard ([Which Orchard](#which-orchard)): the platform
  layer, the install tools, Pongo, m1n1 and the board data (or `--data
  DIR`). With `--kernel DIR` the platform layer is built here
  ([A kernel of your own](#a-kernel-of-your-own)), and with
  `--install-tools checkout` the install tools
  ([Install tools from an orchard checkout](#install-tools-from-an-orchard-checkout)).
- That Orchard's kernel package for the release's pacman or apk, from
  OrchardLinux/packages.
- The board's peripheral firmware, built from Apple's firmware by its recipe
  ([data-and-firmware.md](data-and-firmware.md)).
- The phone's own firmware files where the board's recipe lists them (the
  iPhone SE's modem files): copied from iOS over the cable before the disk
  changes ([data-and-firmware.md](data-and-firmware.md#fw)).

The run's log is `--log FILE`, else `logs/DATE-TIME-cli-BOARD.log` in the cache (the board's name
is added once the device is known)
([reference.md](reference.md#the-run-log)).

## Ctrl-C

At a question it ends the run at once. While the storage is split or the
system is written the first press only warns. Otherwise it ends the run; a
device still running the resize helper is restarted first. Exit status 8.

On the ramdisk route, while the storage is resized, the first press says so
and a second one within 5 seconds ends the run; after that a press is a
first one again. The second press cancels the resize: APFS puts iPadOS back
at the size it had, and the device restarts. A lost cable or a closed
terminal doesn't stop the resize.

Events and exit statuses: [reference.md](reference.md#install-and-launch).
