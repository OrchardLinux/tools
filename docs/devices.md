# Devices

## devices

```sh
orchard devices [--mode MODE]
```

lists the iPhones and iPads on USB and takes no lock, so it works while
another command holds a device.

| Mode | The device |
| --- | --- |
| `dfu` | is in DFU mode (the boot ROM) |
| `recovery` | is in recovery mode (iBoot) |
| `normal` | runs iOS or iPadOS |
| `pongo` | runs PongoOS |
| `m1n1` | runs m1n1, waiting in its proxy |
| `linux` | runs Linux |

A Linux device that is one of Orchard's own also says which **system** it
is: `recovery`, `ram` (started in RAM), `install` (the installer's system)
or `installed`.

The columns are the mode, the system, the USB **location**, the chip
(CPID), board number (BDID) and ECID where the device reports them, the
tool that pwned a boot ROM, the board's name from the orchard data, the
serial port (a Linux system's console, or m1n1's proxy) and the **device**:
what it is called where its board is known ("Fire TV Stick (2nd
generation)"), else the product string USB gives. A column shows only when
a listed device has something in it. `--json` gives `{"devices": […]}`
with the same as fields. The board is told by the chip and board numbers,
the model iOS says, the board an Orchard system names in its serial, or,
for MediaTek's boot ROM, which names nothing unless asked, the one board of
the data that starts from it. The names come from data already on disk
(the board data the last install or start used): `devices` downloads
nothing.

A device that runs iOS or iPadOS says only "iPhone" or "iPad" on USB. The
listing asks each one what it is and for its ECID, all at once, and waits
0.3 s for the answers: one that answers is shown by its name ("iPad (6th
generation)") with its board and ECID, so its ECID can go into `--ecid`
before it is ever in DFU mode. One that has just been plugged in may not
answer in time; it is shown as USB shows it, and the next listing knows it.
Asking reads two values and changes nothing on the device. `--json` has the
name as `name` and the product type (`iPad7,5`) as `model`.

`--mode` lists only `dfu`, `recovery`, `pongo`, `m1n1` or `linux`.

## Naming a device

A command that works on a device uses the one that is connected. Every such
command takes the same three options, which narrow down what is connected:

- `--device BOARD`, the board as `devices` lists it (`j71b`, `tank`): only
  devices of that board. A device in DFU or recovery mode or Pongo is known
  by its chip and board numbers, an Orchard system by the board its USB
  serial names, a device running iOS by the product type it says when
  asked, MediaTek's boot ROM by the one board of the data that starts
  from it; m1n1 names its board once its device tree was read.
- `--ecid ECID`, in any hex spelling;
- `--location LOCATION`, exactly as `devices` prints it (macOS: `0x…`;
  Linux: `BUS-PORT.PORT`). The location stays the same while a device
  changes modes on the same cable.

Where several still match and someone is at a terminal, the command asks:

```
Which device?  2 are connected
  ❯ Fire TV Stick (2nd generation)   installed system · 0x1100000
    iPad 6 (Wi-Fi)                   installed system · 0x2100000
  ↑ ↓ choose · Enter go on · Esc leave
```

each named as `devices` names it, with what it runs and its location. The
one chosen stays the command's device for the rest of its run. Esc leaves
(`ambiguous`, "no device was chosen"). Without a terminal, or with
`--json`, nothing is asked. None connected is the error `no-device`;
several without a name is `ambiguous` (both exit status 3).

### One device for install and launch

`install` and `launch` take the same options, with one difference: the
tool that enters a device from DFU mode cannot be pointed at one of two. So
they find, start and install on no device but the named one, say that it is
missing while only others are connected, and still wait until every other
iPhone and iPad is unplugged.

## wait

```sh
orchard wait MODE [--timeout SECONDS]
```

waits until one device shows up in `dfu`, `recovery`, `pongo`, `m1n1` or
`linux` (30 s by default) and prints it as `devices` does. Several at once
is `ambiguous`; none in time is `timeout` (exit status 11).

## session

```sh
orchard session [--timeout SECONDS] -- COMMAND…
```

keeps one device for a whole script. It picks the device, locks it, runs
COMMAND and ends with its exit status. Every `orchard` inside works on
that device without naming it, also after it changed modes and once it
runs Linux (`shell`, `exec`, `push`, `pull`, `ssh-access`, `capture-adt`;
see [remote.md](remote.md)), and they share
what was learned about it: its identity, which only the boot ROM and iBoot
report.

```sh
orchard session -- sh -c '
    orchard dfu send ibss.img4 &&
    orchard wait recovery &&
    orchard recovery command "getenv build-version"'
```

- `--timeout` is the time all device work in the session may take together;
  without it there is none. A command's own `--timeout` counts too, and the
  shorter one ends it.
- **The lock** is per USB location (`/tmp/orchard-locks/`). While a device
  is locked, another `orchard` that wants it fails at once with `locked`
  (exit status 12) and says which process holds it. `install`, `launch`,
  `run` and the low-level commands take the lock for as long as they work
  on a device, each through a session of its own.
- `install`, `launch`, the installer and the launcher take the same lock
  for a device once it is in DFU mode, which is where their work on it
  starts, and keep it until they are done with it, through every mode it
  goes through. A window that is only open holds nothing. A device they
  wait for in pwned DFU mode (A12 and A13, with the user's usbliter8 board)
  is free until it is in DFU mode, so that `orchard dfu enter` in another
  terminal can bring it there. A device in DFU mode that other work holds
  is left to it: they say "This device is in use", name the program that
  works on it, and go on when it is free.
  They wait where the boot commands fail, because a person is watching.

What a session also keeps, the device's identity and a state USB cannot
show, `install` and `launch` do not share with other commands yet
([TODO.md](../TODO.md)).
