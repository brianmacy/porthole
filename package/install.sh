#!/bin/bash
# Install the agent for the user who is logged in on the Mac's screen, and start it. Run with sudo.
# For testing: the installing admin owns the program and its settings, so later builds need no sudo.
set -euo pipefail
cd "$(dirname "$0")"
source common.sh
[[ $EUID -eq 0 && -n ${SUDO_UID:-} ]] || { echo "run with sudo" >&2; exit 1; }
[[ ! -e $ROOT && ! -e $PLIST ]] || { echo "already installed; run uninstall.sh first" >&2; exit 1; }
SCREEN_USER=$(stat -f %Su /dev/console)
[[ $SCREEN_USER != root ]] || { echo "nobody is logged in on the screen" >&2; exit 1; }

mkdir -p "$ROOT"/{run,log}
ditto "$APP_NAME.app" "$ROOT/$APP_NAME.app"
sed "s/uid: 501 /uid: $SUDO_UID /" agent.yaml > "$ROOT/agent.yaml"
chown -R "$SUDO_UID":wheel "$ROOT"
chown "$SCREEN_USER" "$ROOT/log"
install -o root -g wheel -m 644 agent.plist "$PLIST"
launchctl bootstrap "gui/$(id -u "$SCREEN_USER")" "$PLIST"
echo "Installed for $SCREEN_USER. Now allow $APP_NAME under Screen & System Audio Recording on the Mac's screen."
