# Talking to a device directly

One command per protocol, each doing one thing to the device in that mode.
They take `--timeout SECONDS` (30) per action, name a device like every
command ([devices.md](devices.md#naming-a-device)), and take its lock.

## dfu

The boot ROM's DFU protocol.

| Command | Does |
| --- | --- |
| `dfu enter` | brings the connected device into DFU mode, as `palera1n -D`: a device running iOS shows its DFU steps and goes into recovery mode after Enter (DFU mode by hand counts too), then the button steps follow for its model; it starts nothing there (`--wait SECONDS`). `orchard run` does the same first when the device isn't in DFU mode yet |
| `dfu status` | prints the DFU state and status |
| `dfu clear-status` | clears an error status; the device returns to idle |
| `dfu abort` | abandons a transfer in progress; the device returns to idle |
| `dfu send FILE` | sends an image, which the boot ROM runs: the device comes back as whatever the image is |
| `dfu reset` | resets the device's USB port |

On a device running Orchard Linux (a RAM payload or an installed system),
`dfu enter` restarts it into recovery mode and guides it on from there, as
from iOS. The boot ROM only enters DFU mode from the buttons, but iBoot stops
in recovery mode when its `auto-boot` setting is off: Orchard sets it off in
the NVRAM on the device's storage (as root: the payload's serial console, or
sudo over the system's SSH) and restarts it. Where sudo wants the user's
password it is asked for, used for this one restart and kept nowhere; a
script, which can't be asked, gets the button steps. It writes only an 8 KiB
namespace that holds one whole, checked NVRAM bank, and switches auto-boot on
again once the device is in recovery mode. A system that doesn't answer over
USB can be tried again after replugging the cable. Where the restart can't be
done (no SSH access, the kernel refuses the write), nothing changed and the
button steps show.

`dfu enter --demo` goes through it with a pretend device and touches nothing
on USB: `--demo=linux` (the default; the password `wrong` is refused),
`--demo=no-answer`, `--demo=ios`, `--demo=again`, `--demo=back` or
`--demo=locked`.

## recovery

iBoot, in recovery mode.

| Command | Does |
| --- | --- |
| `recovery send FILE` | uploads a file into iBoot's load buffer |
| `recovery command "LINE"` | runs one iBoot command |
| `recovery getenv NAME` | prints one environment variable |
| `recovery auto-boot on\|off` | sets auto-boot and saves it (`setenv auto-boot`, `saveenv`); `on` then restarts the device, which starts iOS instead of recovery mode again (`--no-reboot` leaves it there). iOS 18's iBoot rejects `saveenv`: the setting then holds until the next restart only, and the command says so |

## pongo

PongoOS's shell.

| Command | Does |
| --- | --- |
| `pongo output` | prints the shell's new output and whether it is busy |
| `pongo send FILE` | uploads a file into Pongo's load buffer |
| `pongo command "LINE"` | sends one command line to the shell |

## m1n1

m1n1's proxy. Numbers are decimal or `0x` hex.

| Command | Does |
| --- | --- |
| `m1n1 ping` | checks that the proxy answers |
| `m1n1 call OPERATION [ARGS…]` | runs one proxy operation with up to six arguments and prints its result |
| `m1n1 read ADDRESS SIZE` | writes device memory to stdout (`--json`: address, size, SHA-256) |
| `m1n1 write ADDRESS FILE` | writes a file into device memory |
| `m1n1 pack FILE --kernel K --dtb D… [--initramfs I] [--bootargs "…"] [--logo L] -o OUT` (`--out`) | packs m1n1 and what it is to boot into one image; needs no device |

A command that the device cannot confirm (it is gone once the code runs)
reports `unconfirmed` instead of `acknowledged`.
