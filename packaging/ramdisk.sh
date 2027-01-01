#!/bin/bash
# The ramdisk route's programs as a published tool
# (crates/runtime/src/ramdisk_asset.rs): one file per state of their sources,
# in the `ramdisk` release, which only ever gains files. As
# packaging/companion.sh for the iPad companion, and apart from it.
#   packaging/ramdisk.sh name [COMMIT]   the file's name for COMMIT's programs:
#                                        orchard-ramdisk-<key>.tar.zst, <key> their
#                                        source key's first 16 digits
#                                        (packaging/build-key.sh --part ramdisk)
#   packaging/ramdisk.sh pack DIR FILE   ramdisk/out (as ramdisk/build.sh leaves
#                                        it) as that file: a zstd-compressed tar
#   packaging/ramdisk.sh pin NAME FILE   "NAME BYTES SHA256", what packaging
#                                        writes into the programs
#                                        (packaging/set-ramdisk.sh)
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
case "${1:-}" in
  name)
    key=$("$here/build-key.sh" --part ramdisk "${2:-HEAD}")
    echo "orchard-ramdisk-${key:0:16}.tar.zst" ;;
  pack)
    dir=${2:?usage: ramdisk.sh pack DIR FILE} file=${3:?usage: ramdisk.sh pack DIR FILE}
    [[ -f "$dir/orchard-ramdisk-starter" && -f "$dir/orchard-ramdisk" && -f "$dir/orchard-resize32" ]] || { echo "ramdisk.sh: $dir holds no built programs" >&2; exit 1; }
    command -v zstd >/dev/null || { echo "ramdisk.sh: zstd is needed" >&2; exit 1; }
    # Plain paths, no macOS metadata: what orchard's tar reader takes
    # (crates/formats/src/tar.rs). The three programs: the 64-bit starter and
    # full program, and the 32-bit chips' orchard-resize32.
    COPYFILE_DISABLE=1 tar -C "$dir" --format pax --no-xattrs --no-mac-metadata --uid 0 --gid 0 -cf - orchard-ramdisk orchard-ramdisk-starter orchard-resize32 \
      | zstd -q -19 -o "$file" -f
    ls -l "$file" ;;
  pin)
    name=${2:?usage: ramdisk.sh pin NAME FILE} file=${3:?usage: ramdisk.sh pin NAME FILE}
    sum=$({ sha256sum "$file" 2>/dev/null || shasum -a 256 "$file"; } | cut -d' ' -f1)
    echo "$name $(wc -c < "$file" | tr -d ' ') $sum" ;;
  *) echo "usage: ramdisk.sh name [COMMIT] | pack DIR FILE | pin NAME FILE" >&2; exit 1 ;;
esac
