#!/bin/sh
# The kernel of an Orchard-installed system, replaced by one built from a
# kernel tree (orchard kernel update). Run as root on the device; ROOT=DIR
# works on a system's root elsewhere.
#
#   update-kernel.sh LAYER WORK   LAYER: the platform layer orchard made with
#                                 the kernel (tar.gz); WORK: an empty
#                                 directory on the root's file system
#
# As an install puts the layer down, with everything else left as it is. If
# the new start-up files can't be made, the old kernel goes back.
set -eu
export PATH="/usr/sbin:/usr/bin:/sbin:/bin${PATH:+:$PATH}"
r=${ROOT:-}
r=${r%/}
layer=$1 work=$2

say() { printf 'orchard-kernel: %s\n' "$*"; }
die() { printf 'orchard-kernel: %s\n' "$*" >&2; exit 1; }

# WORK's files are root's, which the user that made it can't delete.
trap 'rm -rf "${work:?}"' EXIT

entries=$r/usr/lib/orchard/boot-entries
[ -f "$entries" ] && [ -f "$r/etc/orchard/boot-entry" ] || die 'this system was not installed by Orchard'

mkdir "$work/new"
tar -xzf "$layer" -C "$work/new" --no-same-owner
release=
for dir in "$work"/new/usr/lib/modules/*; do
    [ -f "$dir/vmlinuz" ] || continue
    [ -z "$release" ] || die 'the platform layer has more than one kernel'
    release=${dir##*/}
done
[ -n "$release" ] || die 'the platform layer has no kernel'

modules=$r/usr/lib/modules/$release
if command -v pacman > /dev/null && [ -d "$modules" ] && pacman ${r:+--root "$r"} -Qqo "$modules/vmlinuz" > /dev/null 2>&1; then
    die "$release is a package's: update it with the system"
fi

mv "$work/new/usr/lib/modules/$release" "$work/modules"
rmdir "$work/new/usr/lib/modules"
[ ! -d "$modules" ] || mv "$modules" "$work/old"
back() {
    rm -rf "${modules:?}"
    [ ! -d "$work/old" ] || mv "$work/old" "$modules"
    sh "$entries" ${r:+--root "$r"} sync || :
    die "$1: the old kernel is back"
}
mv "$work/modules" "$modules" || back 'could not put the modules in place'
depmod ${r:+-b "$r"} "$release" || back 'depmod failed'
cp -a "$work/new/." "$r/" || back 'could not put the platform files in place'
sh "$entries" ${r:+--root "$r"} sync || back 'could not make the start-up files'
sync
say "$release is in place; it starts with the next restart"
