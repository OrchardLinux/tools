# The ramdisk route

Makes iOS smaller or larger without starting it: Apple's newest restore
ramdisk for the device is started from DFU mode with a program of ours in it, which answers
the installer's split requests there. Nothing is restored or updated.

The route taken when none is named on A7 to A10X with iOS 12 or later
(orchard's `routes.toml`); on the A11 only when named.

## Where it stands

| Chips | Start | State |
| --- | --- | --- |
| A10, A10X | through Pongo | The parts ran by hand on an iPad 6 (iPadOS 17.7.11), with a shrink. This code as a whole has not run on a device. |
| A7 | patched iBSS and iBEC | An iPad Air (iPad4,1) with iOS 12.5.5 was started this way and made larger by `orchard resize`; the shrinks on it, one with its system snapshot removed, ran through Pongo (checkra1n). The A7's manifest names no trust cache: it goes with the A8's, and the iBEC is patched to take a second manifest; without that the kernel gets the installed system's trust cache and panics at launchd (#393). The patch fits the iBEC of every A7 model (iOS 12.5.8). |
| A8, A9 | patched iBSS and iBEC | Run with `orchard resize --ramdisk`, iOS starting again after the resize: iPhone 6s (A9; smaller, and larger again up to the whole disk), iPad Air 2 (A8X), and an iPhone 6 Plus (A8) on iOS 12 with snapshot removal. |
| A11 | through Pongo | An iPhone 8 (iOS 16.7.16) was resized, with no passcode ever set since its restore. With one set once and removed, the data volume stays locked and iOS comes back unchanged. `orchard resize --ramdisk` asks first. Never started by the patched iBSS: that way one iPhone 8 lost its iOS. |
| A5 to A6X (32-bit) | patched iBSS and iBEC from pwned DFU mode (checkm8 from a Pico) | HFS+ on LwVM, iOS up to 10.2.1: the program in `arm32/` takes the place of `restored_external` in Apple's 8.4.1 restore ramdisk. An iPhone 4s (iOS 9.3.6, passcode set) was made smaller with its files moved (4 GB, 108 s, iOS and its data intact) and made larger again to the whole disk by `orchard resize --ramdisk` (25 s). The other boards have their restore system in the board data (keys checked by decrypting each file) and have not been run; the Apple TV 3 of 2013 (AppleTV3,2) has no published keys and is not offered. No cancel of a running shrink. Not from kDFU or a running iOS yet. A6 and A6X on iOS 10.3 and later (APFS): not offered. |
| A12 and later | | Not offered. |

## What it writes

The split shrinks the APFS container and writes the partition table (GPT),
removing the partitions after iOS, whatever the size. What Apple keeps at the
end of an Apple TV's disk stays. **Back up the device first**: if
it goes wrong, iOS may need a restore.

A failure before the split writes nothing; the device restarts into iOS, or
needs a forced restart by its buttons.

The shrink is one call to Apple's resize. While it runs, the program asks
APFS how far it is (a percent, `APFSContainerGetResizeProgress`; where APFS
gives none, the disk's own checkpoints say it) and the installer shows
that. Nothing waits between steps, because there are none. `cancel` asks
APFS to give the shrink up; APFS then puts the container back as it was.

To grow, the order is the other way round: the GPT with the larger partition
is written first, the kernel reads it again, the program checks the size the
kernel now gives the partition, and APFS then takes the space. Where the
kernel still gives the old size, it stops there: iOS keeps its size, and the
next run goes on. An iPhone 6s went from 27 to 32 GB in 10 seconds.

## The system snapshot (iOS 12 to 14)

A restore leaves a snapshot of the system volume
(`com.apple.os.update-<hash>`). APFS shrinks past no block a snapshot owns,
and the restore's first metadata lies at the container's end: the minimum
APFS reports is then nearly the whole container (126.3 of 128 GB on an
iPhone 6 Plus with iOS 12.5.8, tools#399). The program reports the snapshot
in the layout (`systemSnapshot`, as the companion does) and takes
`remove_snapshot` as the companion does: it mounts the system volume for
writing, deletes the snapshot, keeps the volume mounted until the disk no
longer counts it (the delete only sets it aside; APFS lets its blocks go
in the background, and only while the volume is mounted), and answers the
storage with APFS's new minimum. Run on that iPhone 6 Plus by hand; the
request as a whole, iOS 13 and 14, and iPads have not run on a device.
From iOS 15 on iOS starts from its sealed snapshot alone: nothing is
reported there.

`snapshots` and `snapshot_delete` are the two steps alone, for the shell
(`orchard ramdisk-shell request '{"snapshots":{"path":"/mnt1"}}'`).

## Running it

The route's two programs are published with each release and fetched when
the route runs, so a released `orchard` needs nothing else:

```
orchard install --access ramdisk
```

or, for the split alone (asks for the size of iOS, then restarts into it):

```
orchard resize --ramdisk
```

The device may run iOS or be in DFU mode already: the newest restore ramdisk
and kernel for the model are fetched from Apple either way.

From a checkout, on a Mac with Xcode (the iOS SDK) and `ldid`:

```
cargo build -p orchard-cli
ramdisk/build.sh
target/debug/orchard install --access ramdisk
```

## What to send back

The tool's output, and its logs: `~/Library/Caches/orchard/logs/`, the
newest run log and `companion-<board>-<udid>.log` (the ramdisk program's own log).
A serial console's log, where there is one, says the most.

## Which iOS is installed

The resize always runs from the model's newest restore ramdisk, whatever iOS
is installed and whatever mode the device was in. Once it runs, it is asked
which iOS is installed: `{"installed": {}}` mounts the system volume
read-only, reads `System/Library/CoreServices/SystemVersion.plist` (Preboot's
copy as a fallback) and unmounts it again. It needs no key, so neither the
Secure Enclave nor the data volume is touched. Another version only gets a
hint, with the command that starts that version's own ramdisk should this one
fail: `ORCHARD_RAMDISK_VERSION=15.3.1 orchard resize`. Run on an iPhone 6s:
iOS 15.3.1 from the ramdisk of 15.8.8 (2026-12-27).

## Ramdisks that take no files

Apple's ramdisk of iOS 12 has no `mount_tmpfs`, and its kernel refuses to
make the root writable (`mount -u -w /`: "Operation not permitted", iPhone 6
Plus, iOS 12.5.8, 2026-12-18). So in an HFS+ ramdisk (iOS 12 to 15), which
has free blocks, the computer puts the whole program in place of
`PurpleReverseProxy`, not the starter: its hello says `"split": true`, and
nothing is put beside it. Where no folder takes files, the program keeps its
log and a split's state in POSIX shared memory by the files' names. A test
build on the Mac does the same with `ORCHARD_TEST_NO_FOLDER=1`.

## One sector at a time

The program reads and writes the storage (`/dev/rdiskN`) one sector per
call, through a buffer that starts on a page. A longer request is split by
the kernel's block layer, which issues the second piece from where the first
completes; the A8's storage driver (AppleStorageProcessor, iPhone 6 Plus,
iOS 12.5.8) panics there: "ASP - Command issue is illegal in workloop
context". The panic's backtrace: the request's completion, IOStorageFamily's
next piece, `IONANDBlockDevice::doAsyncReadWrite`, `ASPStorage::ExecuteCommand`.
