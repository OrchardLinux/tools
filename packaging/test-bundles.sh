#!/bin/bash
# A test bundle (not the release packaging): "Orchard.app" in target/final,
# the current debug build of the one app started live with a local release
# and a test Pongo, its window installing it as Omarchy A, logging to $LOG_DIR.
#   packaging/test-bundles.sh RELEASE_DIR PONGO_BIN LOG_DIR
set -euo pipefail
cd "$(dirname "$0")/.."
release=$1 pongo=$2 logs=$3
[[ -x target/debug/orchard-app ]] || { echo "build first: cargo build -p orchard-installer-app" >&2; exit 1; }
wordmark=$PWD/packaging/omarchy-a-wordmark.svg
app="target/final/Orchard.app/Contents"
rm -rf target/final/Orchard.app
mkdir -p "$app/MacOS" "$app/Resources"
cp target/debug/orchard-app "$app/MacOS/orchard"
cp packaging/icons/Orchard.icns "$app/Resources/Orchard.icns"
cat > "$app/MacOS/launch" <<SH
#!/bin/sh
exec "\$(dirname "\$0")/orchard" app --name 'Omarchy A' --wordmark '$wordmark' --live --local "$release" --pongo "$pongo" >> "$logs/live.log" 2>&1
SH
chmod +x "$app/MacOS/launch"
cat > "$app/Info.plist" <<PL
<?xml version="1.0" encoding="UTF-8"?><!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>launch</string>
<key>CFBundleIdentifier</key><string>org.orchardlinux.orchard</string>
<key>CFBundleName</key><string>Orchard</string>
<key>CFBundleDisplayName</key><string>Orchard</string>
<key>CFBundleIconFile</key><string>Orchard</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>0.0.1</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PL
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$PWD/target/final/Orchard.app"
echo "Built target/final/Orchard.app"
