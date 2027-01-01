#!/bin/bash
# Builds the ramdisk route's programs into a folder, out/ by default: what
# packaging/ramdisk.sh packs and publishes.
# The 64-bit chips (A7 and later) take two arm64 builds of one source
# (orchard-ramdisk.c, ad-hoc signed with entitlements.plist): the starter goes
# into Apple's restore ramdisk and has to fit the file it replaces there
# (ORCHARD_SLOT leaves the split out); the full program is put into the
# ramdisk's RAM folder once it runs. The 32-bit chips (A5/A6) take one armv7
# build of ramdisk/arm32/resize.c (orchard-resize32), built by arm32/build.sh
# into the same folder.
# Needs Xcode's iOS SDK and ldid.
#   ramdisk/build.sh [OUT]
set -euo pipefail
out=${1:-}
[[ -z $out || $out == /* ]] || out=$PWD/$out
cd "$(dirname "$0")"
out=${out:-$PWD/out}
command -v ldid >/dev/null || { echo 'ldid is required for ad-hoc signing' >&2; exit 1; }
sdk=$(xcrun --sdk iphoneos --show-sdk-path)
mkdir -p "$out"
# The starter only ever runs in the ramdisks of iOS 16 and later (the older
# ones take the whole program), and it has to fit a compressed slot there
# that some versions leave under 19.4 KiB (iPhone 8, 2026-12-20: 187 bytes
# over): built for iOS 14 it is linked in the newer, smaller form, and what
# only a debugger reads is left out. That takes about 1 KiB off compressed.
small="-Wl,-no_data_const -Wl,-no_function_starts -Wl,-no_data_in_code_info -fno-unwind-tables -fno-asynchronous-unwind-tables"
for build in "orchard-ramdisk-starter 14.0 -DORCHARD_SLOT $small" "orchard-ramdisk 12.0"; do
  set -- $build
  name=$1 target=$2
  shift 2
  xcrun --sdk iphoneos clang -target "arm64-apple-ios$target" -isysroot "$sdk" -Oz -Wl,-dead_strip -Wall -Wno-unused-result -Wno-unused-function \
    "$@" -framework IOKit -framework CoreFoundation orchard-ramdisk.c -o "$out/$name"
  set -- "$name"
  xcrun --sdk iphoneos strip -x "$out/$1"
  ldid -Sentitlements.plist "$out/$1"
  echo "Built $out/$1 ($(wc -c < "$out/$1" | tr -d ' ') bytes)"
done
# The 32-bit chips' one program (armv7): its own script signs it with the
# same restored_external entitlements and leaves it beside the other two.
./arm32/build.sh "$out/orchard-resize32"
