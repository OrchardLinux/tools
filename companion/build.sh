#!/bin/bash
# Builds the companion (arm64) into out/, ad-hoc signed, for both ways it
# reaches a device:
# - out/OrchardCompanion.app, out/orchard-companion (the root helper) and
#   out/orchard-companion-entry: what the palera1n overlay carries (iOS 12+);
#   out/OrchardCompanionTV.app, the same app for tvOS 12+, which the overlay
#   carries for the Apple TV (the helper and entry program, iOS programs,
#   run there as palera1n's own do).
# - out/access: what goes into the Dopamine app, so that one app is installed
#   without DFU. That is the app's interface as a library (iOS 15+, as
#   Dopamine), its Info.plist, its resources and the same helper as a payload.
# - out/access-ios12: the same for the Amethyst app (iOS 12.0 to 13.7), with
#   Amethyst's executable built from its source (host/Amethyst) and the Swift
#   runtime iOS 12.0 and 12.1 lack.
# Needs Xcode's iOS and tvOS SDKs and ldid.
#
# From a resize-apfs checkout at the pinned commit (RESIZE_APFS, default
# ../../worktrees/resize-shared-access): the resize engine the helper links,
# and the Access folder (the code that gets storage access through Dopamine
# and starts the helper).
set -euo pipefail
cd "$(dirname "$0")"

# The app's Info.plist ($1) for tvOS: the Apple TV's family and platform ($2),
# without what only iOS has (orientations, status bar, iPhone OS, the launch
# storyboard, the square home-screen icons).
tv_plist() {
  plutil -replace UIDeviceFamily -json '[3]' "$1"
  plutil -replace CFBundleSupportedPlatforms -json "[\"$2\"]" "$1"
  local key
  for key in LSRequiresIPhoneOS UIStatusBarStyle UISupportedInterfaceOrientations UISupportedInterfaceOrientations~ipad \
             UILaunchStoryboardName CFBundleIcons CFBundleIcons~ipad; do
    plutil -remove "$key" "$1"
  done
}

# The tvOS app icon ($1 the app, $2 the platform): the layered image stack of
# App/TVAssets.xcassets (installer-app.pen's "App icon · tvOS", its back,
# middle and front layers at 400x240 pt @1x and @2x, and 1280x768), compiled
# into the app's Assets.car, its name in the Info.plist. Fails on any
# warning or error actool prints.
tv_icon() {
  local partial said
  partial=$(mktemp -t tv-icon) || return 1
  said=$(xcrun actool --compile "$1" --platform "$2" --minimum-deployment-target 12.0 --target-device tv \
    --app-icon "App Icon & Top Shelf Image" --output-partial-info-plist "$partial" \
    --output-format human-readable-text --warnings --errors App/TVAssets.xcassets)
  if grep -qiE '(warning|error):' <<<"$said"; then echo "$said" >&2; rm -f "$partial"; return 1; fi
  plutil -replace CFBundleIcons -xml "$(plutil -extract CFBundleIcons xml1 -o - "$partial")" "$1/Info.plist"
  rm -f "$partial"
}

# --simulator: only the app, for the iOS simulator, to check the screens;
# --tv-simulator: the same for the tvOS simulator.
# --check-layout: the app's layout check (App/LayoutCheck.swift) in an iOS and a
# tvOS simulator: every screen at every device size; fails on any problem it prints.
simulator_app() { # SDK TARGET PLATFORM FOLDER
  local app=$PWD/$4/OrchardCompanion.app
  rm -rf "$app" && mkdir -p "$app/Fonts" "$app/Icons"
  xcrun --sdk "$1" swiftc -target "$(uname -m)-apple-$2-simulator" -sdk "$(xcrun --sdk "$1" --show-sdk-path)" \
    -swift-version 5 -O -parse-as-library App/App.swift App/AppDelegate.swift App/LayoutCheck.swift -o "$app/OrchardCompanion"
  cp App/Info.plist "$app/" && plutil -replace CFBundleSupportedPlatforms -json "[\"$3\"]" "$app/Info.plist"
  [ "$1" = iphonesimulator ] || { tv_plist "$app/Info.plist" "$3"; tv_icon "$app" "$1"; }
  cp ../crates/app/assets/fonts/*.ttf "$app/Fonts/" && cp App/Icons/*.png "$app/Icons/"
  codesign --force --sign - --timestamp=none "$app"
  echo "Built $app"
}
case "${1:-}" in
  --simulator) simulator_app iphonesimulator ios15.0 iPhoneSimulator out-simulator; exit 0 ;;
  --tv-simulator) simulator_app appletvsimulator tvos15.0 AppleTVSimulator out-tv-simulator; exit 0 ;;
  --check-layout)
    simulator_app iphonesimulator ios15.0 iPhoneSimulator out-simulator
    simulator_app appletvsimulator tvos15.0 AppleTVSimulator out-tv-simulator
    ./check-layout.sh "$PWD/out-simulator/OrchardCompanion.app" org.orchardlinux.companion iOS
    exec ./check-layout.sh "$PWD/out-tv-simulator/OrchardCompanion.app" org.orchardlinux.companion tvOS ;;
esac
RESIZE_APFS_COMMIT=014b987eeca5f43eca969b3059f3b814b55ee79d
# The Xcode (iOS SDK, compilers, Swift runtime) the release builds this with:
# the companion job selects it, and this line is in the companion's source key.
XCODE=16.4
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
  Helper/main.swift Helper/SplitCopy.swift -Xlinker -rpath -Xlinker /usr/libexec/orchard-companion/Frameworks -o "$out/orchard-companion"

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

# The same app for tvOS: its screens, fonts and icons (App.swift words and sizes
# them for the TV) and its layered app icon, built with the tvOS SDK.
tv_app="$out/OrchardCompanionTV.app"
mkdir -p "$tv_app/Fonts" "$tv_app/Icons"
xcrun --sdk appletvos swiftc -target arm64-apple-tvos12.0 -sdk "$(xcrun --sdk appletvos --show-sdk-path)" -swift-version 5 -O \
  -parse-as-library App/App.swift App/AppDelegate.swift -Xlinker -rpath -Xlinker /usr/lib/swift -Xlinker -rpath -Xlinker @executable_path/Frameworks \
  -o "$tv_app/OrchardCompanion"
cp App/Info.plist "$tv_app/Info.plist"
tv_plist "$tv_app/Info.plist" AppleTVOS
tv_icon "$tv_app" appletvos
plutil -convert binary1 "$tv_app/Info.plist"
cp ../crates/app/assets/fonts/*.ttf "$tv_app/Fonts/"
cp App/Icons/*.png "$tv_app/Icons/"

# Swift runtime: iOS 12.2 and later have it in /usr/lib/swift, searched first.
# iOS 12.0 and 12.1 don't; only the Amethyst part below brings Apple's
# back-deployment runtime (palera1n needs iOS 15, and the overlays stay small).
# The helper also searches /usr/libexec/orchard-companion/Frameworks, where the
# Amethyst part puts it.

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
for binary in "$app/OrchardCompanion" "$tv_app/OrchardCompanion" "$out/orchard-companion" "$out/orchard-companion-entry"; do
  xcrun --sdk iphoneos strip -S "$binary"
done
for bundle in "$app" "$tv_app"; do
  codesign --force --sign - --timestamp=none --generate-entitlement-der --entitlements App/app.entitlements.plist "$bundle"
  codesign --verify --deep --strict "$bundle"
done
ldid -SHelper/helper.entitlements.plist "$out/orchard-companion"
ldid -SHelper/helper.entitlements.plist "$out/orchard-companion-entry"

# The ramdisk route's programs (Ramdisk/README.md): not part of the overlay
# or the app, fetched with the companion for that route alone.
Ramdisk/build.sh "$out/ramdisk"

# The helper travels in the Dopamine app with a line in front of it: signing
# the app with an Apple ID re-signs every program it finds, which would cost
# the helper its own signature (StorageAccess takes the line off).
{ printf 'RESIZE-APFS-HELPER\n'; cat "$out/orchard-companion"; } > "$access/Resources/orchard-companion.payload"

# The same for the Amethyst app (iOS 12.0 to 13.7, no DFU): the interface as a library
# for iOS 12 with resize-apfs's Access/AmethystBridge.m, the same Info.plist, resources
# and helper, and Amethyst's executable built from its source (resize-apfs's
# scripts/build-amethyst.sh: the official one is stripped of what the bridge calls).
access12="$out/access-ios12"
mkdir -p "$access12/host"
clang -fobjc-arc -fmodules -c "$resize/Access/AmethystBridge.m" -o "$work/AmethystBridge.o"
swiftc -parse-as-library -emit-library -module-name OrchardCompanion \
  "$resize/Access/StorageAccess.swift" App/App.swift App/EmbeddedApp.swift "$work/AmethystBridge.o" \
  -Xlinker -install_name -Xlinker @executable_path/Frameworks/OrchardCompanion.dylib \
  -Xlinker -rpath -Xlinker @executable_path/Frameworks \
  -o "$access12/OrchardCompanion.dylib"
for binary in "$access12/OrchardCompanion.dylib" "$out/orchard-companion"; do
  first=$(xcrun otool -l "$binary" | awk '/cmd LC_RPATH/ {getline; getline; print $2; exit}')
  [ "$first" = /usr/lib/swift ] || { echo "$binary must search /usr/lib/swift first, not $first" >&2; exit 1; }
done
xcrun --sdk iphoneos strip -x "$access12/OrchardCompanion.dylib"
codesign --force --sign - --timestamp=none "$access12/OrchardCompanion.dylib"
cp "$access/Info.plist" "$access12/Info.plist"
cp -R "$access/Resources" "$access12/Resources"
bash "$resize/scripts/build-amethyst.sh" "$access12/host/Amethyst"

# Amethyst brings no Swift runtime, and iOS 12.0 and 12.1 have none (as resize-apfs's
# scripts/build-device-ios12.sh): Apple's back-deployment runtime comes along, each
# library the one that needs it: the interface's in Resources/Frameworks, which lands in
# the app's Frameworks; the helper's as payloads (signing with an Apple ID leaves them
# alone), which the app puts into /usr/libexec/orchard-companion/Frameworks
# (EmbeddedApp.swift). iOS 12.2 and later take their own from /usr/lib/swift, searched first.
runtime="$(dirname "$(dirname "$(xcrun --find swiftc)")")/lib/swift-5.0/iphoneos"
[ -f "$runtime/libswiftCore.dylib" ] || { echo "No Swift back-deployment runtime at $runtime" >&2; exit 1; }
rpath_libs() { xcrun otool -L "$1" | awk '/@rpath\/libswift.*\.dylib/ {sub("@rpath/", "", $1); print $1}'; }
strong_libs() { xcrun otool -l "$1" | awk '/cmd LC_LOAD_DYLIB/ {strong=1} /cmd LC_LOAD_WEAK_DYLIB/ {strong=0} /name @rpath\/libswift/ && strong {sub("@rpath/", "", $2); print $2}'; }
# The runtime libraries `binary` needs, with what they need themselves, into `folder`.
bundle_runtime() {
  local binary=$1 folder=$2 pending next lib each
  mkdir -p "$folder"
  pending=$(rpath_libs "$binary" | sort -u)
  while [ -n "$pending" ]; do
    next=""
    for lib in $pending; do
      { [ -f "$folder/$lib" ] || [ ! -f "$runtime/$lib" ]; } && continue
      # Bitcode is not used at runtime; Xcode strips it the same way when embedding.
      xcrun bitcode_strip -r "$runtime/$lib" -o "$folder/$lib"
      codesign --force --sign - --timestamp=none "$folder/$lib"
      next+=" $(rpath_libs "$folder/$lib")"
    done
    pending=$(echo $next | tr ' ' '\n' | sort -u)
  done
  for each in "$binary" "$folder"/*.dylib; do
    for lib in $(strong_libs "$each"); do
      [ -f "$folder/$lib" ] || { echo "$each needs $lib, which iOS 12.0 lacks and which is not bundled" >&2; exit 1; }
    done
  done
}
bundle_runtime "$access12/OrchardCompanion.dylib" "$access12/Resources/Frameworks"
bundle_runtime "$out/orchard-companion" "$work/helper-runtime"
for lib in "$work"/helper-runtime/*.dylib; do
  { printf 'RESIZE-APFS-HELPER\n'; cat "$lib"; } > "$access12/Resources/$(basename "$lib").payload"
done
rm -rf "$work"
echo "Built the companion in $out"
