#!/bin/bash
# The build key of a commit: a hash of everything the published files are
# built from, without the workspace's version. The dev build records it
# (BUILD-KEY); a release whose key is the dev build's promotes that dev build's
# files instead of building them again (.github/workflows/release.yml).
#
# What counts: the sources, the vendored crates, the iPad companion, the
# packaging and install scripts, the toolchain and the workflow that builds
# them (its commands and settings). Not the version: a version pull request
# changes only Cargo.toml's version, the workspace crates' versions in
# Cargo.lock and CHANGELOG.md, and none of them reaches a built file except
# through the version slot that promotion writes (packaging/set-version.sh).
# Not docs, the changelog or the other notes either.
#
# Two parts have keys of their own, so that a main run builds only what
# changed:
# - programs: what the compiled programs and the app bundles are made of
#   (the sources, the vendored crates, the toolchain, the build and bundle
#   scripts, the icons, the companion, whose pin packaging writes into
#   them, and of the workflow its env block and build steps, from the Mac
#   job's "The macOS programs" to the dev job's "Take the dev build's programs", less comments and blank
#   lines). The same as the dev build's (PROGRAMS-KEY): its programs are
#   published again instead of compiled. Not the install scripts, the rest
#   of the workflow or the tests: those reach no program.
# - companion: what the iPad companion is built from (companion/, with the
#   pinned resize-apfs commit and Xcode in its build.sh, the fonts it
#   carries and its packing). Its first 16 digits name the published file
#   (orchard-companion-<key>.tar.zst), built once per key.
# - ramdisk: what the ramdisk route's programs are built from (ramdisk/),
#   published the same way (orchard-ramdisk-<key>.tar.zst), built once per key.
# The programs key covers the companion's and the ramdisk programs', so a build key names exactly one
# companion.
#   packaging/build-key.sh [--part all|programs|companion|ramdisk] [COMMIT]   default: all, HEAD
set -euo pipefail
cd "$(dirname "$0")/.."
part=all
if [[ "${1:-}" == --part ]]; then
  part=${2:?--part needs all, programs, companion or ramdisk}
  shift 2
fi
commit=${1:-HEAD}
manifests=1
case $part in
  all) paths=(crates vendor companion ramdisk packaging install.sh rust-toolchain.toml .github/workflows/release.yml) ;;
  programs) paths=(crates vendor companion ramdisk rust-toolchain.toml packaging/build-key.sh packaging/ci-build.sh
                   packaging/build-macos.sh packaging/package-linux.sh packaging/set-companion.sh
                   packaging/companion.sh packaging/set-ramdisk.sh packaging/ramdisk.sh packaging/icons packaging/omarchy-a-wordmark.svg) ;;
  companion) paths=(companion crates/app/assets/fonts packaging/companion.sh); manifests= ;;
  # The ramdisk route's programs (ramdisk/build.sh): theirs alone, so a change
  # to anything else builds no new ones.
  ramdisk) paths=(ramdisk packaging/ramdisk.sh); manifests= ;;
  *) echo "build-key.sh: no part $part (all, programs, companion or ramdisk)" >&2; exit 1 ;;
esac
git rev-parse --verify --quiet "$commit^{commit}" >/dev/null || { echo "build-key.sh: no commit $commit" >&2; exit 1; }
[[ -n "$(git ls-tree -r --name-only "$commit" -- crates | head -1)" ]] || { echo "build-key.sh: $commit has no sources" >&2; exit 1; }
{
  if [[ $part == all ]]; then echo 'orchard tools build key 1'; else echo "orchard tools $part key 1"; fi
  # Every file by its blob hash and mode.
  git ls-tree -r "$commit" -- "${paths[@]}"
  if [[ $part == programs ]]; then
    git show "$commit:.github/workflows/release.yml" | awk '
      /^env:/ || /^      # ---- The macOS programs ----$/ { on = 1; seen++ }
      /^jobs:/ || /- name: Take the dev build.s programs$/ { on = 0 }
      on && !/^[[:space:]]*(#|$)/ { print }
      END { if (seen != 2) { print "build-key.sh: the workflow has no env block or no macOS programs part" > "/dev/stderr"; exit 1 } }'
  fi
  if [[ -n $manifests ]]; then
    # The manifests, less the workspace's version and the workspace crates'.
    git show "$commit:Cargo.toml" | sed '/^\[workspace\.package\]/,/^\[/{/^version = /d;}'
    git show "$commit:Cargo.lock" | awk '
      /^\[\[package\]\]/ { name = "" }
      /^name = / { name = $3 }
      /^version = / && name ~ /^"orchard-/ { next }
      { print }'
  fi
} | { sha256sum 2>/dev/null || shasum -a 256; } | cut -c1-40
