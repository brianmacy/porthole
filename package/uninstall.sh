#!/bin/bash
# Remove the service, its user, settings, keys and logs. Run with sudo.
set -euo pipefail
cd "$(dirname "$0")"
source common.sh
[[ $EUID -eq 0 ]] || { echo "run with sudo" >&2; exit 1; }
turn_off
unlock_log
rm -rf "${ROOT:?}"
restart_login_page
# Last, because macOS may ask whether this may change users, or refuse it.
remove_service_user
echo "Removed. Also delete $APP_NAME from Screen & System Audio Recording and Accessibility in System Settings."
