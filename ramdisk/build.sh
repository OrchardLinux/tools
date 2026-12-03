#!/bin/bash
# Builds orchard-ramdisk (arm64, ad-hoc signed with entitlements.plist) into
# out/, the program `orchard run --apple-ramdisk --ramdisk-program FILE`
# puts into Apple's restore ramdisk. Needs Xcode's iOS SDK and ldid.
set -euo pipefail
cd "$(dirname "$0")"
command -v ldid >/dev/null || { echo 'ldid is required for ad-hoc signing' >&2; exit 1; }
sdk=$(xcrun --sdk iphoneos --show-sdk-path)
mkdir -p out
xcrun --sdk iphoneos clang -target arm64-apple-ios12.0 -isysroot "$sdk" -Os -Wall -Wno-unused-result \
  -framework IOKit -framework CoreFoundation orchard-ramdisk.c -o out/orchard-ramdisk
xcrun --sdk iphoneos strip -x out/orchard-ramdisk
ldid -Sentitlements.plist out/orchard-ramdisk
echo "Built out/orchard-ramdisk ($(wc -c < out/orchard-ramdisk | tr -d ' ') bytes)"
