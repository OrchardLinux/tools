# Board data and firmware

## The orchard data

What orchard knows about a device it reads from the orchard data: one
directory per board (`devices/BOARD/`), the chips, the platforms and the
features.

- `--data DIR` or `ORCHARD_DATA` uses a directory as it is: an orchard
  checkout, or anything with `devices/` in it.
- Without it, the copy of orchard's main branch in the cache
  (`data/current`), at once. Beside it the command asks whether main changed
  and fetches it when it did, for the next command. Only the very first
  command waits for the download.

`install` and `launch` differ: without `--data` they use the board data of
the chosen Orchard build (the newest dev build unless `--orchard` or
`ORCHARD_VERSION` names another), with its Pongo and m1n1. A command that starts
a device (`run`, `launch`, `dfu enter`) uses the set kept in the cache at
once and never waits for the network. Beside it the newest dev build is
asked for; when it is newer, its Pongo, m1n1 and board data (and the loaders
this computer used before) are downloaded before they replace the ones kept,
and the next start uses them. A start waits only for what is not here yet.
`install` takes what it writes from the chosen build, asked for first.
`build` asks for the newest dev build's recipes first too: older ones could
mean compiling a kernel that is already published
([build.md](build.md#recipes)).

```sh
orchard data            # where the data comes from: main at which commit, or local
orchard data update     # fetch main and the newest dev build's tools and recipes now
```

`data` also names the loaders that are current: the m1n1 and Pongo of
orchard's newest dev build, each by its key. Using a
device refreshes that record by itself; `data update` refreshes it at once,
and the build's recipes when there is a copy of them.

## boards, board

```sh
orchard boards          # every board: name, chip, status, display name
orchard board j71b      # one board
```

`board NAME` prints the board's products, chip and board number, support
status, boot chains, kernel platform and device tree, the firmware its
recipes are for (version, build, number of files), and its features with
the state of each (`working`, `untested`, `missing`, `none`).

## fw

A board needs two kinds of firmware from Apple's own files (IPSWs), and the
data holds a **recipe** for each: which files to take and how to turn them
into what is needed.

- **boot**: what a boot chain sends to bring up a patched iBoot;
- **peripheral**: what Linux loads for the board's Wi-Fi, Bluetooth, touch
  and so on.

`--type boot|peripheral` chooses (boot by default). FIRMWARE is a board
name (its recipe's firmware), an `https://` URL or a local file.

| Command | Does |
| --- | --- |
| `fw info FIRMWARE` | the version and build, the boards it covers, and with a board name the recipe's inputs |
| `fw ls FIRMWARE [PATH]` | the archive's members; with `--image COMPONENT` a directory inside that disk image |
| `fw cat FIRMWARE PATH` | one recipe input, archive member, or file inside a disk image, to stdout |
| `fw build BOARD --out DIR` | builds the board's firmware into DIR |

`--board` and `--volume` say which when a firmware covers several boards or
a disk image has several volumes. Only the parts that are read are fetched,
and they are kept in the cache by their SHA-256.

`fw build`:

- `--chain NAME` (boot): the chain to build for: `iboot`, the 64-bit
  chips' patched iBSS (and iBEC), which the `ibss` boot route sends.
  `--keys` and `--im4m`: see [Firmware keys](#firmware-keys).
- `--device-keys` (boot): takes missing keys from the device, which must be
  that board in DFU mode; this may run gaster on it. With every key in the
  cache no device is touched.
- `--skip-unsupported` (peripheral): builds what this version can and lists
  what it cannot make, instead of failing.

`install` builds a board's peripheral firmware by itself.

A recipe may also list **the phone's own files** (its `unit` section): firmware
made for one phone, such as the iPhone SE's baseband ticket, the modem images
signed for its iOS version and its calibration, which no IPSW has and no hash
can pin. Only `install` makes them, from the phone itself: while the install
system runs and before the plan changes the disk (also before an install
that erases iOS for the whole disk), it reads them out of iOS's APFS volumes
(Preboot, Baseband Data, Hardware) over the install system's `Read`
request, makes them by the recipe's steps and installs them with the board's
firmware, root's alone on the device (they identify the phone). It takes
every file or none and keeps nothing of them on this computer, so an install
onto a phone whose iOS is gone (erased by an earlier whole-disk install) has
none to copy, and that system has no cellular. Where they can't be copied (an install system without `Read`,
`--disk`, a phone without the files) the install goes on without them, and
the run's log says why. `fw build` and RAM boots never have them.

The `z2fw-from-mtprops@4` peripheral step takes `input`, `profile`,
`packet = "Z2"` and `hbpp_version` (259 or 260). It checks each packet
against that HBPP framing, writes configuration before upload, and inserts
dynamic calibration records immediately after the sole RequestCalibration
item in the boot sequence. A missing or repeated request is refused. The
older `@2` output and order are unchanged. The kernel must honor the
container's HBPP configuration word for dynamic calibration: CONFIG's
validity mask bit 11 selects zero-based word 10, which holds 0x103 (full
payload word count) or 0x104 (word count minus one). The D21 backend keeps
its existing minus-one behavior when that bit is absent.

The `z2fw-from-z2-packet@4` peripheral step takes the parameters of `@3`
(`input`, `profile`, `calibration_address`, `calibration_size`,
`prox_address`, `prox_size`) and builds the same container with one more
`LOAD_COMMAND_SEND_CALIBRATION_V2` record per static entry of the
profile's "Calibration Config" list, after the unit's calibration and
before the packets. Static means no `MessageType`: on the iPhone 6s Plus
(C1F5C,1) the Orb's `orb-gap-cal` (0x400800) and `orb-force-cal`
(0x4009fc), providers 1 and 2. Each maximum is the entry's `Length`
rounded up to whole words (506 to 508, 1762 to 1764). Entries with a
`MessageType` (dynamic accel calibration, in-pocket proximity baseline,
default algorithms) are iOS runtime messages and stay out. `@3` output is
unchanged.

The `z2fw-from-mtfw@1` and `z2fw-from-mtfw@2` steps keep the `Z2FW` header
version at `1` and encode MTFW `Poll` items as command `7`
(`LOAD_COMMAND_POLL`, five little-endian `u32` words: `address`, `mask`,
`value`, `timeout_ms`, `read_on_error`). `LOAD_COMMAND_SEND_CALIBRATION_V2`
(`6`) maps `ttw-touch-calibration` to provider `12` and
`ttw-firefly-calibration` to provider `13`. Personalities without `Poll`
or TTW calibration items produce unchanged bytes; older kernels reject
command `7` and providers `12`/`13` with `-EINVAL`. A `Property` item
that is no unit's data (no `SysConfigKey`) and that no provider sends,
such as the A12Z's `boot-options`, writes Apple's default alone.

The `typec-phy-sram-from-kernelcache@1` step takes `input` (a kernelcache)
and `kext` (`com.apple.driver.AppleT8027TypeCPhy`) and makes the A12Z's
USB3 PHY SRAM patch, `apple/t8027-usb3-sram.bin`, which Linux's ausb
driver needs for SuperSpeed: the kext's tunable tables, found by their
shape in its `__TEXT.__const`, as records of a little-endian `u16` byte
offset, a `u16` count and that many `u16` values for the registers at
offset, offset + 4, … (Paul Praschl's a12z-linux `firmware/usb3-sram.py`).

## Firmware keys

Boot firmware is built from Apple's, which is encrypted. The keys
come, in this order, from:

1. `--keys FILE`, else `ORCHARD_FIRMWARE_KEYS`: a JSON file that is yours
   alone (mode 0600). With one given, nothing else is looked at.
2. the cache (`firmware-keys/`), private to you;
3. the board's `boot.json`, where the keys are public;
4. the device itself, through gaster, in DFU mode: the `ibss` boot route
   does this the first time, and `fw build --device-keys` does only this.

`--im4m FILE` is the manifest 64-bit firmware is signed with; without it a
pinned one for the chip is fetched and checked.
