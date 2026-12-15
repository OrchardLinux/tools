#!/usr/bin/env bash
# Builds kloader for 32-bit iOS (armv7, iOS 6 to 9) from the vendored
# upstream source (vendor/kloader, winocm and xerub, GPL-2.0-or-later) with
# Orchard's one change (orchard-wake.patch: `-w SECONDS,...` schedules RTC
# wakes before anything is loaded), and signs it with upstream's tfp0
# entitlements. The runtime takes the result with `--kloader FILE` (or
# ORCHARD_KLOADER) to override Orchard's embedded build.
#
# Needs macOS with Xcode (any recent iPhoneOS SDK: only its headers are
# used) and ldid. Xcode no longer ships armv7 libraries, so the link goes
# against the stubs in sdk/ (only the symbols kloader imports); the real
# libraries are on the device.
#
# usage: ios-kloader/build.sh [OUT_DIR]     (default target/ios-kloader)
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
OUT="${1:-$ROOT/target/ios-kloader}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# Refuse a dirty or substituted input. The first two pins are the unmodified
# upstream files; the rest are Orchard's reviewed build inputs.
check_sha256() {
    local expected="$1" file="$2" actual
    actual="$(shasum -a 256 "$file" | awk '{print $1}')"
    if [[ "$actual" != "$expected" ]]; then
        echo "error: $file has SHA-256 $actual, expected $expected" >&2
        exit 1
    fi
}
check_sha256 c64f3252118d65b0ab52f10c8eaadc1dd1d7a989352a6e497075f15fb174296a "$ROOT/vendor/kloader/kloader.c"
check_sha256 517f29407243b3f9d7252519282e47701a76b810c58000f1d60eb16106ed4d5d "$ROOT/vendor/kloader/tfp0.plist"
check_sha256 15e2f9975e16ae93c9b08d7bf51f8b4b2ffcd0cae36f9ea90395527a9cc73a73 "$HERE/orchard-wake.patch"
check_sha256 bc2840c9f70de0f3d3ec3ff39d24d8baf9ec914e66c64b8f88b80242f60a7479 "$HERE/shellcode-vars.c"
check_sha256 76f8400024b83a6c70477ae2c746375866c9d408ff4863e79b6fcb5790139e60 "$HERE/sdk/CoreFoundation.tbd"
check_sha256 0c3fb71b9a9d0c8c06857363acc3d27b63e340762e59591b1b3083dd8a562758 "$HERE/sdk/IOKit.tbd"
check_sha256 2558608cf90e7dd1bb2473ef45102a5741d4661bba93048b5afaa7e23b858d90 "$HERE/sdk/libSystem.tbd"

mkdir -p "$OUT"
cp "$ROOT/vendor/kloader/kloader.c" "$WORK/"
patch -s -d "$WORK" -p1 < "$HERE/orchard-wake.patch"
SDK="$(xcrun --sdk iphoneos --show-sdk-path)"
# -marm: Xcode's linker writes LC_MAIN without the Thumb bit on armv7, so a
# Thumb main would be entered in ARM state. Upstream's inline shellcode
# (INLINE_IT_ALL) is not used by its load path (it is under `#if 0`); the
# variables it defined come from shellcode-vars.c, so the integrated
# assembler, which can't relocate that shellcode, is not needed.
FLAGS=(-target armv7-apple-ios6.0 -isysroot "$SDK" -marm -Os -Wno-everything)
xcrun clang "${FLAGS[@]}" -c "$WORK/kloader.c" -o "$WORK/kloader.o"
xcrun clang "${FLAGS[@]}" -c "$HERE/shellcode-vars.c" -o "$WORK/vars.o"
xcrun clang "${FLAGS[@]}" -nostdlib -o "$OUT/kloader" "$WORK/kloader.o" "$WORK/vars.o" \
    -L"$HERE/sdk" -lSystem -F"$HERE/sdk" "$HERE/sdk/CoreFoundation.tbd" "$HERE/sdk/IOKit.tbd"
# iOS 6 to 9 know only SHA-1 code directories.
ldid -Hsha1 -S"$ROOT/vendor/kloader/tfp0.plist" "$OUT/kloader"
# The entry must be ARM code: an even entry offset.
ENTRY=$(otool -l "$OUT/kloader" | awk '/entryoff/ {print $2}')
if [ $((ENTRY & 1)) != 0 ]; then
    echo "error: LC_MAIN entry $ENTRY is Thumb" >&2
    exit 1
fi
otool -L "$OUT/kloader" | tail -n +2
nm -u "$OUT/kloader" | tr '\n' ' '; echo
shasum -a 256 "$OUT/kloader"
