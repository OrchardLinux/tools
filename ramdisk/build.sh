#!/bin/bash
# Builds orchard-ramdisk (arm64, ad-hoc signed with entitlements.plist) into
# out/, the program `orchard run --apple-ramdisk --ramdisk-program FILE`
# puts into Apple's restore ramdisk. Needs Xcode's iOS SDK and ldid.
set -euo pipefail
cd "$(dirname "$0")"
command -v ldid >/dev/null || { echo 'ldid is required for ad-hoc signing' >&2; exit 1; }
sdk=$(xcrun --sdk iphoneos --show-sdk-path)
mkdir -p out
# Two builds of one source: the starter goes into Apple's ramdisk and has to
# fit the file it replaces there (ORCHARD_SLOT leaves the split out); the
# full program is put into the ramdisk's RAM folder once it runs.
for build in "orchard-ramdisk-starter -DORCHARD_SLOT" "orchard-ramdisk"; do
  set -- $build
  xcrun --sdk iphoneos clang -target arm64-apple-ios12.0 -isysroot "$sdk" -Oz -Wl,-dead_strip -Wall -Wno-unused-result -Wno-unused-function \
    ${2:-} -framework IOKit -framework CoreFoundation orchard-ramdisk.c -o "out/$1"
  xcrun --sdk iphoneos strip -x "out/$1"
  ldid -Sentitlements.plist "out/$1"
  echo "Built out/$1 ($(wc -c < "out/$1" | tr -d ' ') bytes)"
done
