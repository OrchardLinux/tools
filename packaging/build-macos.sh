#!/bin/bash
# macOS generic artifacts (out/generic), universal (Apple Silicon + Intel),
# ad-hoc signed (no Developer ID; the install script downloads with curl, which
# sets no quarantine flag):
#   Orchard-macOS.zip  "Orchard.app", the one app: the installer and the
#                      launcher in its window, and the command line. Its
#                      executable `orchard` is the orchard-app program;
#                      LSEnvironment ORCHARD_WINDOW=1 opens the window when
#                      Finder or the Dock start it without arguments.
# Orchard's own version (the workspace's), also in out/generic/VERSION.
#   packaging/build-macos.sh
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out=out/generic stage=out/generic/stage-macos
for dir in target/aarch64-apple-darwin/release target/x86_64-apple-darwin/release; do
  [[ -x $dir/orchard-app ]] || { echo "build first: cargo build --release -p orchard-installer-app --target aarch64-apple-darwin, then --target x86_64-apple-darwin" >&2; exit 1; }
done
rm -rf "$stage" && mkdir -p "$stage" "$out"
app="$stage/Orchard.app/Contents"
mkdir -p "$app/MacOS" "$app/Resources"
lipo -create target/aarch64-apple-darwin/release/orchard-app target/x86_64-apple-darwin/release/orchard-app -output "$app/MacOS/orchard"
cp packaging/icons/Orchard.icns "$app/Resources/Orchard.icns"
cat > "$app/Info.plist" <<PL
<?xml version="1.0" encoding="UTF-8"?><!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>orchard</string>
<key>CFBundleIdentifier</key><string>org.orchardlinux.orchard</string>
<key>CFBundleName</key><string>Orchard</string>
<key>CFBundleDisplayName</key><string>Orchard</string>
<key>CFBundleIconFile</key><string>Orchard</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>$version</string>
<key>LSEnvironment</key><dict><key>ORCHARD_WINDOW</key><string>1</string></dict>
<key>LSMinimumSystemVersion</key><string>11.0</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PL
codesign --force --sign - --timestamp=none "$stage/Orchard.app"
rm -f "$out/Orchard-macOS.zip"
(cd "$stage" && ditto -c -k --sequesterRsrc --keepParent Orchard.app ../Orchard-macOS.zip)
rm -rf "$stage"
echo "$version" > "$out/VERSION"
ls -lh "$out/Orchard-macOS.zip"
