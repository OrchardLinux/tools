#!/usr/bin/env bash
# Builds kloader for 32-bit iOS (armv7, iOS 6 to 9) from the vendored
# upstream source (vendor/kloader, winocm and xerub, GPL-2.0-or-later) with
# Orchard's one change (orchard-wake.patch: `-w SECONDS,...` schedules RTC
# wakes before anything is loaded), and signs it with upstream's tfp0
# entitlements. The runtime takes the result with `--kloader FILE` (or
# ORCHARD_KLOADER) until a published build is pinned in
# crates/runtime/src/kloader.rs.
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
