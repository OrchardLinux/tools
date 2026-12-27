#!/bin/bash
# A rootless iOS package (iphoneos-arm64 .deb) of the orchard command line,
# for a jailbroken iPhone or iPad (Dopamine, /var/jb). It installs and boots
# what a computer built; it does not build images (no Podman on iOS).
#
#   packaging/ios/build-ios.sh OUT_DEB [VERSION]
#
# Needs: a Rust toolchain with the aarch64-apple-ios target, ldid, and
# dpkg-deb (brew install ldid dpkg). Run on a Mac; the result installs on the
# phone with its package manager or dpkg -i.
set -euo pipefail
cd "$(dirname "$0")/../.."
out=${1:?usage: build-ios.sh OUT_DEB [VERSION]}
version=${2:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}
target=aarch64-apple-ios
bin=target/$target/release/orchard
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

echo "building orchard $version for $target"
cargo build -p orchard-cli --release --target "$target"

# Write the release version into the binary's slot, as a published build does.
packaging/set-version.sh "$version" "$bin"

# Sign with the entitlements the USB work needs (same set palera1n uses).
ldid -S"packaging/ios/entitlements.plist" "$bin"

# Rootless layout: everything under /var/jb.
root=$stage/root
install -d "$root/var/jb/usr/bin"
install -m 755 "$bin" "$root/var/jb/usr/bin/orchard"

# Control: the file with the real version written in.
install -d "$root/DEBIAN"
sed "s/^Version: .*/Version: $version/" packaging/ios/control > "$root/DEBIAN/control"
[ -f packaging/ios/postinst ] && install -m 755 packaging/ios/postinst "$root/DEBIAN/postinst"

mkdir -p "$(dirname "$out")"
# zstd is not on every phone's dpkg; xz is what palera1n ships and what
# crates/runtime/src/tools.rs reads back.
dpkg-deb -Zxz --root-owner-group -b "$root" "$out"
echo "built $out"
dpkg-deb -c "$out" 2>/dev/null | sed 's/^/  /' || true
