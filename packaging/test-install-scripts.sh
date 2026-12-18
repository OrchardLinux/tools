#!/bin/sh
# The install scripts, run with stand-ins for curl, the published build and
# orchard:
# - a distribution's install.sh (packaging/distribution-install.sh, filled
#   in) runs tools' install.sh with --system and what it was given;
# - tools' install.sh with --cli --system runs `orchard install NAME …`;
# - tools' install.sh puts the app in place (Orchard.app and its link on
#   macOS; program, desktop entry and icons on Linux with a display), removes
#   what the stamped installers left, and opens the window for --system;
# - tools' install.sh puts its directory on PATH for new terminals, once.
#   packaging/test-install-scripts.sh
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin"
sh -n "$here/../install.sh"
sh -n "$here/distribution-install.sh"

# A distribution's install.sh: curl -o FILE URL writes a stand-in for tools'
# install.sh, which records how it was called.
sed 's/@SYSTEM@/omarchy-a/' "$here/distribution-install.sh" > "$work/install.sh"
printf 'printf "tools %%s\\n" "$*" >> "$LOG"\n' > "$work/tools.sh"
printf '#!/bin/sh\nout=; while [ $# -gt 0 ]; do [ "$1" = -o ] && { out=$2; shift; }; shift; done\ncp "$HOME/tools.sh" "$out"\n' > "$work/bin/curl"
chmod 755 "$work/bin/curl"
env -i PATH="$work/bin:/usr/bin:/bin" HOME="$work" LOG="$work/log" sh "$work/install.sh" --cli --channel dev </dev/null
[ "$(cat "$work/log")" = "tools --system omarchy-a --cli --channel dev" ] || { echo "distribution install.sh: got"; cat "$work/log"; exit 1; }
echo "ok: a distribution's install.sh"

# An orchard that records how it was called, says its version and has no
# `setup --ask` to offer.
fake_orchard() {
    printf '#!/bin/sh\ncase "$1" in --version) echo "orchard 9.9.9" ;; setup) ;; *) printf "orchard %%s\\n" "$*" >> "$LOG" ;; esac\n' > "$1"
    chmod 755 "$1"
}

# --cli with a system: an orchard as new as the release is installed
# already, so nothing is downloaded; curl answers only the release's version.
mkdir "$work/cli"
printf '#!/bin/sh\necho 9.9.9\n' > "$work/cli/curl"
chmod 755 "$work/cli/curl"
fresh() {
    rm -rf "$work/home"
    mkdir -p "$work/home/.local/bin"
    fake_orchard "$work/home/.local/bin/orchard"
}
fresh
rm -f "$work/log"
env -i PATH="$work/cli:/usr/bin:/bin" HOME="$work/home" LOG="$work/log" \
    sh "$here/../install.sh" --cli --system omarchy-a --channel dev </dev/null >/dev/null 2>&1
[ "$(cat "$work/log")" = "orchard install omarchy-a --channel dev" ] || { echo "--cli --system: got"; cat "$work/log"; exit 1; }
echo "ok: install.sh --cli --system"

# The app, from a published build in a directory (file:// with the real
# curl), over what the stamped scheme left.
builds=$work/builds
mkdir -p "$builds" "$work/stub"
echo 9.9.9 > "$builds/VERSION"
case "$(uname -s)" in
Darwin)
    app=$work/stage/Orchard.app/Contents
    mkdir -p "$app/MacOS"
    fake_orchard "$app/MacOS/orchard"
    printf '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>org.orchardlinux.orchard</string><key>CFBundleShortVersionString</key><string>9.9.9</string></dict></plist>\n' > "$app/Info.plist"
    # This Mac's own build, as install.sh picks it by uname -m.
    case "$(uname -m)" in arm64) mac=arm64 ;; *) mac=x86_64 ;; esac
    [ "$(/usr/sbin/sysctl -n sysctl.proc_translated 2>/dev/null || true)" != 1 ] || mac=arm64
    (cd "$work/stage" && ditto -c -k --keepParent Orchard.app "$builds/Orchard-macOS-$mac.zip")
    (cd "$builds" && shasum -a 256 "Orchard-macOS-$mac.zip" > SHA256SUMS)
    # `open` records what the window was given.
    printf '#!/bin/sh\nprintf "open %%s\\n" "$*" >> "$LOG"\n' > "$work/stub/open"
    chmod 755 "$work/stub/open"
    old() {  # name, bundle id
        mkdir -p "$work/home/Applications/$1/Contents"
        printf '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>%s</string></dict></plist>\n' "$2" > "$work/home/Applications/$1/Contents/Info.plist"
    }
    rm -rf "$work/home" "$work/log"
    old "Orchard Installer.app" org.orchardlinux.installer
    old "Install Omarchy A.app" org.orchardlinux.install-omarchy-a
    old "Install Something Else.app" com.example.other
    old "Orchard.app" org.orchardlinux.launcher
    env -i PATH="$work/stub:/usr/bin:/bin" HOME="$work/home" LOG="$work/log" ORCHARD_BUILDS_URL="file://$builds" \
        sh "$here/../install.sh" --system omarchy-a </dev/null > "$work/said" 2>&1 || { cat "$work/said"; exit 1; }
    apps=$work/home/Applications
    [ -x "$apps/Orchard.app/Contents/MacOS/orchard" ] || { echo "no Orchard.app"; cat "$work/said"; exit 1; }
    [ "$(readlink "$work/home/.local/bin/orchard")" = "$apps/Orchard.app/Contents/MacOS/orchard" ] || { echo "no link to the app"; exit 1; }
    [ ! -e "$apps/Orchard Installer.app" ] && [ ! -e "$apps/Install Omarchy A.app" ] || { echo "the stamped apps stayed"; ls "$apps"; exit 1; }
    [ -e "$apps/Install Something Else.app" ] || { echo "removed another vendor's app"; exit 1; }
    [ -z "$(ls -A "$apps" | grep '^\.')" ] || { echo "left scratch in Applications:"; ls -A "$apps"; exit 1; }
    [ "$(cat "$work/log")" = "open $apps/Orchard.app --args app --system omarchy-a" ] || { echo "opened: "; cat "$work/log"; exit 1; }
    grep -q 'Removed what Orchard' "$work/said" || { echo "said nothing of the stamped apps"; cat "$work/said"; exit 1; }
    # Without a system named, the window opens to choose one.
    rm -f "$work/log"
    env -i PATH="$work/stub:/usr/bin:/bin" HOME="$work/home" LOG="$work/log" ORCHARD_BUILDS_URL="file://$builds" \
        sh "$here/../install.sh" </dev/null > "$work/said" 2>&1 || { cat "$work/said"; exit 1; }
    [ "$(cat "$work/log")" = "open $apps/Orchard.app --args app" ] || { echo "opened without a system: "; cat "$work/log"; exit 1; }
    echo "ok: install.sh, the app on macOS" ;;
Linux)
    case "$(uname -m)" in x86_64|amd64) arch=x86_64 ;; *) arch=aarch64 ;; esac
    stage=$work/stage
    mkdir -p "$stage/applications" "$stage/icons/hicolor/16x16/apps"
    fake_orchard "$stage/orchard"
    printf '[Desktop Entry]\nName=Orchard\nExec=orchard app\n' > "$stage/applications/orchard.desktop"
    echo png > "$stage/icons/hicolor/16x16/apps/orchard.png"
    tar -C "$stage" -czf "$builds/Orchard-linux-$arch.tar.gz" .
    (cd "$builds" && sha256sum "Orchard-linux-$arch.tar.gz" > SHA256SUMS)
    rm -rf "$work/home" "$work/log"
    bin=$work/home/.local/bin share=$work/home/.local/share
    mkdir -p "$bin" "$share/applications"
    : > "$bin/orchard-launcher"; : > "$bin/install-omarchy-a"
    printf '[Desktop Entry]\nExec=%s\n' "$bin/install-omarchy-a" > "$share/applications/install-omarchy-a.desktop"
    env -i PATH="/usr/bin:/bin" HOME="$work/home" LOG="$work/log" DISPLAY=:0 ORCHARD_BUILDS_URL="file://$builds" \
        sh "$here/../install.sh" --system omarchy-a </dev/null > "$work/said" 2>&1 || { cat "$work/said"; exit 1; }
    [ -x "$bin/orchard" ] || { echo "no orchard"; cat "$work/said"; exit 1; }
    grep -qx "Exec=$bin/orchard app" "$share/applications/orchard.desktop" || { echo "desktop entry:"; cat "$share/applications/orchard.desktop"; exit 1; }
    [ -f "$share/icons/hicolor/16x16/apps/orchard.png" ] || { echo "no icons"; exit 1; }
    [ ! -e "$bin/orchard-launcher" ] && [ ! -e "$bin/install-omarchy-a" ] && [ ! -e "$share/applications/install-omarchy-a.desktop" ] || { echo "the stamped scheme's files stayed"; exit 1; }
    # The window starts detached.
    i=0
    while [ ! -s "$work/log" ] && [ $i -lt 20 ]; do sleep 0.1; i=$((i + 1)); done
    [ "$(cat "$work/log")" = "orchard app --system omarchy-a" ] || { echo "started: "; cat "$work/log"; exit 1; }
    # A window that can't start says why, in the terminal.
    printf '#!/bin/sh\ncase "$1" in --version) echo "orchard 9.9.9" ;; setup) ;; *) echo "error while loading shared libraries: libvulkan.so.1" >&2; exit 127 ;; esac\n' > "$stage/orchard"
    tar -C "$stage" -czf "$builds/Orchard-linux-$arch.tar.gz" .
    (cd "$builds" && sha256sum "Orchard-linux-$arch.tar.gz" > SHA256SUMS)
    rm -f "$bin/orchard"
    if env -i PATH="/usr/bin:/bin" HOME="$work/home" LOG="$work/log" DISPLAY=:0 ORCHARD_BUILDS_URL="file://$builds" \
        sh "$here/../install.sh" --system omarchy-a </dev/null > "$work/said" 2>&1; then
        echo "a window that failed to start passed"; cat "$work/said"; exit 1
    fi
    grep -q 'libvulkan.so.1' "$work/said" && grep -q 'orchard install omarchy-a' "$work/said" || { echo "failed window, said:"; cat "$work/said"; exit 1; }
    echo "ok: install.sh, the app on Linux" ;;
esac

# tools' own install.sh puts ~/.local/bin on PATH for new terminals, once
# (the command line, which is installed already).
cli() {
    login=$1 path=$2
    env -i PATH="$path:$work/cli:/usr/bin:/bin" HOME="$work/home" SHELL="$login" \
        sh "$here/../install.sh" --cli </dev/null > "$work/said" 2>&1 || { cat "$work/said"; exit 1; }
}
once() {
    [ "$(grep -c "added by orchard's install.sh" "$work/home/$1" 2>/dev/null)" = 1 ] || {
        echo "$1: expected the PATH line once"; cat "$work/home/$1" 2>/dev/null; exit 1; }
}
said() { grep -qF "$1" "$work/said" || { echo "expected: $1"; cat "$work/said"; exit 1; }; }

# bash: ~/.bashrc for terminals and ~/.profile for logins; a rerun adds nothing.
fresh
cli /bin/bash ""
once .bashrc; once .profile
said 'New terminals find orchard; in this one, run: export PATH="$HOME/.local/bin:$PATH"'
cli /bin/bash ""
once .bashrc; once .profile
# The line works, and read twice it puts the directory on PATH once.
got=$(env -i PATH=/usr/bin:/bin HOME="$work/home" sh -c '. "$HOME/.profile"; . "$HOME/.bashrc"; command -v orchard; echo "$PATH"')
[ "$got" = "$work/home/.local/bin/orchard
$work/home/.local/bin:/usr/bin:/bin" ] || { echo "the PATH line gave: $got"; exit 1; }
echo "ok: install.sh, bash"
# An existing ~/.bash_profile is what bash logins read instead of ~/.profile.
fresh
: > "$work/home/.bash_profile"
cli /bin/bash ""
once .bash_profile
[ ! -e "$work/home/.profile" ] || { echo "wrote ~/.profile beside ~/.bash_profile"; exit 1; }
# zsh: ~/.zshrc.
fresh
cli /bin/zsh ""; cli /bin/zsh ""
once .zshrc
echo "ok: install.sh, zsh"
# fish: a file of its own in conf.d.
fresh
cli /usr/bin/fish ""; cli /usr/bin/fish ""
once .config/fish/conf.d/orchard.fish
said 'in this one, run: set -gx PATH "$HOME/.local/bin" $PATH'
echo "ok: install.sh, fish"
# Already on PATH: nothing is written.
fresh
cli /bin/bash "$work/home/.local/bin"
[ -z "$(ls -A "$work/home" | grep -v '^\.local$')" ] || { echo "wrote into the home directory although on PATH:"; ls -A "$work/home"; exit 1; }
! grep -q 'New terminals' "$work/said" || { echo "said it changed PATH"; exit 1; }
echo "ok: install.sh, already on PATH"
