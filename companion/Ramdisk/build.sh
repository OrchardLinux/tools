#!/bin/bash
# Builds the ramdisk route's two programs (arm64, ad-hoc signed with
# entitlements.plist) into a folder, out/ by default: companion/build.sh
# calls it with its own out/ramdisk, so the published companion carries them.
# One source, two builds: the starter goes into Apple's restore ramdisk and
# has to fit the file it replaces there (ORCHARD_SLOT leaves the split out);
# the full program is put into the ramdisk's RAM folder once it runs.
# Needs Xcode's iOS SDK and ldid.
#   companion/Ramdisk/build.sh [OUT]
set -euo pipefail
out=${1:-}
[[ -z $out || $out == /* ]] || out=$PWD/$out
cd "$(dirname "$0")"
out=${out:-$PWD/out}
command -v ldid >/dev/null || { echo 'ldid is required for ad-hoc signing' >&2; exit 1; }
sdk=$(xcrun --sdk iphoneos --show-sdk-path)
mkdir -p "$out"
for build in "orchard-ramdisk-starter -DORCHARD_SLOT" "orchard-ramdisk"; do
  set -- $build
  xcrun --sdk iphoneos clang -target arm64-apple-ios12.0 -isysroot "$sdk" -Oz -Wl,-dead_strip -Wall -Wno-unused-result -Wno-unused-function \
    ${2:-} -framework IOKit -framework CoreFoundation orchard-ramdisk.c -o "$out/$1"
  xcrun --sdk iphoneos strip -x "$out/$1"
  ldid -Sentitlements.plist "$out/$1"
  echo "Built $out/$1 ($(wc -c < "$out/$1" | tr -d ' ') bytes)"
done
