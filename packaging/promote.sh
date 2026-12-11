#!/bin/bash
# Promotes a build to a release: the same files, with the release's version
# written into every program's version slot (packaging/set-version.sh) and
# into the app's Info.plist, the macOS programs and apps signed again ad hoc
# as packaging signed them, the archives packed again. Nothing is compiled.
# FROM is a dev build's files (or a run's builds) as the release workflow
# publishes them, checked against their SHA256SUMS first; OUT receives the
# release's programs, apps and archives, VERSION and BUILD (the commit the
# programs were compiled from, unchanged). macOS only: codesign, ditto.
#   packaging/promote.sh VERSION FROM OUT
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
version=${1:?usage: promote.sh VERSION FROM OUT} from=${2:?} out=${3:?}
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "promote.sh: unexpected version '$version'" >&2; exit 1; }
# The command line on its own, and the app (its Linux archives and macOS bundle).
programs=(orchard-macos orchard-linux-x86_64 orchard-linux-aarch64)
archives=(Orchard-linux-x86_64.tar.gz Orchard-linux-aarch64.tar.gz)
# One app per kind of Mac, and the universal one for apps from before that split.
apps=(Orchard-macOS-arm64.zip Orchard-macOS-x86_64.zip Orchard-macOS.zip)
files=("${programs[@]}" "${archives[@]}" "${apps[@]}" BUILD)

# Every file, unchanged since its build.
for file in "${files[@]}"; do
  grep -q "  $file\$" "$from/SHA256SUMS" || { echo "promote.sh: $from/SHA256SUMS lacks $file" >&2; exit 1; }
done
(cd "$from" && grep -E "  ($(IFS='|'; echo "${files[*]}"))\$" SHA256SUMS | shasum -a 256 --check --strict --quiet)

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$out"
out=$(cd "$out" && pwd)
export COPYFILE_DISABLE=1  # no AppleDouble files in the archives

for program in "${programs[@]}"; do
  cp "$from/$program" "$out/$program"
  chmod 755 "$out/$program"
  "$here/set-version.sh" "$version" "$out/$program"
done
codesign --force --sign - "$out/orchard-macos"
codesign --verify --strict "$out/orchard-macos"

for archive in "${archives[@]}"; do
  rm -rf "$work/tar" && mkdir "$work/tar"
  tar -C "$work/tar" -xzpf "$from/$archive"
  "$here/set-version.sh" "$version" "$work/tar/orchard"
  tar -C "$work/tar" -czf "$out/$archive" .
done

for zip in "${apps[@]}"; do
  rm -rf "$work/zip" && mkdir "$work/zip"
  ditto -x -k "$from/$zip" "$work/zip"
  app=$(find "$work/zip" -maxdepth 1 -name '*.app' | head -1)
  [[ -d "$app" ]] || { echo "promote.sh: $zip holds no app" >&2; exit 1; }
  exe=$(/usr/libexec/PlistBuddy -c 'Print CFBundleExecutable' "$app/Contents/Info.plist")
  "$here/set-version.sh" "$version" "$app/Contents/MacOS/$exe"
  for key in CFBundleShortVersionString CFBundleVersion; do
    /usr/libexec/PlistBuddy -c "Set :$key $version" "$app/Contents/Info.plist"
  done
  codesign --force --sign - --timestamp=none "$app"
  codesign --verify --strict "$app"
  rm -f "$out/$zip"
  (cd "$work/zip" && ditto -c -k --sequesterRsrc --keepParent "$(basename "$app")" "$out/$zip")
done

cp "$from/BUILD" "$out/BUILD"
printf '%s\n' "$version" > "$out/VERSION"
echo "Promoted $(cat "$from/BUILD") to $version in $out."
