#!/bin/bash
# Runs the layout check (App/LayoutCheck.swift) of a simulator build of the
# companion or the in-app installer: check-layout.sh APP BUNDLE-ID. Any simulator
# does, as the check sets every size itself; one already booted is used as it is.
# Prints every problem; fails on any.
set -euo pipefail
app=$1 id=$2
udid() { plutil -extract devices json -o - - | { grep -o '"udid" *: *"[^"]*"' || true; } | head -1 | cut -d'"' -f4; }
device=$(xcrun simctl list devices booted -j | udid)
if [ -z "$device" ]; then
  device=$(xcrun simctl list devices available -j | udid)
  [ -n "$device" ] || { echo 'No iOS simulator available' >&2; exit 1; }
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
