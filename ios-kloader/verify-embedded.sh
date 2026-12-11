#!/usr/bin/env bash
# Rebuilds kloader in a fresh directory, then proves that the result is the
# exact executable embedded in Orchard. Nothing from an earlier build is read.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

"$HERE/build.sh" "$WORK/out"
BUILT="$WORK/out/kloader"
EMBEDDED="$ROOT/crates/runtime/assets/kloader-armv7-ios"
EXPECTED=8f838261f82efdacf88784dee23d60cd51683d7a23f4568517590389a9f16d4f

cmp "$BUILT" "$EMBEDDED"
ACTUAL="$(shasum -a 256 "$BUILT" | awk '{print $1}')"
if [[ "$ACTUAL" != "$EXPECTED" ]]; then
    echo "error: clean kloader build has SHA-256 $ACTUAL, expected $EXPECTED" >&2
    exit 1
fi
echo "clean kloader build matches embedded executable: $ACTUAL"
