#!/bin/bash
# Remove the agent, its settings and its log. Run with sudo.
set -euo pipefail
cd "$(dirname "$0")"
source common.sh
[[ $EUID -eq 0 ]] || { echo "run with sudo" >&2; exit 1; }
AGENT=gui/$(stat -f %u /dev/console)/$BUNDLE_ID
if launchctl print "$AGENT" &>/dev/null; then
    launchctl bootout "$AGENT"
fi
rm -rf "${ROOT:?}" "${PLIST:?}"
echo "Removed. Also delete $APP_NAME from Screen & System Audio Recording in System Settings."
