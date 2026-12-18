#!/bin/bash
# The release's two halves, with stand-ins for the built programs:
# - build-key.sh: a change to the version (Cargo.toml's version, the workspace
#   crates' versions in Cargo.lock) or CHANGELOG.md keeps the key, so it
#   releases nothing new by itself; a change to a source changes it. An
#   install script's change keeps the programs' key (they are published
#   again, not compiled), as does a workflow change outside its build steps
#   or in their comments; a build step's change changes it. The companion's
#   changes its key and the programs'.
# - next-version.sh: the version a main run releases, from the tags.
# - dev-build.sh: a run takes the dev build's files the plan saw, by id,
#   checked against their digests; an incomplete dev build (no BUILD-KEY) or
#   a mix of builds (a file that isn't its SHA256SUMS') isn't taken, and a
#   file replaced since the plan stops the run instead of mixing builds.
# - release-notes.sh: a release names the changelog entries that are new
#   since the previous release.
# - promote.sh (macOS): every program, the app and its archives of a dev build get the
#   version in its slot and Info.plist, signatures stay valid, and a file
#   that doesn't match the dev build's checksums stops it.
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
sed -i.bak -e 's/^\(    timeout-minutes: \)5$/\16/' -e 's/^\(      # Built for an explicit target\)/\1 (changed)/' "$workflow"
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

# next-version.sh in a clone, the tags read from $repo: the workspace's
# version without a release; the newest release's patch plus one after it,
# changed only when the build key did; a higher minor version as it is.
cp "$here/next-version.sh" "$repo/packaging/" && git -C "$repo" add -A && commit next-version >/dev/null
tag() { git -C "$repo" tag "$1"; }
next() { rm -rf "$work/clone" && git clone -q "file://$repo" "$work/clone" && "$work/clone/packaging/next-version.sh" "file://$repo" | tr '\n' ' '; }
[[ "$(next)" == 'version=99.0.0 previous= changed=true ' ]] || { echo "next-version.sh without a release: $(next)" >&2; exit 1; }
tag v99.0.0
[[ "$(next)" == 'version=99.0.1 previous=v99.0.0 changed=false ' ]] || { echo "next-version.sh with nothing new: $(next)" >&2; exit 1; }
echo '// changed again' >> "$repo/crates/cli/src/main.rs" && commit source-again >/dev/null
[[ "$(next)" == 'version=99.0.1 previous=v99.0.0 changed=true ' ]] || { echo "next-version.sh after a change: $(next)" >&2; exit 1; }
tag v99.0.1 && sed -i.bak 's/^version = "99.0.0"/version = "99.1.0"/' "$repo/Cargo.toml" && rm "$repo/Cargo.toml.bak" && commit minor >/dev/null
[[ "$(next)" == 'version=99.1.0 previous=v99.0.1 changed=true ' ]] || { echo "next-version.sh for a minor release: $(next)" >&2; exit 1; }
echo "ok: next version"

# dev-build.sh with a stand-in gh: the dev release's files by id in $assets.
assets=$work/assets && mkdir -p "$assets" "$work/bin"
cat > "$work/bin/gh" <<'GH'
#!/bin/bash
case "$*" in
  "api repos/t/r/releases/tags/dev "*) cat "$ASSETS/list" ;;
  "api -H Accept: application/octet-stream repos/t/r/releases/assets/"*) cat "$ASSETS/${4##*/}" ;;
  *) echo "gh stand-in: $*" >&2; exit 1 ;;
esac
GH
chmod 755 "$work/bin/gh"
devb() { ASSETS=$assets GH_REPO=t/r PATH="$work/bin:$PATH" "$here/dev-build.sh" "$@"; }
sum() { { sha256sum "$1" 2>/dev/null || shasum -a 256 "$1"; } | cut -d' ' -f1; }
echo prog > "$assets/1" && echo key > "$assets/2"
printf '%s  prog\n' "$(sum "$assets/1")" > "$assets/3"
listing() { # NAME=ID...
  local pair entries=()
  for pair in "$@"; do entries+=("{\"name\":\"${pair%=*}\",\"id\":${pair#*=},\"digest\":\"sha256:$(sum "$assets/${pair#*=}")\"}"); done
  (IFS=,; echo "[${entries[*]}]")
}
listing prog=1 BUILD-KEY=2 SHA256SUMS=3 > "$assets/list"
list=$(devb list)
[[ "$(devb read "$list" BUILD-KEY)" == key && -z "$(devb read "$list" nothing)" ]]
devb check "$list" prog
devb fetch "$list" "$work/took" && [[ "$(cat "$work/took/prog")" == prog ]]
! devb check "$(listing prog=1 SHA256SUMS=3)" prog 2>/dev/null || { echo 'dev-build.sh took a dev build without BUILD-KEY' >&2; exit 1; }
echo other > "$assets/4"
! devb check "$(listing prog=4 BUILD-KEY=2 SHA256SUMS=3)" prog 2>/dev/null || { echo 'dev-build.sh took a mix of builds' >&2; exit 1; }
echo replaced > "$assets/1"
! devb fetch "$list" "$work/took2" prog 2>/dev/null || { echo 'dev-build.sh took a file replaced since the plan' >&2; exit 1; }
echo "ok: dev build files"

# release-notes.sh: the entries the previous release's [Unreleased] lacked,
# under their headings; a section named for the version instead of
# [Unreleased]; a fixed line when nothing is new.
cat > "$work/prev.md" <<'MD'
## [Unreleased]

### Installer and launcher

- Old entry,
  two lines.

## [1.0.0] - 2026-01-01

- Released before.
MD
cat > "$work/now.md" <<'MD'
## [Unreleased]

### Command line

- New in the command line.

### Installer and launcher

- Old entry,
  two lines.
- New entry,
  continued.

## [1.0.0] - 2026-01-01

- Released before.
MD
expected='### Command line

- New in the command line.

### Installer and launcher

- New entry,
  continued.'
[[ "$("$here/release-notes.sh" 1.0.1 "$work/now.md" "$work/prev.md")" == "$expected" ]] \
  || { echo 'release-notes.sh: not the new entries' >&2; "$here/release-notes.sh" 1.0.1 "$work/now.md" "$work/prev.md" >&2; exit 1; }
[[ "$("$here/release-notes.sh" 1.0.1 "$work/now.md")" == *'- Old entry,'*'- New entry,'* ]] \
  || { echo 'release-notes.sh: without a previous release, not every entry' >&2; exit 1; }
sed 's/^- Old entry,$/- Old entry, reworded,/' "$work/now.md" > "$work/reworded.md"
[[ "$("$here/release-notes.sh" 1.0.1 "$work/reworded.md" "$work/prev.md")" == *'- Old entry, reworded,'* ]] \
  || { echo 'release-notes.sh: a reworded entry is not new' >&2; exit 1; }
sed 's/^## \[Unreleased\]$/## [1.1.0] - 2026-02-01/' "$work/now.md" > "$work/minor.md"
[[ "$("$here/release-notes.sh" 1.1.0 "$work/minor.md" "$work/prev.md")" == "$expected" ]] \
  || { echo "release-notes.sh: not the version's own section" >&2; exit 1; }
[[ "$("$here/release-notes.sh" 1.0.1 "$work/prev.md" "$work/prev.md")" == 'Nothing new in CHANGELOG.md since the previous release.' ]] \
  || { echo 'release-notes.sh: nothing new, but not said so' >&2; exit 1; }
echo "ok: release notes"

[[ "$(uname -s)" == Darwin ]] || exit 0
# A stand-in program: a script that stops before its version slot.
program() { { printf '#!/bin/sh\necho program\nexit 0\n@@ORCHARD-VERSION-SLOT@@'; head -c 40 /dev/zero; } > "$1"; chmod 755 "$1"; }
dev=$work/dev stage=$work/stage
mkdir -p "$dev" "$stage"
for name in orchard-macos orchard-linux-{x86_64,aarch64}; do program "$dev/$name"; done
codesign --force --sign - "$dev/orchard-macos"
for arch in x86_64 aarch64; do
  rm -rf "${stage:?}"/* && program "$stage/orchard" && mkdir "$stage/applications"
  tar -C "$stage" -czf "$dev/Orchard-linux-$arch.tar.gz" .
done
# The app: Orchard.app, its program orchard, for each kind of Mac and universal.
bundle=Orchard.app exe=orchard zips=(Orchard-macOS-arm64.zip Orchard-macOS-x86_64.zip Orchard-macOS.zip)
rm -rf "${stage:?}"/* && mkdir -p "$stage/$bundle/Contents/MacOS"
program "$stage/$bundle/Contents/MacOS/$exe"
printf '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleExecutable</key><string>%s</string><key>CFBundleShortVersionString</key><string>0.1.0</string><key>CFBundleVersion</key><string>0.1.0</string></dict></plist>\n' "$exe" > "$stage/$bundle/Contents/Info.plist"
codesign --force --sign - --timestamp=none "$stage/$bundle"
for zip in "${zips[@]}"; do
  (cd "$stage" && ditto -c -k --sequesterRsrc --keepParent "$bundle" "$dev/$zip")
done
echo 0123456789abcdef > "$dev/BUILD"
(cd "$dev" && shasum -a 256 ./* | sed 's|  \./|  |' > SHA256SUMS)

"$here/promote.sh" 12.34.56 "$dev" "$work/out" >/dev/null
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

# A changed dev build file is refused.
printf x >> "$dev/orchard-linux-aarch64"
if "$here/promote.sh" 12.34.56 "$dev" "$work/bad" >/dev/null 2>&1; then
  echo 'promote.sh took a file that does not match the checksums' >&2
  exit 1
fi
echo "ok: promote refuses a changed file"
