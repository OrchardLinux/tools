#!/bin/sh
# A development kernel beside an Orchard-installed system's own (orchard kernel
# add, remove, list), started with `orchard launch --entry dev-TOKEN-RELEASE`.
# Run as root on the device; ROOT=DIR works on a system's root elsewhere
# (its proc/cmdline standing in for /proc/cmdline).
#
# A system an older installer made has no /etc/orchard/boot-entry: it is
# derived from the system's entry on the boot partition and written once,
# as boot-entries does. The entry keeps the board's device tree file name
# (m1n1 lists only *-BOARD.dtb) and is checked against m1n1's rules before
# it is kept, so `orchard launch --entry` finds it.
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
#   dev-kernel.sh add RELEASE STAGE   STAGE: modules/RELEASE/, linux, initrd,
#                                     and optionally devicetree, options;
#                                     it leaves the entry's id in STAGE/entry
#   dev-kernel.sh remove RELEASE
#   dev-kernel.sh list
#   dev-kernel.sh template            the initrd orchard kernel add makes
#                                     STAGE/initrd from (any user)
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
    token='' title='' sort_key='' devicetree='' options=''
    if [ -f "$config" ]; then
        while IFS= read -r line || [ -n "$line" ]; do
            case $line in
                token=*) token=${line#token=} ;;
                title=*) title=${line#title=} ;;
                sort_key=*) sort_key=${line#sort_key=} ;;
                devicetree=*) devicetree=${line#devicetree=} ;;
                options=*) options=${line#options=} ;;
            esac
        done < "$config"
    else
        derive
    fi
    case $token in ''|*[!A-Za-z0-9._-]*) die "$config: no usable token" ;; esac
    [ -n "$title" ] || title=$token
    [ -n "$sort_key" ] || sort_key=$token
}

# The fields of one BLS entry file.
read_entry() {
    e_title='' e_sort='' e_version='' e_linux='' e_initrd='' e_dtb='' e_options='' e_arch=''
    while read -r key value || [ -n "$key" ]; do
        case $key in
            title) e_title=$value ;;
            sort-key) e_sort=$value ;;
            version) e_version=$value ;;
            linux) e_linux=$value ;;
            initrd) [ -n "$e_initrd" ] || e_initrd=$value ;;
            devicetree) e_dtb=$value ;;
            options) e_options=$value ;;
            architecture) e_arch=$value ;;
        esac
    done < "$1"
}

# A system an older installer made has no /etc/orchard/boot-entry. Its entry
# on the boot partition, the one whose root=PARTUUID= the running kernel was
# started with, holds the same, as boot-entries derives it
# (docs/boot-contract.md); the file is written from it once, as boot-entries
# would.
derive() {
    found=
    set -f
    # shellcheck disable=SC2013  # words, not lines
    for word in $(cat "$r/proc/cmdline" 2> /dev/null); do
        case $word in root=PARTUUID=*) found=${word#root=PARTUUID=} ;; esac
    done
    set +f
    [ -n "$found" ] || die 'no /etc/orchard/boot-entry, and the kernel command line has no root=PARTUUID= to find this system'"'"'s entry by'
    for entry in "$boot"/loader/entries/*.conf; do
        [ -f "$entry" ] || continue
        case ${entry##*/} in dev-*) continue ;; esac
        read_entry "$entry"
        case " $e_options " in *" root=PARTUUID=$found "*) ;; *) continue ;; esac
        # TOKEN-VERSION.conf, with its files under /TOKEN/VERSION/.
        token=${entry##*/}
        token=${token%.conf}
        [ -n "$e_version" ] && [ "$token" != "${token%-"$e_version"}" ] || continue
        token=${token%-"$e_version"}
        [ "$e_linux" = "/$token/$e_version/linux" ] || continue
        title=$e_title sort_key=$e_sort devicetree=${e_dtb##*/} options=$e_options
        boot_partuuid=$(awk '!/^[ \t]*#/ && $2 == "/boot" && $1 ~ /^PARTUUID=/ {sub(/^PARTUUID=/, "", $1); print $1; exit}' \
            "$r/etc/fstab" 2> /dev/null || true)
        mkdir -p "${config%/*}"
        {
            echo "# This system's boot entry: read by /usr/lib/orchard/boot-entries (docs/boot-contract.md)."
            printf 'token=%s\ntitle=%s\nsort_key=%s\ndevicetree=%s\noptions=%s\nboot_partuuid=%s\n' \
                "$token" "$title" "$sort_key" "$devicetree" "$options" "$boot_partuuid"
        } > "$config.new"
        mv -f "$config.new" "$config"
        say "this system had no /etc/orchard/boot-entry (an older installer's): wrote it from its entry ${entry##*/}"
        return 0
    done
    die "no /etc/orchard/boot-entry, and no entry in $boot/loader/entries starts this system (root=PARTUUID=$found): it was not installed by Orchard"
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
# starts with unless it brings its own (device tree, splash), and
# what m1n1 boots on this board (its kernel's architecture, its device tree).
system_entry() {
    for entry in "$boot"/loader/entries/"$token"-*.conf; do
        [ -f "$entry" ] || continue
        read_entry "$entry"
        case $e_linux in "/$token/"*) ;; *) continue ;; esac
        s_linux=$boot$e_linux
        s_dtb=$boot$e_dtb
        s_splash=$boot${e_linux%/linux}/splash
        s_version=${e_linux%/linux}
        s_version=${s_version##*/}
        return 0
    done
    die "no boot entry of this system ($token) in $boot/loader/entries"
}

bytes() { od -An -tx1 -j "$2" -N "$3" "$1" 2> /dev/null | tr -d ' \n'; }

architecture() {
    if [ "$(bytes "$1" 36 4)" = 18286f01 ]; then echo arm; else echo aa64; fi
}

# The root=PARTUUID= m1n1 takes from options: the last one.
root_of() {
    root_found=
    set -f
    for word in $1; do
        case $word in root=PARTUUID=*) root_found=${word#root=PARTUUID=} ;; esac
    done
    set +f
    printf '%s' "$root_found"
}

lower() { printf '%s' "$1" | tr '[:upper:]' '[:lower:]'; }

# The entry files m1n1 reads (*.conf, any case, not hidden: * skips
# those), and NAME, one per line.
entry_files() {
    for f in "$boot"/loader/entries/*; do
        [ -f "$f" ] || continue
        case $(lower "${f##*/}") in *.conf) printf '%s\n' "${f##*/}" ;; esac
    done
    printf '%s\n' "$1"
}

# Deletes a file or directory tree if it is there; every caller passes a
# path whose variables are guarded with ${…:?}.
drop() {
    if [ -e "${1:?}" ] || [ -L "${1:?}" ]; then rm -r -- "${1:?}"; fi
}

put() {
    cp "$1" "$2.new"
    mv -f "$2.new" "$2"
}

# Checks the entry file FILE, to be /loader/entries/ID.conf, as m1n1 checks
# entries before it lists them as bootable (OrchardLinux/m1n1
# rust/src/bls.rs: read_entries, entry_id, check). BOARD is this board's
# name in device tree file names (*-BOARD.dtb), ARCH what this system's m1n1
# boots, ROOT this system's root PARTUUID. The problems are in $problems.
verify() {
    file=$1 id=$2 board=$3 arch=$4 root_want=$5
    problems=''
    # m1n1 takes a +LEFT[-DONE] boot counter off the file name: the id
    # `orchard launch --entry` is given must survive that.
    case $id in *+*)
        counter=${id##*+}
        left=${counter%%-*}
        case $counter in *-*) done_=${counter#*-} ;; *) done_=0 ;; esac
        case $left in ''|*[!0-9]*) ;; *)
            case $done_ in ''|*[!0-9]*) ;; *) problems="$problems
  - m1n1 reads the end of $id.conf (+$counter) as a boot counter: build with a release that does not end in +DIGITS" ;; esac ;;
        esac ;;
    esac
    # It reads only the first 64 entry files, in byte order.
    position=$(entry_files "$id.conf" | LC_ALL=C sort -u | grep -nxF "$id.conf" | cut -d: -f1)
    [ "${position:-1}" -le 64 ] || problems="$problems
  - it is entry file $position in $boot/loader/entries; m1n1 reads only the first 64"
    [ "$(wc -c < "$file")" -le 65536 ] || problems="$problems
  - the entry file is larger than 64 KiB"
    read_entry "$file"
    n_linux=0 n_dtb=0 initrds=''
    while read -r key value || [ -n "$key" ]; do
        case $key in
            linux) n_linux=$((n_linux + 1)) ;;
            devicetree) n_dtb=$((n_dtb + 1)) ;;
            initrd) initrds="$initrds $value" ;;
            devicetree-overlay|efi|uki) problems="$problems
  - $key is not supported" ;;
        esac
    done < "$file"
    [ "$n_linux" -eq 1 ] || problems="$problems
  - needs exactly one linux"
    [ "$n_dtb" -eq 1 ] || problems="$problems
  - needs exactly one devicetree"
    [ -z "$e_arch" ] || [ "$(lower "$e_arch")" = "$arch" ] || problems="$problems
  - architecture is $e_arch, and this system's m1n1 boots $arch"
    # Paths are absolute on the boot partition, without empty, . or .. parts.
    set -f
    for path in "$e_linux" "$e_dtb" $initrds; do
        case "$path/" in
            *//*|*/./*|*/../*|[!/]*) problems="$problems
  - $path: not an absolute path" ;;
            *) [ -f "$boot$path" ] || problems="$problems
  - $path: missing" ;;
        esac
    done
    set +f
    if [ -f "$boot$e_linux" ]; then
        case $arch in
            arm) [ "$(bytes "$boot$e_linux" 36 4)" = 18286f01 ] || problems="$problems
  - $e_linux: not a 32-bit zImage, which this system boots" ;;
            *) [ "$(bytes "$boot$e_linux" 0 2)" = 1f8b ] || [ "$(bytes "$boot$e_linux" 56 4)" = 41524d64 ] || problems="$problems
  - $e_linux: not an arm64 Image, which this system boots" ;;
        esac
    fi
    if [ -f "$boot$e_dtb" ] && [ "$(bytes "$boot$e_dtb" 0 4)" != d00dfeed ]; then
        problems="$problems
  - $e_dtb: not a device tree"
    fi
    case $(lower "${e_dtb##*/}") in *-"$board".dtb) ;; *) problems="$problems
  - devicetree ${e_dtb##*/} is not for this board: m1n1 lists only *-$board.dtb" ;; esac
    options_root=$(root_of "$e_options")
    if [ -z "$options_root" ]; then
        problems="$problems
  - options lack root=PARTUUID="
    elif [ "$(lower "$options_root")" != "$(lower "$root_want")" ]; then
        problems="$problems
  - options name root=PARTUUID=$options_root, not this system's root ($root_want)"
    fi
    if [ "$arch" = arm ]; then
        [ "$(printf '%s' "$e_options" | wc -c)" -le 1023 ] || problems="$problems
  - options are longer than 1023 bytes (the 32-bit kernel command line)"
        [ "$(printf '/loader/entries/%s.conf' "$id" | wc -c)" -le 512 ] || problems="$problems
  - the entry path is longer than 512 bytes"
    fi
    [ -z "$problems" ]
}

# The word the entry's title gets after the system's: the development
# kernel's own part of RELEASE, without the upstream version and the system
# kernel's (SYSTEM's) local version, starting with dev: 7.3.0-rc1-dev-flip2-
# orchard-apple-16k beside 7.2.0-orchard-apple-16k is dev-flip2. The full
# release is the entry's version, which the list shows anyway.
short() {
    upstream='s/^[0-9][0-9]*\(\.[0-9][0-9]*\)*\(-rc[0-9][0-9]*\)*//; s/^[-._+]//'
    rest=$(printf '%s' "$1" | sed "$upstream")
    own=$(printf '%s' "$2" | sed "$upstream")
    if [ -n "$own" ]; then
        if [ "$rest" = "$own" ]; then rest=''; else rest=${rest%-"$own"}; fi
    fi
    case $rest in orchard*) rest='' ;; *-orchard*) rest=${rest%%-orchard*} ;; esac
    case $rest in '') echo dev ;; dev*) echo "$rest" ;; *) echo "dev-$rest" ;; esac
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
    find_boot
    load
    system_entry
    s_arch=$(architecture "$s_linux")
    root_want=$(root_of "$options")
    initrd=$stage/initrd dtb=$stage/devicetree
    # Never the system's own initrd: it holds only its own kernel's modules,
    # so a kernel of another release whose root driver is a module would
    # wait for its root for ever (OrchardLinux/orchard#914).
    [ -f "$initrd" ] || die "no initrd for $release in $stage: the system's own holds only its own kernel's modules"
    [ -f "$dtb" ] || dtb=$s_dtb
    [ -f "$dtb" ] || die "no device tree: $dtb"
    # The device tree keeps the board's file name, as the system's own entry
    # has it: m1n1 lists an entry only if its devicetree is *-BOARD.dtb.
    name=$devicetree
    [ -n "$name" ] || name=${s_dtb##*/}
    case $name in *-?*.[dD][tT][bB]) ;; *) die "this system's device tree ($name) is not named *-BOARD.dtb, as m1n1 needs" ;; esac
    board=${name%.*}
    board=$(lower "${board##*-}")
    extra=''
    [ ! -f "$stage/options" ] || extra=$(cat "$stage/options")

    drop "${modules:?}/${release:?}.new"
    mv "$stage/modules/$release" "$modules/$release.new" 2> /dev/null || cp -R "$stage/modules/$release" "$modules/$release.new"
    drop "${modules:?}/${release:?}.new/vmlinuz"
    chown -R 0:0 "$modules/$release.new" 2> /dev/null || true
    : > "$modules/$release.new/$MARK"
    drop "${modules:?}/${release:?}"
    mv "$modules/$release.new" "$modules/$release"
    if command -v depmod > /dev/null 2>&1; then
        depmod -a -b "${r:-/}" "$release" || die "depmod failed for $release"
    fi

    directory=$boot/$token-dev/$release
    mkdir -p "$directory" "$boot/loader/entries"
    put "$stage/linux" "$directory/linux"
    put "$initrd" "$directory/initrd"
    for old in "${boot:?}/${token:?}-dev/${release:?}"/*; do
        case ${old##*/} in linux|initrd|splash) ;; *) drop "${old:?}" ;; esac
    done
    put "$dtb" "$directory/$name"
    if [ -f "$s_splash" ]; then put "$s_splash" "$directory/splash"; else drop "${boot:?}/${token:?}-dev/${release:?}/splash"; fi
    id=dev-$token-$release
    entry=$boot/loader/entries/$id.conf
    printf 'title %s %s\nversion %s\nsort-key %s-dev\nlinux /%s-dev/%s/linux\ninitrd /%s-dev/%s/initrd\ndevicetree /%s-dev/%s/%s\noptions %s\narchitecture %s\n' \
        "$title" "$(short "$release" "$s_version")" "$release" "$sort_key" "$token" "$release" "$token" "$release" \
        "$token" "$release" "$name" "$options${extra:+ $extra}" "$(architecture "$directory/linux")" > "$entry.new"
    if ! verify "$entry.new" "$id" "$board" "$s_arch" "$root_want"; then
        drop "${boot:?}/loader/entries/${id:?}.conf.new"
        drop "${boot:?}/loader/entries/${id:?}.conf"
        drop "${boot:?}/${token:?}-dev/${release:?}"
        rmdir "$boot/$token-dev" 2> /dev/null || true
        drop "${modules:?}/${release:?}"
        die "m1n1 would not list or boot $id, so it was taken off again:$problems"
    fi
    mv -f "$entry.new" "$entry"
    sync
    # For orchard kernel add: the id to start with (the stage is the caller's).
    printf '%s\n' "$id" > "$stage/entry" 2> /dev/null || true
    say "entry $id"
}

remove() {
    release=$1
    check_release "$release"
    ! running "$release" || die "$release is running: start the system's own entry first"
    find_boot
    load
    id=dev-$token-$release
    found=
    if [ -f "$boot/loader/entries/$id.conf" ]; then
        drop "${boot:?}/loader/entries/${id:?}.conf"
        found=1
    fi
    if [ -d "$boot/$token-dev/$release" ]; then
        drop "${boot:?}/${token:?}-dev/${release:?}"
        rmdir "$boot/$token-dev" 2> /dev/null || true
        found=1
    fi
    if [ -e "$modules/$release/$MARK" ]; then
        drop "${modules:?}/${release:?}"
        found=1
    elif [ -e "$modules/$release" ]; then
        say "kept $modules/$release: not one of these entries' modules"
    fi
    [ -n "$found" ] || die "no development entry $id"
    sync
    say "removed $id"
}

# The initrd of one of the system's own kernels, readable by anyone
# (/usr/lib/modules/RELEASE/initrd, as orchard's platform layer installs it):
# orchard kernel add makes a development kernel's initrd from it. The running
# kernel's if it is the system's own, else the last one's.
template() {
    found=
    for dir in "$modules"/*; do
        own "${dir##*/}" && found=$dir/initrd
    done
    if [ -z "$r" ] && own "$(uname -r)"; then found=$modules/$(uname -r)/initrd; fi
    [ -n "$found" ] || die "no kernel of this system has its initrd in $modules"
    printf '%s\n' "$found"
}

own() {
    [ -f "$modules/$1/vmlinuz" ] && [ -f "$modules/$1/initrd" ] && [ ! -e "$modules/$1/$MARK" ]
}

list() {
    find_boot
    load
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
    template) template ;;
    *) die 'usage: dev-kernel.sh add RELEASE STAGE | remove RELEASE | list | template' ;;
esac
