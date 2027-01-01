# resize

```sh
orchard resize
```

changes the size of iOS or iPadOS on the connected iPad or iPhone: smaller, to
make room after it, or larger again. In a terminal it asks for everything it
needs, one question at a time: the device where several are connected, the
access method where several fit, and the size.

On A7 to A10X devices with iOS 12 or later the recommended method is the
[ramdisk](#without-starting-ios-ramdisk): the computer does the resize
from Apple's restore system, and no app is put on the device.

By the other routes it gets **Resize APFS** onto the device and running.
Resize APFS is the app that shrinks iPadOS and grows it back; it shows the
storage and asks before it changes anything. The person does the rest in the
app, on the device. Nothing is installed for good: the app is gone after the
next restart.

1. The newest release of
   [OrchardLinux/resize-apfs](https://github.com/OrchardLinux/resize-apfs)
   is fetched and checked against the checksum it is published with, once
   per release.
2. The device is taken from DFU mode into iPadOS with the app in it.
3. Unlock the device: Resize APFS appears on the Home Screen within a
   minute.

As with any change to a device's storage, back up anything on it you want
to keep.

## The access route

An **access route** is the way an app of ours gets to run inside iPadOS
with access to the storage. Which routes a device has follows from its chip
and the iOS version it runs, by `routes.toml` in the board data.

| Route | Is | Works on |
| --- | --- | --- |
| `palera1n` | palera1n starts iPadOS from DFU mode with the app in the place of its own loader app | A8 to A11, iOS 15 or later |
| `checkra1n` | checkra1n starts iOS and the app is copied in over the cable | A7 to A11, iOS 12 to 14 |
| `dopamine` | the app is installed and gets access by itself, without DFU mode | A8 to A13 and later, by iOS version |
| `amethyst` | the same without DFU mode, for iOS 12 and 13 | every device, iOS 12.0 to 13.7 |

`--access ROUTE` names one; `--palera1n`, `--checkra1n`, `--dopamine`,
`--amethyst` and `--ramdisk` are its short forms. With none named, the
command looks at the connected device (running iOS, or in DFU or recovery
mode) and offers the routes that fit it, the installer's own choice first;
Enter takes that one, and without a terminal it is taken without asking.
That choice is the [ramdisk route](#without-starting-ios-ramdisk) on A7 to
A10X with iOS 12 or later, Dopamine on the A11 where it takes the iOS
version, and otherwise the first route of the table that fits.

A device that is **jailbroken already** needs none of them, and no computer:
its package manager installs Resize APFS ([Already jailbroken](#already-jailbroken)).

### checkra1n

On iOS 12 to 14 nothing can be put into the start itself, so the app is
copied onto the device once iOS runs, and taken off again at the end:

1. checkra1n starts iOS from DFU mode. Unlock the device.
2. The app and its helper are copied over the cable, and the app appears on
   the Home Screen.
3. Resize in the app. When you are done, type `done` in the terminal: the
   helper is stopped and the app removed. While a resize still runs,
   nothing is stopped; you are asked again.

The run needs a terminal and stays connected until then. A session that
ended before its cleanup is undone at the start of the next one. It uses
the computer's own `ssh` program.

This route runs checkra1n 0.12.4, its last full release: its start brings
checkra1n's loader and SSH server into iOS, which the copy goes through.
(The 0.1337.3 preview that starts PongoOS for the launcher boots iOS
without them.) Its macOS build is an Intel program, so an Apple silicon Mac
needs Rosetta (`softwareupdate --install-rosetta --agree-to-license`). Its
release notes say A7 devices do not work with its Linux build.

DFU mode does not tell the iOS version, so a device on iOS 14 or older is
only refused by palera1n itself.

### dopamine

Without DFU mode. The app is installed on the device and stays there; it
gets storage access by itself when it is opened.

1. Connect the device, unlock it and trust the computer.
2. `orchard resize --dopamine` puts Resize APFS into the pinned official
   Dopamine app, signs it with your Apple ID and installs it. On Linux, and
   on a Mac whose Xcode has no account, xtool signs: it asks for the Apple
   ID, its password and the two-factor code in the terminal the first time
   (they go to Apple only) and keeps the session. On a Mac whose Xcode is
   signed in, that account signs, with nothing to sign in to; `--team ID`
   names one of several teams, and `--xtool` takes xtool all the same.
3. Turn on Developer Mode: Settings > Privacy & Security > Developer Mode.
   It appears only now that the app is installed. The device restarts;
   confirm Turn On.
4. On the device, trust your Apple ID: Settings > General > VPN & Device
   Management.
5. Open Resize APFS and tap Continue. The screen restarts once; unlock the
   device when it comes back.

A free Apple ID signs the app for 7 days; run the command again when it
stops opening. Signing happens on your computer, with your account, for
your device.

A device that was started through DFU never opens this installed copy by
itself: its helper stays idle there.

### amethyst

The dopamine route for iOS 12.0 to 13.7, the iPhone 5s, iPad Air and iPad
mini 2 and 3 included, from any computer.

1. Connect the device, unlock it and trust the computer.
2. `orchard resize --amethyst` puts Resize APFS into the pinned official
   Amethyst app, signs it with your Apple ID through xtool (Xcode builds
   nothing for iOS 12 and 13) and installs it.
3. On the device, trust your Apple ID: Settings > General > Profiles &
   Device Management.
4. Open Resize APFS and tap Continue. The first time, the device restarts
   once: open Resize APFS again when it is back and tap Continue again.
   Then the screen restarts; unlock the device when it comes back.

Before a shrink, Resize APFS offers to remove the `orig-fs` snapshot that
first restart sets aside: iOS can't shrink while it is there. A free Apple
ID signs the app for 7 days; run the command again when it stops opening.

## Already jailbroken

A device with a jailbreak and its package manager (Cydia, Sileo, Zebra) gets
Resize APFS as a package, with that jailbreak's own access: no second
jailbreak, and nothing of the one there is removed. Amethyst, for one,
doesn't run next to another jailbreak.

1. In the package manager, add the source
   `https://github.com/OrchardLinux/packages/releases/download/repo-ios/`
   (OrchardLinux/packages, "iOS").
2. Install Resize APFS, and open it from the Home Screen.

iOS 12 to 14 gets the package that installs into the system
(`iphoneos-arm`: unc0ver, Chimera, Odyssey, checkra1n); iOS 15 and later the
rootless one under `/var/jb` (`iphoneos-arm64`: Dopamine, palera1n). Both
come with each Resize APFS release from 0.6.0 on. To install afterwards,
`orchard install` without resizing (`--no-split`), or Skip at "make room" in
the installer app ([install.md](install.md)).

## Without starting iOS: ramdisk

`orchard resize --ramdisk` (or `--access ramdisk`) puts no app on the device: it starts
Apple's own restore system from DFU mode with a program of ours in it, and
the computer does the resize, as `install --split` does. Nothing is restored
or updated, and no jailbreak is used. For A7 to A11 devices with iOS 12 or
later, and for the [32-bit devices](#32-bit-devices-a5-to-a6x). On A7 to A10X it is the route taken when none is named; on the A11
only when named.

A7 (iPad Air, iPad mini 2 and 3, iPhone 5s): the restore system starts
through the patched iBSS and iBEC, as on A8 and A9. Run on one iPad Air from a
Mac.

A11 (iPhone 8, 8 Plus, X): it works only if no passcode was set since the
phone was last restored, the condition palera1n has there too. A passcode
set right now is refused; whether one was set before can't be read off the
phone, so the command asks, for this route and for `--palera1n` alike. With
one set before, even once and removed again, it fails, and iOS may stop
starting and need a restore, which erases it.

1. Connect the device, in iOS or in DFU mode already. The command fetches
   Apple's newest restore ramdisk and kernel for it, whichever iOS version is
   installed. Once started, the ramdisk reads the installed version; where it
   is another, the command names it, with the line that starts that version's
   own ramdisk instead (`ORCHARD_RAMDISK_VERSION=15.3.1 orchard resize`).
2. Choose how to enter DFU mode: through recovery mode (recommended; the
   command restarts the device into it) or with the buttons only. The steps
   show with a countdown. DFU mode entered at any point of them is taken.
3. The storage shows as it is: iOS, what it uses, its system snapshot, the
   partitions after it and the free space. The arrow keys, a typed number or
   `m` (the smallest) set the size of iOS, and Enter takes it. One more
   question follows before anything is changed, with a way back to the
   storage. The command then resizes iOS and restarts the device into it.

`--size GB` is the space to free after iOS, for a script; `--size 0` gives
iOS the whole disk.

Every resize erases the partitions after iOS, whatever the size. Where there
are some, the last question names them, and the word `erase` is typed to go
on; `--erase-linux` answers that. What Apple keeps at the end of an Apple
TV's disk stays.

To make iOS larger, the partition table is written first and APFS then takes
the space, in seconds.

iOS 12 to 14: a restore leaves a snapshot of the system volume, and iOS
can't shrink past it, even with nearly all of the storage free (an iPhone 6
Plus with 7 of 128 GB used could give up 2 GB). The storage
shows the snapshot, and `s` marks it for removal; `--remove-snapshot` does that
in a script. iOS isn't running, so it goes at once,
without the restart the app routes need. It takes about half a minute, and
it can't be brought back. iOS then starts without it. `orchard install
--ramdisk` offers the same on its split screen.

The resize is one call to Apple's own resize, and the command shows APFS's
progress while it runs. It runs on the device by itself: a lost cable or a
closed terminal doesn't stop it. Run again, the command finds the device
still in Apple's restore system and goes on there: it shows the resize that
is running, or the storage again. Ctrl-C during the resize asks once
more; the second press cancels it: APFS gives the shrink up and puts iOS back
at the size it had, and the device restarts into iOS.
The installer does the same. A computer that didn't start it can only
restart the device into iOS, once no resize runs.

### 32-bit devices (A5 to A6X)

The same command resizes the 32-bit devices, whose storage is HFS+ on
Apple's LwVM partition table instead of APFS: iPhone 4s, 5 and 5c, iPad 2,
3 and 4, iPad mini, iPod touch 5 and the Apple TV 3, on iOS up to 10.2.1.
It starts the restore system of Apple's that orchard's board data names
for the device (iOS 8.4.1 on the iPhone 4s) with a program of ours in place of Apple's restore program; the
kernel's own HFS resize moves the files, and the program writes the
partition table. A passcode may be set.

- **The ramdisk starts from pwned DFU mode.** No tool of ours enters the
  boot ROM of these chips: a Pico with checkm8 does (as for
  `orchard install` there). Found running iOS, the resize asks "How to start
  it": kDFU, which it enters from the device's own jailbroken iOS over SSH,
  as the install does there, or DFU mode, where it waits for your Pico to
  open the device. A device that is not jailbroken takes DFU mode.
  `--no-kloader` answers DFU mode; a script without it takes kDFU. You can
  also open the device with the Pico before the command: it goes on from
  there. The way through kDFU has not been run on a device yet.
- Sizes go in steps of the storage's chunks (32 MB on an iPhone 4s).
- After a run the screen can show a faint picture from before it (seen on
  an iPhone 4s: the clock of the last Lock Screen under the new one).
  Turning the device off and on again cleared it. Why it stays is not
  known.
- A resize that runs can't be cancelled: the kernel finishes it. A lost
  cable or a closed terminal doesn't stop it either.
- **iOS 10.3 and later** (iPhone 5, 5c and iPad 4 only) use APFS on these
  devices. This route doesn't handle that: it isn't offered there.
- **Apple TV (3rd generation, 2013, AppleTV3,2)**: not offered. No keys
  for its firmware are published, so its restore system can't be prepared.
  The 2012 model (AppleTV3,1) is covered.

Run on one iPhone 4s (32 GB, iOS 9.3.6, passcode set): iOS made smaller to
4 GB in 108 seconds with its files moved, iOS starting and its photos and
videos intact afterwards, and made larger again to the whole disk in 25
seconds by `orchard resize --ramdisk --size 0 --erase-linux` from a Mac. The
other devices have not been run on a device: for each, orchard's board data
names Apple's restore system with its keys, each checked by decrypting the
file, and the command is offered where that data is.

## Options

- `--wait SECONDS` waits for the device in DFU mode.
- `--timeout SECONDS` (300) is how long iPadOS may take to start.

`install --split` resizes without the app: the computer shows the storage
and asks ([install.md](install.md)).
