#!/bin/bash
# Runs the layout check (App/LayoutCheck.swift) of a simulator build of the
# companion or the in-app installer: check-layout.sh APP BUNDLE-ID [iOS|tvOS]. Any
# simulator of that system (iOS by default) does, as the check sets every size
# itself; one already booted is used as it is. Prints every problem; fails on any.
set -euo pipefail
app=$1 id=$2 system=${3:-iOS}
# The first simulator of that system in `simctl list devices STATE`.
udid() { xcrun simctl list devices "$1" | awk -v want="$system" '/^-- / { here = ($2 == want) } here' \
  | { grep -oE '[0-9A-F]{8}-([0-9A-F]{4}-){3}[0-9A-F]{12}' || true; } | head -1; }
device=$(udid booted)
if [ -z "$device" ]; then
  device=$(udid available)
  [ -n "$device" ] || { echo "No $system simulator available" >&2; exit 1; }
  echo "Booting simulator $device"
  xcrun simctl boot "$device"
  trap 'xcrun simctl shutdown "$device"' EXIT
fi
xcrun simctl bootstatus "$device" -b >/dev/null
xcrun simctl install "$device" "$app"
# ORCHARD_LAYOUT_SHOTS=DIR: also a picture of every screen at every upright size there.
[ -z "${ORCHARD_LAYOUT_SHOTS:-}" ] || { mkdir -p "$ORCHARD_LAYOUT_SHOTS"; export SIMCTL_CHILD_ORCHARD_LAYOUT_SHOTS=$ORCHARD_LAYOUT_SHOTS; }
log=$(SIMCTL_CHILD_ORCHARD_LAYOUT_CHECK=1 xcrun simctl launch --console --terminate-running-process "$device" "$id" 2>&1)
echo "$log" | grep '^LAYOUT' || { echo "$log" | tail -20; exit 1; }
echo "$log" | grep -qx 'LAYOUT OK'
