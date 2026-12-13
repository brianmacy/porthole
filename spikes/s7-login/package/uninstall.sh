#!/bin/bash
# Remove the S7 agent. Results are moved to the caller's Desktop first.
set -euo pipefail
cd "$(dirname "$0")"
source common.sh
[[ $EUID -eq 0 && -n ${SUDO_UID:-} ]] || { echo "run with sudo" >&2; exit 1; }

for LABEL in "$BUNDLE_ID" "$BUNDLE_ID.lock-test"; do
    if launchctl print "gui/$SUDO_UID/$LABEL" &>/dev/null; then
        launchctl bootout "gui/$SUDO_UID/$LABEL"
    fi
done
if [[ -d $ROOT/out ]]; then
    RESULTS=$(eval echo "~$SUDO_USER")/Desktop/s7-results-$(date +%Y%m%d-%H%M%S)
    mv "$ROOT/out" "$RESULTS"
    chown -R "$SUDO_UID" "$RESULTS"
    chmod 700 "$RESULTS"
    echo "results: $RESULTS"
fi
rm -rf "${ROOT:?}" "${PLIST:?}" "${LOCK_PLIST:?}"
echo "Removed. Also delete $APP_NAME from Screen Recording and Accessibility in System Settings."
