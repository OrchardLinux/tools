#!/bin/bash
# Linux generic artifacts (out/generic), after packaging/build-linux.sh <arch>
# (or a build that put the program at out/linux/orchard-app-<arch>):
#   Orchard-linux-<arch>.tar.gz  the one app: its program `orchard` (the
#                                installer and the launcher in its window, and
#                                the command line), its desktop entry and icons
#                                (install.sh and `orchard update` put them in place)
#   packaging/package-linux.sh aarch64|x86_64
set -euo pipefail
cd "$(dirname "$0")/.."
arch=$1 out=out/generic
stage=$out/stage-linux-$arch
rm -rf "$stage" && mkdir -p "$stage/applications" "$stage/icons"
cp "out/linux/orchard-app-$arch" "$stage/orchard"
chmod 755 "$stage/orchard"
cp -R packaging/icons/hicolor "$stage/icons/"
cat > "$stage/applications/orchard.desktop" <<D
[Desktop Entry]
Type=Application
Name=Orchard
Comment=Install a system on your iPad or iPhone, and start it
Exec=orchard app
Icon=orchard
Categories=System;
Terminal=false
D
tar -C "$stage" -czf "$out/Orchard-linux-$arch.tar.gz" .
rm -rf "$stage"
sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1 > "$out/VERSION"
ls -lh "$out/Orchard-linux-$arch.tar.gz"
