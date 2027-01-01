#!/bin/bash
# Builds a 32-bit ramdisk program (armv7, ad-hoc signed): resize.c, or the
# read-only probe.c when named. Xcode ships no
# armv7 libraries, so it links against the stub here, as ios-kloader does.
# Needs Xcode's iOS SDK (headers only) and ldid.
#   ramdisk/arm32/build.sh OUT_FILE [SOURCE]
set -euo pipefail
out=$1
source=${2:-resize.c}
[[ $out == /* ]] || out=$PWD/$out
cd "$(dirname "$0")"
sdk=$(xcrun --sdk iphoneos --show-sdk-path)
xcrun clang -target armv7-apple-ios8.0 -isysroot "$sdk" -marm -Os -Wall -nostdlib "$source" libSystem.tbd \
	-Wl,-weak_library,IOKit.tbd -Wl,-weak_library,CoreFoundation.tbd -o "$out"
# iOS 9's kernel takes SHA-1 code directories. Sign with the entitlements
# Apple's restored_external carries, so the program keeps raw disk access and
# the content-protection keys in the ramdisk's sandbox (see entitlements.plist).
ldid -Hsha1 -Sentitlements.plist "$out"
# The entry must be ARM code: an even entry offset (Xcode's linker does not
# set the Thumb bit on armv7).
entry=$(otool -l "$out" | awk '/entryoff/ {print $2}')
[ $((entry & 1)) = 0 ] || { echo "error: entry $entry is Thumb" >&2; exit 1; }
echo "Built $out ($(wc -c < "$out" | tr -d ' ') bytes)"
