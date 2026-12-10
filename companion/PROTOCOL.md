# Companion protocol

How the installer on the computer talks to the companion's helper on a
device running iOS or iPadOS. Version 1.

The helper runs in one of two ways, with the same protocol:

- **Overlay**: a palera1n boot with the companion overlay starts it from the
  overlay (`/cores/binpack`), without arguments.
- **Inside Dopamine**: the companion's app, installed inside the Dopamine app
  without DFU, gets storage access and installs the helper as the launch
  daemon `org.orchardlinux.companion.embedded`
  (`/var/jb/usr/libexec/orchard-companion/orchard-companion`), started with
  the screen restart that follows. It serves once the device was unlocked
  since boot, and stays idle in a palera1n boot, which has the overlay's
  helper on the same port.

| | Overlay | Inside Dopamine |
| --- | --- | --- |
| Token | `/cores/binpack/usr/share/orchard-companion/token` | the helper's `--token` argument |
| Log | `/cores/orchard-companion.log` | `/private/var/OrchardCompanion/helper.log` |
| Status file | `/var/run/orchard-companion/status.json` | `/private/var/OrchardCompanion/status.json` |

The helper's arguments choose these: `--token HEX` or `--token-file PATH` for
the token, `--system NAME` for the system's name in the app's words (`%20` for
a space), and `--state-dir DIR` for the folder with `status.json` and
`helper.log`. Inside Dopamine the daemon runs

```
orchard-companion --state-dir /private/var/OrchardCompanion --token HEX
    --ipc-dir /private/var/OrchardCompanion/run --embedded IDENTIFIER PROCESS
```

`--embedded` names the app to open (its bundle identifier and process name). `--attempt-file FILE`
is the app's note of an attempt to get access: the helper opens the app when it starts
only while that note is there, so a screen restart another app asked for leaves this
one closed.
In `--ipc-dir` the helper makes the empty file `client.token` once it listens,
which tells the app that its helper serves.

## Transport

The helper listens on TCP `127.0.0.1:49720` on the iPad, never on a network
interface. The installer reaches it through the computer's usbmuxd (`Connect`
to port 49720 of the device, by UDID). One connection at a time; a second one
is refused while the first lasts.

Messages are JSON objects, one per line (UTF-8, `\n`), at most 1 MiB each.
The installer sends one request and reads its answer before the next.

## Authentication

The installer makes a 32-byte secret (64 hex digits) and gives it to the
helper. The overlay carries it as a file readable by root only
(`/cores/binpack/usr/share/orchard-companion/token`), made for this boot.
For the app inside Dopamine the installer writes the line `--token HEX` into
the app's `helper-arguments.txt` before signing it; the app passes it on as
the helper's arguments. The first request must be `hello` with the token;
anything else, or a wrong token, closes the connection.

## Requests

```json
{"hello": {"token": "…", "protocol": 1}}
{"snapshot": {}}
{"split": {"apfs_bytes": 64000000000, "revision": "…", "replacing": ["…"]}}
{"remove_snapshot": {"name": "…", "revision": "…"}}
{"rename_snapshot": {"name": "…", "revision": "…"}}
{"ping": {}}
{"log": {}}
```

Answers are `{"ok": …}` or `{"error": {"message": "…"}}`.

- `hello` → `{"protocol": 1, "ecid": "1a2b3c", "machine": "iPad7,5"}`. `ecid` is
  the device's own (`IODeviceTree:/chosen` `unique-chip-id`), lowercase hex
  without padding.
- `snapshot` → `{"layout": …, "operation": … | null}`: resize-apfs's
  `StorageLayout` and `Operation` as its engine reports them (dates as
  seconds since 2001, Swift's default). `layout.revision` names this exact
  layout.
- `split` → the operation started, as in `snapshot`. Shrinks the APFS
  container to `apfs_bytes` and leaves the space after it unallocated; the
  installer's plan makes the Linux partitions later. Refused unless
  `revision` is the current layout's, and while an operation runs.
  `replacing`: the ids of all partitions after APFS, which the user
  approved erasing on the split screen. It must name exactly all of them;
  the split removes their GPT entries in its verified GPT write, so it
  always leaves iPadOS and free space after it (resize-apfs's plan).
- `remove_snapshot` → the new snapshot, as `snapshot` answers it. iPadOS 12-14:
  removes the system snapshot `layout.systemSnapshot` names (iPadOS's update
  snapshot, or checkra1n's orig-fs), whose blocks keep APFS from shrinking
  below `minimumContainerBytes`. The user approves it on the split screen.
  resize-apfs's engine refuses it unless `revision` is the current layout's,
  the name is the one it reports, it is `removable` (iPadOS neither runs from
  it nor reverts to it) and no operation runs; afterwards it reads the
  storage again (once the snapshot is gone from the system volume and its
  on-disk metadata) and asks APFS for the new minimum, which the split uses.
  The installer shows every snapshot reported present, with
  `systemSnapshot.exclusiveBytes` (the blocks only it uses, as the engine
  counted them) as its only number, where the engine reports it. The answer can take two minutes: the installer waits that long,
  and reads the layout again after a dropped connection.
- `rename_snapshot` → the new snapshot, then the iPad restarts. iPadOS 12-14
  runs from its update snapshot (`layout.systemSnapshot.mountedAsSystem`):
  resize-apfs's engine renames it to checkra1n's orig-fs, so the next start
  runs without it, and restarts the device about 3 s after answering. It
  refuses (nothing renamed, no restart) unless `revision` is the current
  layout's, the name is the one iPadOS runs from and its boot data names it.
  The user approves it on the split screen; once the companion answers
  again after the next start, `remove_snapshot` takes the renamed one.
- `log` → `{"text": "…"}`: the last 64 KiB of the helper's log (see the
  table above), with seconds since the helper started.
  The installer saves it after connecting, to see where the time between
  boot and the app goes.
- `ping` → `{}`. The installer pings at least every 2 seconds; the app shows
  the computer as connected while pings arrive.

## Status for the app

The helper writes its status file (`status.json`, see the table above;
root's, mode 0644) whenever something changes and every second:

```json
{"host": true, "phase": "idle", "started": null, "message": null}
```

`phase` is `idle`, `splitting`, `done` or `failed`; `started` is when the
split began (Unix seconds). The app only reads this file; inside Dopamine it
reads it as root, since the folder is outside the app's sandbox.
