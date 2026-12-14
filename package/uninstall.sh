#!/bin/bash
# Remove the service, its settings, keys and logs. Run with sudo.
set -euo pipefail
cd "$(dirname "$0")"
source common.sh
[[ $EUID -eq 0 ]] || { echo "run with sudo" >&2; exit 1; }
stop_all
rm -rf "${ROOT:?}" "${AGENT_PLIST:?}" "${DAEMON_PLIST:?}" "${SSH_PLIST:?}" "${SSH_HELPER:?}"
for setting in "${NO_RESTART[@]}"; do
    defaults delete "$LOGIN_SETTINGS" "$setting" 2>/dev/null || echo "$setting was not set"
done
restart_login_page
echo "Removed. Also delete $APP_NAME from Screen & System Audio Recording and Accessibility in System Settings."
