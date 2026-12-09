#!/bin/sh
# A development kernel beside an Orchard-installed system's own (orchard kernel
# add, remove, list), started with `orchard launch --entry dev-TOKEN-RELEASE`.
# Run as root on the device; ROOT=DIR works on a system's root elsewhere.
#
# It stays out of boot-entries' way (docs/boot-contract.md) on purpose:
#   - its files are under /boot/TOKEN-dev/RELEASE/, not /boot/TOKEN/, so
#     `boot-entries sync` never takes its entry for the system's own;
#   - its entry is dev-TOKEN-RELEASE.conf: loader.conf's `default TOKEN-*`
#     never picks it, and its sort-key (the system's, then -dev) lists it
#     after the system's entries, which stay the default and the fallback;
#   - its modules directory /usr/lib/modules/RELEASE has no vmlinuz and is
#     marked .orchard-dev, so sync and prune leave it, and a release that a
#     package installed (no mark) is never written over.
#
#   dev-kernel.sh add RELEASE STAGE   STAGE: modules/RELEASE/, linux, and
#                                     optionally initrd, devicetree, options
#   dev-kernel.sh remove RELEASE
#   dev-kernel.sh list
set -eu
export PATH="/usr/sbin:/usr/bin:/sbin:/bin${PATH:+:$PATH}"
r=${ROOT:-}
r=${r%/}
modules=$r/usr/lib/modules
config=$r/etc/orchard/boot-entry
MARK=.orchard-dev

say() { printf 'orchard-kernel: %s\n' "$*"; }
die() { printf 'orchard-kernel: %s\n' "$*" >&2; exit 1; }

load() {
    token='' title='' sort_key='' options=''
    [ -f "$config" ] || die 'this system was not installed by Orchard (no /etc/orchard/boot-entry)'
    while IFS= read -r line || [ -n "$line" ]; do
        case $line in
            token=*) token=${line#token=} ;;
            title=*) title=${line#title=} ;;
            sort_key=*) sort_key=${line#sort_key=} ;;
            options=*) options=${line#options=} ;;
        esac
    done < "$config"
    case $token in ''|*[!A-Za-z0-9._-]*) die "$config: no usable token" ;; esac
    [ -n "$title" ] || title=$token
    [ -n "$sort_key" ] || sort_key=$token
}

find_boot() {
    boot=$r/boot
    [ -z "$r" ] || return 0
    if ! awk '$5 == "/boot" {found = 1} END {exit !found}' /proc/self/mountinfo 2> /dev/null &&
        awk '!/^[ \t]*#/ && $2 == "/boot" {found = 1} END {exit !found}' /etc/fstab 2> /dev/null; then
        mount /boot || die 'could not mount /boot as /etc/fstab names it'
    fi
}

check_release() {
    case $1 in ''|.*|*[!A-Za-z0-9._+-]*) die "$1 is not a kernel release" ;; esac
}

running() {
    [ -z "$r" ] || return 1
    [ "$(uname -r)" = "$1" ]
}

# The system's own entry (its files under /TOKEN/): what a development entry
# starts with unless it brings its own (initrd, device tree, splash).
system_entry() {
    s_initrd='' s_dtb='' s_splash=''
    for entry in "$boot"/loader/entries/"$token"-*.conf; do
        [ -f "$entry" ] || continue
        e_linux='' e_initrd='' e_dtb=''
        while read -r key value || [ -n "$key" ]; do
            case $key in
                linux) e_linux=$value ;;
                initrd) e_initrd=$value ;;
                devicetree) e_dtb=$value ;;
            esac
        done < "$entry"
        case $e_linux in "/$token/"*) ;; *) continue ;; esac
        s_initrd=$boot$e_initrd
        s_dtb=$boot$e_dtb
        s_splash=$boot${e_linux%/linux}/splash
        return 0
    done
    die "no boot entry of this system ($token) in $boot/loader/entries"
}

architecture() {
    magic=$(od -An -tx1 -j 36 -N 4 "$1" 2> /dev/null | tr -d ' \n')
    if [ "$magic" = 18286f01 ]; then echo arm; else echo aa64; fi
}

put() {
    cp "$1" "$2.new"
    mv -f "$2.new" "$2"
}

add() {
    release=$1 stage=$2
    check_release "$release"
    [ -d "$stage/modules/$release" ] || die "$stage/modules/$release: no modules"
    [ -f "$stage/linux" ] || die "$stage/linux: no kernel"
    if [ -e "$modules/$release" ] && [ ! -e "$modules/$release/$MARK" ]; then
        die "$release is the release of a kernel this system installed itself; its modules stay. Build yours with another release (CONFIG_LOCALVERSION)"
    fi
    ! running "$release" || die "$release is running: start the system's own entry first, or build with another release"
    load
    find_boot
    system_entry
    initrd=$stage/initrd dtb=$stage/devicetree
    [ -f "$initrd" ] || initrd=$s_initrd
    [ -f "$dtb" ] || dtb=$s_dtb
    [ -f "$initrd" ] || die "no initrd: $initrd"
    [ -f "$dtb" ] || die "no device tree: $dtb"
    extra=''
    [ ! -f "$stage/options" ] || extra=$(cat "$stage/options")

    rm -rf "${modules:?}/$release.new"
    mv "$stage/modules/$release" "$modules/$release.new" 2> /dev/null || cp -R "$stage/modules/$release" "$modules/$release.new"
    rm -f "$modules/$release.new/vmlinuz"
    chown -R 0:0 "$modules/$release.new" 2> /dev/null || true
    : > "$modules/$release.new/$MARK"
    rm -rf "${modules:?}/$release"
    mv "$modules/$release.new" "$modules/$release"
    if command -v depmod > /dev/null 2>&1; then
        depmod -a -b "${r:-/}" "$release" || die "depmod failed for $release"
    fi

    name=${dtb##*/}
    directory=$boot/$token-dev/$release
    mkdir -p "$directory" "$boot/loader/entries"
    put "$stage/linux" "$directory/linux"
    put "$initrd" "$directory/initrd"
    put "$dtb" "$directory/$name"
    if [ -f "$s_splash" ]; then put "$s_splash" "$directory/splash"; else rm -f "$directory/splash"; fi
    id=dev-$token-$release
    printf 'title %s (%s)\nversion %s\nsort-key %s-dev\nlinux /%s-dev/%s/linux\ninitrd /%s-dev/%s/initrd\ndevicetree /%s-dev/%s/%s\noptions %s\narchitecture %s\n' \
        "$title" "$release" "$release" "$sort_key" "$token" "$release" "$token" "$release" \
        "$token" "$release" "$name" "$options${extra:+ $extra}" "$(architecture "$directory/linux")" > "$boot/loader/entries/$id.conf.new"
    mv -f "$boot/loader/entries/$id.conf.new" "$boot/loader/entries/$id.conf"
    sync
    say "entry $id"
}

remove() {
    release=$1
    check_release "$release"
    ! running "$release" || die "$release is running: start the system's own entry first"
    load
    find_boot
    id=dev-$token-$release
    found=
    if [ -f "$boot/loader/entries/$id.conf" ]; then
        rm -f "$boot/loader/entries/$id.conf"
        found=1
    fi
    if [ -d "$boot/$token-dev/$release" ]; then
        rm -rf "${boot:?}/$token-dev/$release"
        rmdir "$boot/$token-dev" 2> /dev/null || true
        found=1
    fi
    if [ -e "$modules/$release/$MARK" ]; then
        rm -rf "${modules:?}/$release"
        found=1
    elif [ -e "$modules/$release" ]; then
        say "kept $modules/$release: not one of these entries' modules"
    fi
    [ -n "$found" ] || die "no development entry $id"
    sync
    say "removed $id"
}

list() {
    load
    find_boot
    for entry in "$boot"/loader/entries/dev-"$token"-*.conf; do
        [ -f "$entry" ] || continue
        id=${entry##*/}
        id=${id%.conf}
        printf '%s %s\n' "$id" "${id#dev-"$token"-}"
    done
}

case ${1:-} in
    add) [ $# -eq 3 ] || die 'usage: dev-kernel.sh add RELEASE STAGE'; add "$2" "$3" ;;
    remove) [ $# -eq 2 ] || die 'usage: dev-kernel.sh remove RELEASE'; remove "$2" ;;
    list) list ;;
    *) die 'usage: dev-kernel.sh add RELEASE STAGE | remove RELEASE | list' ;;
esac
