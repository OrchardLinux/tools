#!/bin/bash
# Writes the iPad companion a build takes into built programs: the slot after
# the marker that crates/runtime/src/companion_asset.rs leaves empty, padded
# with NUL bytes to its fixed length, as set-version.sh writes the version.
# PIN is "NAME BYTES SHA256" of a file in the `companion` release
# (packaging/companion.sh prints it). On macOS the programs are signed again
# afterwards (codesign --force). A universal program has one slot in each
# architecture's half; every one is written.
#   packaging/set-companion.sh PIN PROGRAM...
set -euo pipefail
pin=${1:?usage: set-companion.sh PIN PROGRAM...}
shift
[[ $# -gt 0 ]] || { echo "usage: set-companion.sh PIN PROGRAM..." >&2; exit 1; }
# crates/runtime/src/companion_asset.rs: MARKER and SLOT.
marker='@@ORCHARD-COMPANION-SLOT@@' slot=160
[[ "$pin" =~ ^orchard-companion-[0-9A-Za-z._-]+\.tar\.zst\ [0-9]+\ [0-9a-f]{64}$ ]] || { echo "set-companion.sh: not a pin: '$pin'" >&2; exit 1; }
(( ${#pin} <= slot )) || { echo "set-companion.sh: the pin is longer than $slot bytes" >&2; exit 1; }
for program in "$@"; do
  MARKER=$marker SLOT=$slot PIN=$pin perl -0777 -pi -e '
    BEGIN { binmode STDIN; binmode STDOUT }
    my $value = $ENV{PIN} . ("\0" x ($ENV{SLOT} - length $ENV{PIN}));
    my $n = s/\Q$ENV{MARKER}\E.{$ENV{SLOT}}/$ENV{MARKER}$value/gs;
    die "found no companion slot\n" unless $n >= 1;
  ' "$program" || { echo "set-companion.sh: $program has no companion slot" >&2; exit 1; }
done
