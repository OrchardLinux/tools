# orchard

`orchard` is the command line of the Orchard tools: it builds what runs on
an iPad or iPhone, puts it there over USB and starts it. Orchard, the app,
is the same command line with a window, the installer and the launcher
(`orchard app`); `install` and `launch` are its flow on a terminal.

| To | Read |
| --- | --- |
| install a distribution on a device | [install.md](install.md) |
| start an installed system | [launch.md](launch.md) |
| make room for Linux beside iPadOS, or give it back | [resize.md](resize.md) |
| build a RAM payload or a distribution's release | [build.md](build.md) |
| open a shell on a running system, run a command, copy a file, allow SSH afterwards, save Apple's device tree | [remote.md](remote.md) |
| see or clean what is cached | [cache.md](cache.md) |
| list devices, name one, keep one for several commands | [devices.md](devices.md) |
| boot a kernel in RAM, or start m1n1 alone | [run.md](run.md) |
| talk to DFU mode, iBoot, Pongo or m1n1 directly | [low-level.md](low-level.md) |
| look at board data and firmware | [data-and-firmware.md](data-and-firmware.md) |
| install or update `orchard`, see what this computer lacks, and get it | [host.md](host.md) |
| run it on a jailbroken iPhone or iPad, to start a second one | [ios-host.md](ios-host.md) |
| script it: options, environment, JSON, exit statuses | [reference.md](reference.md) |

## What every command shares

- `--json` prints one JSON document on stdout instead of text (`install` and
  `launch`: one event per line). Progress and what tools print go to stderr.
- `--data DIR` (`ORCHARD_DATA`) is the orchard data: board descriptions, and
  for `build` the recipes. Without it each command uses orchard's newest,
  kept in the cache for when there is no network
  ([data-and-firmware.md](data-and-firmware.md),
  [build.md](build.md#recipes)).
- `--cache DIR` (`ORCHARD_CACHE`) is the cache
  ([cache.md](cache.md#where-it-is)).
- `--device BOARD`, `--ecid` and `--location` name one device; with several
  left, a terminal asks which ([devices.md](devices.md)).

No command touches a device unless it says so: `build`, `inputs`, `cache`,
`doctor`, `boards`, `board`, `data`, `fw` (except `fw build --device-keys`),
and `m1n1 pack` work without one.
