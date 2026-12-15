# The ramdisk route (experimental)

Shrinks iOS without starting it: Apple's restore ramdisk of the installed
iOS is started from DFU mode with a program of ours in it, which answers
the installer's split requests there. Nothing is restored or updated.

Taken only when named. Not released; expect it to fail in new ways.

## Where it stands

| Chips | Start | State |
| --- | --- | --- |
| A10, A10X | through Pongo | The parts ran by hand on an iPad 6 (iPadOS 17.7.11), with a shrink. This code as a whole has not run on a device. |
| A7 to A9 | patched iBSS and iBEC | Never run. Two things are open: the two-stage start with a ramdisk, and whether the Secure Enclave unlocks the data volume after a start from DFU mode. |
| A11 and later | | Not offered: the Secure Enclave refuses. |

Only iOS 16 and later: older restore ramdisks are HFS+, which the tool
can't put the program into yet. It says so before the device is touched.

## What it writes

The split shrinks the APFS container and writes the partition table (GPT),
removing the Linux partitions after iOS, as the companion's split does.
The GPT write has run on disk images only. **Back up the device first**: if
it goes wrong, iOS may need a restore.

A failure before the split writes nothing; the device restarts into iOS, or
needs a forced restart by its buttons.

## Running it

On a Mac with Xcode (the iOS SDK) and `ldid`:

```
cargo build -p orchard-cli
ramdisk/build.sh
```

Connect the device running iOS and unlocked: the tool reads its iOS build
there, to fetch that version's restore ramdisk and kernel from Apple. Then:

```
target/debug/orchard install --access ramdisk --ramdisk-files ramdisk/out
```

or, for the split alone (asks for the GB for Linux, then restarts into iOS):

```
target/debug/orchard resize --ramdisk --ramdisk-files ramdisk/out
```

A10 and A10X also need orchard's Pongo with the ramdisk switch (not merged
yet): `--pongo FILE`, and its kernel patcher as `kpf.bin` in the folder.

## What to send back

The tool's output, and its logs: `~/Library/Caches/orchard/logs/`, the
newest run log and `companion-<udid>.log` (the ramdisk program's own log).
A serial console's log, where there is one, says the most.
