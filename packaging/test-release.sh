#!/bin/bash
# The release's two halves, with stand-ins for the built programs:
# - build-key.sh: a version pull request (Cargo.toml's version, the workspace
#   crates' versions in Cargo.lock, CHANGELOG.md) keeps the key, so the
#   release promotes the nightly; a change to a source changes it. An
#   install script's change keeps the programs' key (they are published
#   again, not compiled), as does a workflow change outside its build steps
#   or in their comments; a build step's change changes it. The companion's
#   changes its key and the programs'.
# - promote.sh (macOS): every program, the app and its archives of a nightly get the
#   version in its slot and Info.plist, signatures stay valid, and a file
#   that doesn't match the nightly's checksums stops it.
#   packaging/test-release.sh
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# build-key.sh in a repository of this one's manifests, changelog and a source.
repo=$work/repo
mkdir -p "$repo/packaging" "$repo/crates/cli/src"
mkdir -p "$repo/companion" "$repo/.github/workflows"
for file in Cargo.toml Cargo.lock CHANGELOG.md install.sh packaging/build-key.sh crates/cli/src/main.rs companion/build.sh \
  .github/workflows/release.yml; do
  cp "$here/../$file" "$repo/$file"
done
git -C "$repo" init -q && git -C "$repo" add -A
commit() { git -C "$repo" -c user.name=t -c user.email=t@t commit -qam "$1" --allow-empty; "$repo/packaging/build-key.sh"; }
part() { "$repo/packaging/build-key.sh" --part "$1"; }
base=$(commit base)
programs=$(part programs) companion=$(part companion)
old=$(sed -n 's/^version = "\(.*\)"/\1/p' "$repo/Cargo.toml" | head -1)
sed -i.bak "s/^version = \"$old\"/version = \"99.0.0\"/" "$repo/Cargo.toml"
awk -v old="\"$old\"" '/^name = "orchard-/ { o = 1 } o && $0 == "version = " old { $0 = "version = \"99.0.0\""; o = 0 } { print }' \
  "$repo/Cargo.lock" > "$repo/Cargo.lock.new" && mv "$repo/Cargo.lock.new" "$repo/Cargo.lock"
printf '\n## [99.0.0]\n' >> "$repo/CHANGELOG.md"
rm "$repo/Cargo.toml.bak"
grep -q '"99.0.0"' "$repo/Cargo.lock"
[[ "$(commit version)" == "$base" ]] || { echo 'a version change changed the build key' >&2; exit 1; }
[[ "$(part programs)" == "$programs" ]] || { echo "a version change changed the programs' key" >&2; exit 1; }
echo '# changed' >> "$repo/install.sh"
[[ "$(commit install)" != "$base" ]] || { echo 'an install script change kept the build key' >&2; exit 1; }
[[ "$(part programs)" == "$programs" && "$(part companion)" == "$companion" ]] || { echo "an install script change changed the programs' key" >&2; exit 1; }
workflow=$repo/.github/workflows/release.yml
sed -i.bak -e 's/^\(    timeout-minutes: \)5$/\16/' -e 's/^\(    # Built for an explicit target\)/\1 (changed)/' "$workflow"
rm "$workflow.bak" && [[ "$(git -C "$repo" diff --numstat | cut -f1)" == 2 ]]
commit workflow >/dev/null
[[ "$(part programs)" == "$programs" ]] || { echo "a workflow change outside the build steps changed the programs' key" >&2; exit 1; }
sed -i.bak 's|packaging/ci-build.sh |packaging/ci-build.sh --changed |' "$workflow" && rm "$workflow.bak"
commit build-step >/dev/null
[[ "$(part programs)" != "$programs" ]] || { echo "a build step's change kept the programs' key" >&2; exit 1; }
programs=$(part programs)
echo '# changed' >> "$repo/companion/build.sh"
commit companion >/dev/null
[[ "$(part companion)" != "$companion" ]] || { echo "a companion change kept its key" >&2; exit 1; }
[[ "$(part programs)" != "$programs" ]] || { echo "a companion change kept the programs' key" >&2; exit 1; }
programs=$(part programs) base=$(commit again)
echo '// changed' >> "$repo/crates/cli/src/main.rs"
[[ "$(commit source)" != "$base" ]] || { echo 'a source change kept the build key' >&2; exit 1; }
[[ "$(part programs)" != "$programs" ]] || { echo "a source change kept the programs' key" >&2; exit 1; }
echo "ok: build key"

[[ "$(uname -s)" == Darwin ]] || exit 0
# A stand-in program: a script that stops before its version slot.
program() { { printf '#!/bin/sh\necho program\nexit 0\n@@ORCHARD-VERSION-SLOT@@'; head -c 40 /dev/zero; } > "$1"; chmod 755 "$1"; }
nightly=$work/nightly stage=$work/stage
mkdir -p "$nightly" "$stage"
for name in orchard-macos orchard-linux-{x86_64,aarch64}; do program "$nightly/$name"; done
codesign --force --sign - "$nightly/orchard-macos"
for arch in x86_64 aarch64; do
  rm -rf "$stage"/* && program "$stage/orchard" && mkdir "$stage/applications"
  tar -C "$stage" -czf "$nightly/Orchard-linux-$arch.tar.gz" .
done
# The app: Orchard.app, its program orchard, for each kind of Mac and universal.
bundle=Orchard.app exe=orchard zips=(Orchard-macOS-arm64.zip Orchard-macOS-x86_64.zip Orchard-macOS.zip)
rm -rf "${stage:?}"/* && mkdir -p "$stage/$bundle/Contents/MacOS"
program "$stage/$bundle/Contents/MacOS/$exe"
printf '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleExecutable</key><string>%s</string><key>CFBundleShortVersionString</key><string>0.1.0</string><key>CFBundleVersion</key><string>0.1.0</string></dict></plist>\n' "$exe" > "$stage/$bundle/Contents/Info.plist"
codesign --force --sign - --timestamp=none "$stage/$bundle"
for zip in "${zips[@]}"; do
  (cd "$stage" && ditto -c -k --sequesterRsrc --keepParent "$bundle" "$nightly/$zip")
done
echo 0123456789abcdef > "$nightly/BUILD"
(cd "$nightly" && shasum -a 256 ./* | sed 's|  \./|  |' > SHA256SUMS)

"$here/promote.sh" 12.34.56 "$nightly" "$work/out" >/dev/null
out=$work/out
has() { LC_ALL=C grep -aq "@@ORCHARD-VERSION-SLOT@@12.34.56" "$1" || { echo "$1 has no version" >&2; exit 1; }; }
for name in orchard-macos orchard-linux-{x86_64,aarch64}; do has "$out/$name"; done
codesign --verify --strict "$out/orchard-macos"
[[ "$("$out/orchard-linux-x86_64")" == program ]]
for arch in x86_64 aarch64; do
  rm -rf "${stage:?}"/* && tar -C "$stage" -xzf "$out/Orchard-linux-$arch.tar.gz"
  has "$stage/orchard" && [[ -x "$stage/orchard" && -d "$stage/applications" ]]
done
for zip in "${zips[@]}"; do
  rm -rf "${stage:?}"/* && ditto -x -k "$out/$zip" "$stage"
  has "$stage/$bundle/Contents/MacOS/$exe"
  codesign --verify --strict "$stage/$bundle"
  [[ "$(/usr/libexec/PlistBuddy -c 'Print CFBundleShortVersionString' "$stage/$bundle/Contents/Info.plist")" == 12.34.56 ]]
done
[[ "$(cat "$out/VERSION")" == 12.34.56 && "$(cat "$out/BUILD")" == 0123456789abcdef ]]
echo "ok: promote"

# A changed nightly file is refused.
printf x >> "$nightly/orchard-linux-aarch64"
if "$here/promote.sh" 12.34.56 "$nightly" "$work/bad" >/dev/null 2>&1; then
  echo 'promote.sh took a file that does not match the checksums' >&2
  exit 1
fi
echo "ok: promote refuses a changed file"
