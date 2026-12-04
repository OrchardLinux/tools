#!/bin/bash
# Builds the companion (arm64) into out/, ad-hoc signed, for both ways it
# reaches a device:
# - out/OrchardCompanion.app, out/orchard-companion (the root helper) and
#   out/orchard-companion-entry: what the palera1n overlay carries (iOS 12+).
# - out/access: what goes into the Dopamine app, so that one app is installed
#   without DFU. That is the app's interface as a library (iOS 15+, as
#   Dopamine), its Info.plist, its resources and the same helper as a payload.
# Needs Xcode's iOS SDK and ldid.
#
# From a resize-apfs checkout at the pinned commit (RESIZE_APFS, default
# ../../worktrees/resize-shared-access): the resize engine the helper links,
# and the Access folder (the code that gets storage access through Dopamine
# and starts the helper).
set -euo pipefail
cd "$(dirname "$0")"

# --simulator: only the app, for the iOS simulator, to check the screens.
if [ "${1:-}" = "--simulator" ]; then
  app=$PWD/out-simulator/OrchardCompanion.app
  rm -rf "$app" && mkdir -p "$app/Fonts" "$app/Icons"
  xcrun --sdk iphonesimulator swiftc -target arm64-apple-ios15.0-simulator -sdk "$(xcrun --sdk iphonesimulator --show-sdk-path)" \
    -swift-version 5 -O -parse-as-library App/App.swift App/AppDelegate.swift -o "$app/OrchardCompanion"
  cp App/Info.plist "$app/" && plutil -replace CFBundleSupportedPlatforms -json '["iPhoneSimulator"]' "$app/Info.plist"
  cp ../crates/app/assets/fonts/*.ttf "$app/Fonts/" && cp App/Icons/*.png "$app/Icons/"
  codesign --force --sign - --timestamp=none "$app"
  echo "Built $app"
  exit 0
fi
RESIZE_APFS_COMMIT=cd1f9db334af55104884aca77edfcd2a327140e2
resize=${RESIZE_APFS:-$PWD/../../worktrees/resize-shared-access}
[ -d "$resize" ] || { echo "No resize-apfs checkout at $resize (set RESIZE_APFS)" >&2; exit 1; }
resize=$(cd "$resize" && pwd)
actual=$(git -C "$resize" rev-parse HEAD)
[ "$actual" = "$RESIZE_APFS_COMMIT" ] || { echo "resize-apfs is at $actual, not the pinned $RESIZE_APFS_COMMIT" >&2; exit 1; }
[ -z "$(git -C "$resize" status --porcelain -- Sources Access)" ] || { echo "resize-apfs has local changes in Sources/ or Access/" >&2; exit 1; }
command -v ldid >/dev/null || { echo 'ldid is required for ad-hoc signing' >&2; exit 1; }

sdk=$(xcrun --sdk iphoneos --show-sdk-path)
# iOS 12: the compiler then also rejects any newer API (resize-apfs builds the same way).
target=arm64-apple-ios12.0
out=$PWD/out
work=$PWD/.build
rm -rf "$out" "$work"
mkdir -p "$out" "$work"
swiftc() { xcrun --sdk iphoneos swiftc -target "$target" -sdk "$sdk" -swift-version 5 -O "$@"; }
clang() { xcrun --sdk iphoneos clang -target "$target" -isysroot "$sdk" -Os "$@"; }

# resize-apfs's engine: ResizeCore, NativeSystem and ResizeDevice.
clang -I "$resize/Sources/NativeSystem/include" -c "$resize/Sources/NativeSystem/NativeSystem.c" -o "$work/NativeSystem.o"
swiftc -parse-as-library -emit-library -static -emit-module -module-name ResizeCore \
  -emit-module-path "$work/ResizeCore.swiftmodule" "$resize"/Sources/ResizeCore/*.swift -o "$work/libResizeCore.a"
swiftc -parse-as-library -emit-library -static -emit-module -module-name ResizeDevice \
  -emit-module-path "$work/ResizeDevice.swiftmodule" -I "$work" -I "$resize/Sources/NativeSystem/include" \
  "$resize"/Sources/ResizeDevice/*.swift -o "$work/libResizeDevice.a"

# The helper.
clang -c Helper/native.c -o "$work/native.o"
swiftc -I "$work" -I "$resize/Sources/NativeSystem/include" -L "$work" -lResizeDevice -lResizeCore \
  "$work/NativeSystem.o" "$work/native.o" -framework IOKit -framework CoreFoundation -framework MobileCoreServices \
  Helper/main.swift -o "$out/orchard-companion"

# The entry program.
clang Entry/entry.c -o "$out/orchard-companion-entry"

# The app.
app="$out/OrchardCompanion.app"
mkdir -p "$app/Fonts" "$app/Icons"
swiftc -parse-as-library App/App.swift App/AppDelegate.swift -Xlinker -rpath -Xlinker /usr/lib/swift -Xlinker -rpath -Xlinker @executable_path/Frameworks -o "$app/OrchardCompanion"
cp App/Info.plist "$app/Info.plist"
plutil -convert binary1 "$app/Info.plist"
cp ../crates/app/assets/fonts/*.ttf "$app/Fonts/"
cp App/Icons/*.png "$app/Icons/"
# The home-screen icon (loose files, as without an asset catalog).
cp App/AppIcon/*.png "$app/"
xcrun ibtool --minimum-deployment-target 12.0 --target-device iphone --target-device ipad \
  --compile "$app/LaunchScreen.storyboardc" App/Launch/LaunchScreen.storyboard

# Swift runtime: iOS 12.2 and later have it in /usr/lib/swift, searched first.
# iOS 12.0 and 12.1 don't; the checkra1n route's payload will bring Apple's
# back-deployment runtime in the app's Frameworks (as resize-apfs's
# scripts/build-device-ios12.sh does). Not here: palera1n needs iOS 15, and the
# runtime would add about 11 MB to the installer and every overlay.

# The app as the library the Dopamine app loads. AppDelegate.swift is the app's
# start as a program of its own, which the library has no part in.
access="$out/access"
mkdir -p "$access/Resources/Fonts" "$access/Resources/Icons"
embedded=arm64-apple-ios15.0
xcrun --sdk iphoneos clang -target "$embedded" -isysroot "$sdk" -Os -fobjc-arc -fmodules \
  -c "$resize/Access/AccessBridge.m" -o "$work/AccessBridge.o"
xcrun --sdk iphoneos swiftc -target "$embedded" -sdk "$sdk" -swift-version 5 -O \
  -parse-as-library -emit-library -module-name OrchardCompanion \
  "$resize/Access/StorageAccess.swift" App/App.swift App/EmbeddedApp.swift "$work/AccessBridge.o" \
  -Xlinker -install_name -Xlinker @executable_path/Frameworks/OrchardCompanion.dylib \
  -o "$access/OrchardCompanion.dylib"
cp App/Info.plist "$access/Info.plist"
cp ../crates/app/assets/fonts/*.ttf "$access/Resources/Fonts/"
cp App/Icons/*.png "$access/Resources/Icons/"
cp App/AppIcon/*.png "$access/Resources/"
cp -R "$app/LaunchScreen.storyboardc" "$access/Resources/LaunchScreen.storyboardc"

# No debug maps or build paths in what ships, then ad-hoc signatures.
xcrun --sdk iphoneos strip -x "$access/OrchardCompanion.dylib"
codesign --force --sign - --timestamp=none "$access/OrchardCompanion.dylib"
for binary in "$app/OrchardCompanion" "$out/orchard-companion" "$out/orchard-companion-entry"; do
  xcrun --sdk iphoneos strip -S "$binary"
done
codesign --force --sign - --timestamp=none --generate-entitlement-der --entitlements App/app.entitlements.plist "$app"
codesign --verify --deep --strict "$app"
ldid -SHelper/helper.entitlements.plist "$out/orchard-companion"
ldid -SHelper/helper.entitlements.plist "$out/orchard-companion-entry"

# The helper travels in the Dopamine app with a line in front of it: signing
# the app with an Apple ID re-signs every program it finds, which would cost
# the helper its own signature (StorageAccess takes the line off).
{ printf 'RESIZE-APFS-HELPER\n'; cat "$out/orchard-companion"; } > "$access/Resources/orchard-companion.payload"
rm -rf "$work"
echo "Built the companion in $out"
