#!/bin/bash
# Install the S7 agent. Run with sudo from a normal login session on the test Mac.
set -euo pipefail
cd "$(dirname "$0")"
source common.sh
[[ $EUID -eq 0 && -n ${SUDO_UID:-} ]] || { echo "run with sudo" >&2; exit 1; }
[[ ! -e $ROOT && ! -e $PLIST ]] || { echo "already installed; run uninstall.sh first" >&2; exit 1; }

mkdir -p "$ROOT/out"
ditto "$APP_NAME.app" "$ROOT/$APP_NAME.app"
cp s7.yaml "$ROOT/s7.yaml"
chown -R root:wheel "$ROOT"
# The login page agent and the user's agent run as different users; both write here.
chown root:staff "$ROOT/out"
chmod 1770 "$ROOT/out"
install -o root -g wheel -m 644 agent.plist "$PLIST"

# Asks macOS for Screen Recording and input control, as this app rather than as Terminal.
launchctl asuser "$SUDO_UID" sudo -u "#$SUDO_UID" open "$ROOT/$APP_NAME.app" --args request-permissions
cat <<TEXT
Installed, not yet running.
1. In System Settings > Privacy & Security, allow $APP_NAME under
   "Screen & System Audio Recording" and under "Accessibility".
2. Log out. The agent starts at the login page and again when you log in.
Results go to $ROOT/out.
TEXT
