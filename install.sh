#!/bin/sh
# Install Orchard, or replace it with its latest release:
#   curl -fsSL https://github.com/OrchardLinux/tools/releases/latest/download/install.sh | sh
# Orchard is one app: the installer and the launcher in its window, and the
# command line, orchard.
# - macOS: Orchard.app, built for this Mac (Apple silicon or Intel), into
#   ~/Applications (curl sets no quarantine flag, so it opens without
#   Gatekeeper's prompt), and ~/.local/bin/orchard, the command line, as a
#   link into it.
# - Linux with a display: the app's program as ~/.local/bin/orchard, with its
#   desktop entry and icons in ~/.local/share.
# - With --cli, or on Linux without a display: orchard, the command line on
#   its own (no window).
# ~/.local/bin (ORCHARD_BIN names another directory) goes on PATH for new
# terminals (one line in the shell's startup file); on Linux,
# `orchard setup --ask` then offers what this computer lacks for installing
# (in WSL usbipd-win; the window's libraries), asking first. usbmuxd is not
# needed: without it Orchard talks to devices running iOS itself.
# `orchard update` replaces it later, and the app updates itself.
#   sh -s -- --dev              the newest build of main instead of the release
#   sh -s -- --cli              the command line on its own
#   sh -s -- --system ID        then install that system (a distribution's
#                               install.sh passes it): in the window, or with
#                               --cli in this terminal
#   sh -s -- --channel NAME   with --system: which of its channels
set -eu
BUILDS=${ORCHARD_BUILDS_URL:-https://github.com/OrchardLinux/tools/releases/latest/download}
bin=${ORCHARD_BIN:-$HOME/.local/bin}
apps=${ORCHARD_APPLICATIONS:-$HOME/Applications}
share=${XDG_DATA_HOME:-$HOME/.local/share}
dev=
cli=
system=
channel=

say() { printf '%s\n' "$*"; }
fail() { say "$*" >&2; exit 1; }
usage="(--dev, --cli, --system ID, --channel NAME)"
while [ $# -gt 0 ]; do
    case "$1" in
        --dev) dev=1; BUILDS=${ORCHARD_BUILDS_URL:-https://github.com/OrchardLinux/tools/releases/download/dev} ;;
        --cli) cli=1 ;;
        # Distributions' install.sh before the one app passed it.
        --window) ;;
        --system) [ $# -gt 1 ] || fail "--system needs a system's name."; system=$2; shift ;;
        --system=*) system=${1#--system=} ;;
        --channel) [ $# -gt 1 ] || fail "--channel needs a name."; channel=$2; shift ;;
        --channel=*) channel=${1#--channel=} ;;
        *) fail "Unknown option $1 $usage." ;;
    esac
    shift
done
# The system names its channels; the installer knows which it has.
case "$channel" in
    *[!a-z0-9.-]*) fail "--channel takes a channel's name, not $channel." ;;
esac

os=$(uname -s)
case "$os" in
    Darwin)
        # An Intel shell that Rosetta runs is on Apple silicon: the app for it.
        case "$(uname -m)" in
            arm64) arch=arm64 ;;
            x86_64)
                arch=x86_64
                if [ "$(/usr/sbin/sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then arch=arm64; fi ;;
            *) fail "No build for this Mac ($(uname -m))." ;;
        esac ;;
    Linux)
        case "$(uname -m)" in
            x86_64|amd64) arch=x86_64 ;;
            aarch64|arm64) arch=aarch64 ;;
            *) fail "No build for this computer ($(uname -m))." ;;
        esac ;;
    *) fail "No build for $os: macOS and Linux only." ;;
esac
# The app, or the command line on its own.
if [ -z "$cli" ] && [ "$os" = Linux ] && [ -z "${WAYLAND_DISPLAY:-}" ] && [ -z "${DISPLAY:-}" ]; then
    say "No display here: the command line goes in, and installs in this terminal."
    cli=1
fi
case "$os:$cli" in
    Darwin:1) asset=orchard-macos ;;
    Darwin:) asset=Orchard-macOS-$arch.zip ;;
    Linux:1) asset=orchard-linux-$arch ;;
    Linux:) asset=Orchard-linux-$arch.tar.gz ;;
esac
command -v curl >/dev/null 2>&1 || fail 'curl is needed to download it.'
if command -v sha256sum >/dev/null 2>&1; then
    sha256() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum >/dev/null 2>&1; then
    sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }
else
    fail 'sha256sum or shasum is needed to check the download.'
fi

# Whether version $1 is at least $2 ("0.10.0" > "0.9.3").
at_least() {
    [ -n "$1" ] && [ -n "$2" ] && awk -v a="$1" -v b="$2" 'BEGIN {
        n = split(a, x, "."); m = split(b, y, "."); if (m > n) n = m
        for (i = 1; i <= n; i++) { if (x[i] + 0 > y[i] + 0) exit 0; if (x[i] + 0 < y[i] + 0) exit 1 }
        exit 0 }'
}

# Puts $bin on PATH for the login shell's new terminals, once: a line in its
# startup files under the home directory, marked so a rerun finds it. The
# line itself checks PATH first, so a file read twice adds nothing twice.
# Prints the command for this terminal; fails if no file could be written.
MARK="# orchard: its directory on PATH (added by orchard's install.sh)"
on_path() {
    case "$bin" in
        "$HOME"/*) dir="\$HOME/${bin#"$HOME"/}" ;;
        *) dir=$bin ;;
    esac
    shell=$(basename -- "${SHELL:-sh}")
    case "$shell" in
        fish)
            conf=${XDG_CONFIG_HOME:-$HOME/.config}
            case "$conf" in "$HOME"/*) ;; *) conf=$HOME/.config ;; esac
            file=$conf/fish/conf.d/orchard.fish
            if ! grep -qsF "$MARK" "$file"; then
                mkdir -p "$(dirname -- "$file")" || return 1
                printf '%s\ncontains -- "%s" $PATH; or set -gx PATH "%s" $PATH\n' "$MARK" "$dir" "$dir" > "$file" || return 1
            fi
            say "set -gx PATH \"$dir\" \$PATH"
            return 0 ;;
        zsh)
            zdot=${ZDOTDIR:-$HOME}
            case "$zdot" in "$HOME"|"$HOME"/*) ;; *) zdot=$HOME ;; esac
            files="$zdot/.zshrc" ;;
        bash)
            # Terminals on Linux start bash without a login (~/.bashrc); macOS
            # and SSH log in, reading the first of these three.
            login=$HOME/.profile
            for f in "$HOME/.bash_profile" "$HOME/.bash_login"; do
                [ ! -f "$f" ] || { login=$f; break; }
            done
            files="$HOME/.bashrc $login" ;;
        *) files="$HOME/.profile" ;;
    esac
    for file in $files; do
        grep -qsF "$MARK" "$file" && continue
        printf '\n%s\ncase ":$PATH:" in *":%s:"*) ;; *) export PATH="%s:$PATH" ;; esac\n' "$MARK" "$dir" "$dir" >> "$file" || return 1
    done
    say "export PATH=\"$dir:\$PATH\""
}

# $asset into $work, checked against the build's checksums.
download() {
    curl -fsSL -o "$work/SHA256SUMS" "$BUILDS/SHA256SUMS" || fail "Couldn't download the build's checksums."
    curl -fL --progress-bar -o "$work/$asset" "$BUILDS/$asset" || fail "Couldn't download $asset."
    expected=$(awk -v name="$asset" '$2 == name || $2 == "./" name {print $1}' "$work/SHA256SUMS")
    [ -n "$expected" ] || fail "The build lists no $asset."
    [ "$(sha256 "$work/$asset")" = "$expected" ] || fail "$asset does not match the build's checksum; nothing was installed."
}

# $1 as the program $bin/orchard: beside its place first, so that taking it
# is one rename, also while the old one runs.
put_program() {
    mkdir -p "$bin"
    cp "$1" "$bin/.orchard-$$"
    chmod 755 "$bin/.orchard-$$"
    mv -f "$bin/.orchard-$$" "$bin/orchard"
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# What is installed already: as new as the release, or newer (a dev build), it
# stays; --dev always takes the newest build of main.
want=$([ -n "$dev" ] || curl -fsSL "$BUILDS/VERSION" 2>/dev/null || true)
version_of() { "$1" --version 2>/dev/null | awk '{print $2}' || true; }
case "$os:$cli" in
    *:1)
        # The command line on its own; the app's link on macOS is replaced by it.
        have=$([ -x "$bin/orchard" ] && [ ! -L "$bin/orchard" ] && version_of "$bin/orchard" || true) ;;
    Darwin:)
        have=$(/usr/libexec/PlistBuddy -c 'Print CFBundleShortVersionString' "$apps/Orchard.app/Contents/Info.plist" 2>/dev/null || true) ;;
    Linux:)
        # The app's program, if its desktop entry says it is the app.
        have=$(grep -qs '^Exec=.* app$' "$share/applications/orchard.desktop" && [ -x "$bin/orchard" ] && version_of "$bin/orchard" || true) ;;
esac
if [ -z "$dev" ] && at_least "$have" "$want"; then
    say "Orchard $have is installed already (the latest release is $want)."
else
    download
    case "$os:$cli" in
        *:1)
            put_program "$work/$asset"
            say "Installed $("$bin/orchard" --version) in $bin." ;;
        Darwin:)
            mkdir "$work/app"
            ditto -x -k "$work/$asset" "$work/app"
            [ -x "$work/app/Orchard.app/Contents/MacOS/orchard" ] || fail "$asset holds no Orchard.app."
            # Unpacked beside its place, then swapped in by rename: an open
            # Orchard keeps running.
            mkdir -p "$apps"
            rm -rf "$apps/.Orchard.app.new-$$" "$apps/.Orchard.app.old-$$"
            mv "$work/app/Orchard.app" "$apps/.Orchard.app.new-$$"
            [ ! -e "$apps/Orchard.app" ] || mv "$apps/Orchard.app" "$apps/.Orchard.app.old-$$"
            mv "$apps/.Orchard.app.new-$$" "$apps/Orchard.app"
            rm -rf "$apps/.Orchard.app.old-$$"
            # Finder and the Dock show the new icon straight away; they
            # keep the old one cached otherwise.
            touch "$apps/Orchard.app"
            /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$apps/Orchard.app" >/dev/null 2>&1 || true
            say "Installed Orchard in $apps." ;;
        Linux:)
            mkdir "$work/app"
            tar -C "$work/app" -xzf "$work/$asset"
            [ -f "$work/app/orchard" ] || fail "$asset holds no orchard."
            put_program "$work/app/orchard"
            # The menu entry by full path: ~/.local/bin may not be on PATH.
            case "$bin" in
                *" "*) exe="\"$bin/orchard\"" ;;
                *) exe=$bin/orchard ;;
            esac
            mkdir -p "$share/applications" "$share/icons"
            sed "s|^Exec=.*|Exec=$exe app|" "$work/app/applications/orchard.desktop" > "$share/applications/orchard.desktop"
            cp -R "$work/app/icons/hicolor" "$share/icons/"
            say "Installed Orchard as $bin/orchard." ;;
    esac
fi

# The app: the command line is the app's own program, and what the earlier
# scheme (a stamped installer per system, and Orchard, the launcher, beside
# it) left goes.
removed=
case "$os:$cli" in
    Darwin:)
        mkdir -p "$bin"
        ln -s "$apps/Orchard.app/Contents/MacOS/orchard" "$bin/.orchard-$$"
        mv -f "$bin/.orchard-$$" "$bin/orchard"
        for old in "$apps/Orchard Installer.app" "$apps"/Install\ *.app; do
            [ -d "$old" ] || continue
            id=$(/usr/libexec/PlistBuddy -c 'Print CFBundleIdentifier' "$old/Contents/Info.plist" 2>/dev/null || true)
            case "$id" in
                org.orchardlinux.*) rm -rf "$old"; removed="$removed \"$(basename "$old")\"" ;;
            esac
        done ;;
    Linux:)
        if [ -e "$bin/orchard-launcher" ]; then
            rm -f "$bin/orchard-launcher"
            removed="$removed orchard-launcher"
        fi
        rm -f "$share/orchard/version"
        for old in "$share/applications"/install-*.desktop; do
            [ -f "$old" ] || continue
            program=$(sed -n 's/^Exec=//p' "$old" | head -1)
            case "$program" in
                "$bin"/install-*)
                    rm -f "$old" "$program"
                    removed="$removed $(basename "$program")" ;;
            esac
        done
        command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$share/applications" >/dev/null 2>&1 || true ;;
esac
[ -z "$removed" ] || say "Removed what Orchard's earlier install left:$removed; Orchard does all of it now."

case ":$PATH:" in
    *":$bin:"*)
        # Another program of the name earlier on PATH would be run instead.
        found=$(command -v orchard 2>/dev/null || true)
        [ -z "$found" ] || [ "$found" = "$bin/orchard" ] || say "Your shell finds $found first: remove it, or put $bin before it on PATH." ;;
    *)
        if now=$(on_path 2>/dev/null); then
            say "New terminals find orchard; in this one, run: $now"
        else
            say "$bin is not on your PATH: add it, or run $bin/orchard."
        fi ;;
esac
# The launcher this replaces kept its downloaded nightlies, which nothing reads now.
old=${XDG_CACHE_HOME:-$HOME/.cache}/orchard/tooling
[ ! -d "$old" ] || say "The earlier launcher's downloaded nightlies are still in $old; nothing uses them any more."
# What installing on a device needs from this computer, offered before the
# first install (asks on the terminal; never fails this script).
if [ "$os" = Linux ] && "$bin/orchard" setup --help 2>/dev/null | grep -q -- --ask; then
    needs="usbipd"
    [ -n "$cli" ] || needs="$needs window"
    # shellcheck disable=SC2086
    "$bin/orchard" setup --ask $needs || true
fi

# The window opens (with the system named, it offers only that one); in
# the terminal, the system named is installed there.
if [ -z "$system" ] && [ -n "$cli" ]; then
    say "Install a system with: orchard install NAME (omarchy-a, alpine, …)"
    exit 0
fi
# The window takes the system as --system; the terminal by its name.
set --
if [ -n "$system" ]; then
    if [ -n "$cli" ]; then set -- "$system"; else set -- --system "$system"; fi
fi
[ -z "$channel" ] || set -- "$@" --channel "$channel"
opens="Orchard opens${system:+ to install $system}."
case "$os:$cli" in
    Darwin:)
        open "$apps/Orchard.app" --args app "$@"
        say "$opens" ;;
    Linux:)
        # Detached: the window stays when this terminal closes. What it says
        # goes to a file, and a window that ends at once with an error says
        # why here (a missing library, no graphics driver) instead of nothing.
        out=${XDG_CACHE_HOME:-$HOME/.cache}/orchard/logs/window-start.log
        mkdir -p "$(dirname "$out")"
        if command -v setsid >/dev/null 2>&1; then
            setsid "$bin/orchard" app "$@" </dev/null >"$out" 2>&1 &
        else
            nohup "$bin/orchard" app "$@" </dev/null >"$out" 2>&1 &
        fi
        pid=$!
        i=0
        while kill -0 "$pid" 2>/dev/null && [ $i -lt 30 ]; do sleep 0.1; i=$((i + 1)); done
        status=0
        kill -0 "$pid" 2>/dev/null || wait "$pid" || status=$?
        if [ "$status" -ne 0 ]; then
            say "Orchard's window did not open (exit status $status). What it said:" >&2
            tail -n 20 "$out" >&2
            say "All of it is in $out. The same install works in this terminal: orchard install ${system:-NAME}" >&2
            exit 1
        fi
        say "$opens" ;;
    *)
        # The installer asks on the terminal, also when this script came through a pipe.
        if [ -t 0 ] || ! (: </dev/tty) 2>/dev/null; then
            exec "$bin/orchard" install "$@"
        fi
        exec "$bin/orchard" install "$@" </dev/tty ;;
esac
