#!/bin/bash
# Install the S3 agent and start it. Run with sudo while the throwaway account is logged in.
# The installing admin owns the app and settings, so later builds need no sudo.
set -euo pipefail
cd "$(dirname "$0")"
source common.sh
[[ $EUID -eq 0 && -n ${SUDO_UID:-} ]] || { echo "run with sudo" >&2; exit 1; }
[[ ! -e $ROOT && ! -e $PLIST ]] || { echo "already installed; run uninstall.sh first" >&2; exit 1; }
[[ $(stat -f %Su /dev/console) == "$TEST_USER" ]] || { echo "log in as $TEST_USER first" >&2; exit 1; }

mkdir -p "$ROOT/out"
ditto "$APP_NAME.app" "$ROOT/$APP_NAME.app"
cp s3.yaml "$ROOT/"
touch "$ROOT/start"
chown -R "$SUDO_UID":wheel "$ROOT"
chown "$TEST_USER" "$ROOT/out"
install -o root -g wheel -m 644 agent.plist "$PLIST"
DOMAIN=gui/$(id -u "$TEST_USER")
launchctl bootstrap "$DOMAIN" "$PLIST"
launchctl kickstart "$DOMAIN/$BUNDLE_ID"
echo "Installed. Now allow $APP_NAME under Screen & System Audio Recording on the test Mac's screen."
