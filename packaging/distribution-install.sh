#!/bin/sh
# The install.sh a distribution publishes in its releases, so that
#   curl -fsSL https://github.com/OrchardLinux/SYSTEM/releases/latest/download/install.sh | sh
# installs Orchard and then that system: it runs tools' install.sh with
# --system SYSTEM and whatever it was given (--cli: in this terminal;
# --channel stable|edge; --nightly). A template with one placeholder, the
# system's name as `orchard install` takes it (its OrchardLinux repository):
#   sed 's/@SYSTEM@/omarchy-a/' distribution-install.sh > install.sh
set -eu
SYSTEM=@SYSTEM@
TOOLS_SCRIPT=${ORCHARD_TOOLS_SCRIPT:-https://github.com/OrchardLinux/tools/releases/latest/download/install.sh}
command -v curl >/dev/null 2>&1 || { echo 'curl is needed to download Orchard.' >&2; exit 1; }
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
curl -fsSL -o "$work/install.sh" "$TOOLS_SCRIPT" || { echo "Couldn't download Orchard's install.sh." >&2; exit 1; }
sh "$work/install.sh" --system "$SYSTEM" "$@"
