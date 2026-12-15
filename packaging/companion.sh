#!/bin/bash
# The iPad companion as a published tool (crates/runtime/src/companion_asset.rs):
# one file per state of its sources, in the `companion` release, which only
# ever gains files.
#   packaging/companion.sh name [COMMIT]   the file's name for COMMIT's
#                                          companion: orchard-companion-<key>.tar.zst,
#                                          <key> its source key's first 16 digits
#                                          (packaging/build-key.sh --part companion)
#   packaging/companion.sh pack DIR FILE   companion/out (as companion/build.sh
#                                          leaves it) as that file: a tar archive,
#                                          zstd-compressed with long-distance
#                                          matching (the app, the helper and
#                                          Apple's Swift runtime are each there
#                                          more than once, megabytes apart)
#   packaging/companion.sh pin NAME FILE   "NAME BYTES SHA256", what packaging
#                                          writes into the programs
#                                          (packaging/set-companion.sh)
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
case "${1:-}" in
  name)
    key=$("$here/build-key.sh" --part companion "${2:-HEAD}")
    echo "orchard-companion-${key:0:16}.tar.zst" ;;
  pack)
    dir=${2:?usage: companion.sh pack DIR FILE} file=${3:?usage: companion.sh pack DIR FILE}
    [[ -f "$dir/orchard-companion" && -d "$dir/OrchardCompanion.app" ]] || { echo "companion.sh: $dir holds no built companion" >&2; exit 1; }
    command -v zstd >/dev/null || { echo "companion.sh: zstd is needed" >&2; exit 1; }
    entries=()
    while IFS= read -r entry; do entries+=("$entry"); done < <(cd "$dir" && ls -A)
    # Plain paths (no ./), files behind links, no macOS metadata: what
    # orchard's tar reader takes (crates/formats/src/tar.rs).
    COPYFILE_DISABLE=1 tar -C "$dir" --format pax -L --no-xattrs --no-mac-metadata --uid 0 --gid 0 -cf - "${entries[@]}" \
      | zstd -q -19 --long=27 -o "$file" -f
    ls -l "$file" ;;
  pin)
    name=${2:?usage: companion.sh pin NAME FILE} file=${3:?usage: companion.sh pin NAME FILE}
    sum=$({ sha256sum "$file" 2>/dev/null || shasum -a 256 "$file"; } | cut -d' ' -f1)
    echo "$name $(wc -c < "$file" | tr -d ' ') $sum" ;;
  *) echo "usage: companion.sh name [COMMIT] | pack DIR FILE | pin NAME FILE" >&2; exit 1 ;;
esac
