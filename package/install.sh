#!/bin/bash
# Install or update the service: rdd from boot on, and the agent at the login page and for every user. Run with sudo.
# Needs daemon.yaml next to it, see the README.
# For testing: the installing admin owns the programs, so later builds need no sudo. At the login page the agent runs as
# root, so whoever can write as that admin can then also run programs as root.
set -euo pipefail
cd "$(dirname "$0")"
source common.sh
[[ $EUID -eq 0 && -n ${SUDO_UID:-} ]] || { echo "run with sudo" >&2; exit 1; }
[[ -f daemon.yaml ]] || { echo "daemon.yaml is missing" >&2; exit 1; }

stop_all
rm -rf "${ROOT:?}/$APP_NAME.app"
mkdir -p "$ROOT"/{keys,run,log}
ditto "$APP_NAME.app" "$ROOT/$APP_NAME.app"
rm -f "$ROOT/rdd"
cp rdd daemon.yaml "$ROOT/"
sed "s/uid: 501 /uid: $SUDO_UID /" agent.yaml > "$ROOT/agent.yaml"
touch "$ROOT"/log/{agent,rdd}.log
chown -R "$SUDO_UID":wheel "$ROOT"
chmod 700 "$ROOT/keys"
# Agents of all users write here, but only root may replace the file.
chown root:wheel "$ROOT/log" "$ROOT/log/agent.log"
chmod 666 "$ROOT/log/agent.log"

install -o root -g wheel -m 644 agent.plist "$AGENT_PLIST"
install -o root -g wheel -m 644 daemon.plist "$DAEMON_PLIST"
plutil -replace UserName -string "$SUDO_USER" "$DAEMON_PLIST"
CODE=$(cd "$ROOT" && sudo -u "$SUDO_USER" ./rdd code daemon.yaml)
launchctl bootstrap system "$DAEMON_PLIST"
for uid in $(logged_in); do
    launchctl bootstrap "gui/$uid" "$AGENT_PLIST"
done
restart_login_page
echo "Installed. Allow $APP_NAME under Screen & System Audio Recording and Accessibility, if you have not yet."
echo "When you first connect, $VIEWER_NAME on your other Mac must show this code: $CODE"
