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

- `hello` → `{"protocol": 1, "ecid": "1a2b3c", "machine": "iPad7,5", "boot":
  "…", "started": 1796000000.5}`. `ecid` is the device's own
  (`IODeviceTree:/chosen` `unique-chip-id`), lowercase hex without padding.
  `boot` is the boot (`kern.bootsessionuuid`), `started` when this helper
  started (Unix seconds): the installer tells a new helper (after a restart,
  or the app opened again) from a reconnect to the same one, and reports a
  new helper's storage as on a first connection. The first answer comes
  after the engine's first inspection, so a split a restart interrupted reads
  as stopped with the restart's message, never as an unknown outcome.
- `snapshot` → `{"layout": …, "operation": … | null}`: resize-apfs's
  `StorageLayout` and `Operation` as its engine reports them (dates as
  seconds since 2001, Swift's default). `layout.revision` names this exact
  layout.
- `split` → the operation started, as in `snapshot`. Shrinks the APFS
  container to `apfs_bytes` and leaves the space after it unallocated; the
  installer's plan makes the Linux partitions later. Refused unless
  `revision` is the current layout's, and while an operation runs.
  `replacing`: the ids of the Linux partitions right after APFS, up to the
  first partition of any other kind, which the user approved erasing on the
  split screen. It must name exactly all of them and nothing else; the split
  removes their GPT entries in its verified GPT write, so it always leaves
  iPadOS and free space after it (resize-apfs's plan). Any other partition
  after APFS stays and ends the split's space: tvOS 14 and later keep
  Apple's recovery system in a second APFS partition at the end of an Apple
  TV HD's disk.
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

## The split's copy

The installer on the computer keeps nothing about a device between runs. So
the helper keeps a copy of the split's record where any computer the iPad
trusts can read it over USB: `/var/mobile/Media/Orchard/split.json`, which AFC
(`com.apple.afc`, rooted at `/var/mobile/Media`) serves as
`Orchard/split.json`. Folder 0755 and file 0644, owned by mobile, without
data protection; replaced in one step and flushed (`F_FULLFSYNC`, the folder
too). The engine's own journal stays where it is
(`/var/root/Library/OrchardCompanion`, root's).

```json
{"version": 1, "operation": "…", "status": "running",
 "approved_apfs_bytes": 96000000000, "splittable_bytes": 128000000000,
 "started_from_bytes": 127000000000, "apfs_bytes": 120000000000,
 "step": {"number": 34, "planned": 196, "from_bytes": 120000000000, "target_bytes": 119900000000},
 "step_started_at": 1796000000.5, "restarts": 0, "boot": "…",
 "route": "palera1n", "interrupted": null, "written_at": 1796000000.6}
```

- When: by the worker right before each APFS call (the engine wrote its
  journal before releasing it), and by the helper whenever the operation
  changes (every second it compares) while no APFS call is in flight. The
  worker then writes out the cache and waits until the disk has shown no
  write for 5 s (at most 30 s) before it calls: a write still in flight as
  the call starts can deadlock iPadOS (omarchy-a#113). Its log line says
  which, and how long before the call the last write was.
- `status`: `running`, `completed` or `stopped` (the engine's `unknown` is
  `stopped`). `approved_apfs_bytes` is the plan's target, the size the user
  approved; `apfs_bytes` the container as last measured.
- `restarts`: restarts of the iPad at this step (the same `from_bytes`). The
  helper counts one when it starts and finds the copy `running` from another
  `boot`; it then says `stopped` with `interrupted: true` until the next
  operation. A step at another size sets it back to 0, and so does a
  completed split.
- `route`: what started the helper (`palera1n`, `checkra1n`, `app` for the
  app inside Dopamine or Amethyst; `inapp` for the in-app installer).

The installer reads the copy whenever it finds the iPad running iPadOS
(an iPad locked since it started is asked to be unlocked first), checks
whether something listens on port 49720, and copies the newest
`panic-full-*.ips` reports (`com.apple.crashreportmover`, then
`com.apple.crashreportcopymobile`; left on the iPad) into its run log. A
copy that says `running` with no helper listening, on an iPad that answers,
is a restart (unless this run saw the iPad stay on USB the whole time: then
it is frozen, and nothing is sent to it); after the second restart at the
same step the installer stops (installer-app.pen 8.16 to 8.19b, note
`g72vG`).

## Status for the app

The helper writes its status file (`status.json`, see the table above;
root's, mode 0644) whenever something changes and every second:

```json
{"host": true, "phase": "idle", "started": null, "message": null}
```

`phase` is `idle`, `splitting`, `done` or `failed`; `started` is when the
split began (Unix seconds). The app only reads this file; inside Dopamine it
reads it as root, since the folder is outside the app's sandbox.
