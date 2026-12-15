#!/bin/bash
# A macOS app download (out/generic/ZIP): "Orchard.app", the one app (the
# installer and the launcher in its window, and the command line), around
# PROGRAM, a release build of orchard-app with its slots written
# (packaging/set-companion.sh); ad-hoc signed (no Developer ID; the install
# script downloads with curl, which sets no quarantine flag). Its executable
# `orchard` is the orchard-app program; LSEnvironment ORCHARD_WINDOW=1 opens
# the window when Finder or the Dock start it without arguments.
# The release publishes one per kind of Mac, Orchard-macOS-arm64.zip and
# Orchard-macOS-x86_64.zip, and the universal Orchard-macOS.zip that apps
# up to 0.4.1 update through (0.4.2 on take their own). It goes in the first
# release after 2027-03-01: an older app not started by then is installed
# again with install.sh.
# Orchard's own version (the workspace's), also in out/generic/VERSION.
#   packaging/build-macos.sh ZIP PROGRAM
set -euo pipefail
cd "$(dirname "$0")/.."
zip=${1:?usage: build-macos.sh ZIP PROGRAM} program=${2:?usage: build-macos.sh ZIP PROGRAM}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out=out/generic stage=out/generic/stage-macos
[[ -x $program ]] || { echo "build-macos.sh: no program at $program (packaging/ci-build.sh builds it)" >&2; exit 1; }
rm -rf "$stage" && mkdir -p "$stage" "$out"
app="$stage/Orchard.app/Contents"
mkdir -p "$app/MacOS" "$app/Resources"
cp "$program" "$app/MacOS/orchard"
chmod 755 "$app/MacOS/orchard"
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
rm -f "$out/$zip"
(cd "$stage" && ditto -c -k --sequesterRsrc --keepParent Orchard.app "../$zip")
rm -rf "$stage"
echo "$version" > "$out/VERSION"
ls -lh "$out/$zip"
