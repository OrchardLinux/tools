#!/bin/bash
# Builds only the app, for the iOS simulator, into out-simulator/ to check the
# screens: `xcrun simctl install booted out-simulator/OrchardInstaller.app`,
# then `xcrun simctl launch booted org.orchardlinux.installer --mock I1.2`.
# First the sources are compiled for arm64 iOS 12.0 as the device build does
# (nothing is kept), so an API newer than iOS 12 fails here too.
# --check-layout: then the layout check (../companion/App/LayoutCheck.swift):
# every frame at every device size; fails on any problem it prints.
set -euo pipefail
cd "$(dirname "$0")"
# resize-apfs's code for the app inside Dopamine, which the screens name (see build.sh).
access=${RESIZE_APFS:-$PWD/../../resize-apfs-engine}/Access/StorageAccess.swift

xcrun --sdk iphoneos swiftc -target arm64-apple-ios12.0 -sdk "$(xcrun --sdk iphoneos --show-sdk-path)" \
  -swift-version 5 -parse-as-library -typecheck App/*.swift "$access"

app=$PWD/out-simulator/OrchardInstaller.app
rm -rf "$app" && mkdir -p "$app/Fonts"
xcrun --sdk iphonesimulator swiftc -target "$(uname -m)-apple-ios15.0-simulator" -sdk "$(xcrun --sdk iphonesimulator --show-sdk-path)" \
  -swift-version 5 -O -parse-as-library App/*.swift ../companion/App/LayoutCheck.swift "$access" -o "$app/OrchardInstaller"
cp App/Info.plist "$app/" && plutil -replace CFBundleSupportedPlatforms -json '["iPhoneSimulator"]' "$app/Info.plist"
cp ../crates/app/assets/fonts/*.ttf "$app/Fonts/"
# The wordmark of what an unstamped installer installs.
cp ../packaging/omarchy-a-wordmark.svg "$app/wordmark.svg"
cp App/AppIcon/*.png "$app/"
xcrun ibtool --minimum-deployment-target 12.0 --target-device iphone --target-device ipad \
  --compile "$app/LaunchScreen.storyboardc" App/Launch/LaunchScreen.storyboard >/dev/null
codesign --force --sign - --timestamp=none "$app"
echo "Built $app"
[ "${1:-}" = "--check-layout" ] || exit 0
exec ../companion/check-layout.sh "$app" org.orchardlinux.installer
