#!/bin/bash
# Turn the service on, update it, or change who may connect. Porthole's settings run this as root. Without the app:
#   sudo ./install.sh [--mine] [CHOICES.yaml]
# CHOICES.yaml looks like config/choices.yaml. Leave it out to keep the installed one.
# --mine is for testing: you own the programs, so later builds need no sudo. At the login page the agent runs as root, so
# whoever can write as you can then also run programs as root.
set -euo pipefail
# The service and the agents of all users have to read what this writes.
umask 022
CHOICES_FROM=$PWD
MINE=
if [[ ${1:-} == --mine ]]; then
    MINE=1
    shift
fi
CHOICES=${1:-}
[[ -z $CHOICES || $CHOICES == /* ]] || CHOICES=$CHOICES_FROM/$CHOICES
cd "$(dirname "$0")"
source common.sh
[[ $EUID -eq 0 && -n ${SUDO_UID:-} ]] || { echo "run with sudo" >&2; exit 1; }
INSTALLED=$ROOT/choices.yaml
: "${CHOICES:=$INSTALLED}"
# Before anything changes.
./rdd check "$CHOICES"

# Whoever turned the service on first keeps it, because the keys belong to them.
SERVICE_UID=$(stat -f %u "$ROOT/keys" 2>/dev/null || echo "$SUDO_UID")
SERVICE_USER=$(id -nu "$SERVICE_UID")
OWNER=${MINE:+$SERVICE_UID}
OWNER=${OWNER:-0}

choose() {
    # Everyone may read it. It becomes the new one at once or not at all.
    install -o "$OWNER" -g wheel -m 644 "$CHOICES" "$INSTALLED.new"
    mv "$INSTALLED.new" "$INSTALLED"
    if grep -q '^block_restarts: *true' "$INSTALLED"; then block_restarts; else allow_restarts; fi
}

if is_loaded "system/$DAEMON_ID" && cmp -s build "$ROOT/build"; then
    choose
    launchctl kickstart -k "system/$DAEMON_ID"
    echo "Changed."
    exit
fi

stop_all
# launchd makes the folder for the SSH socket anew, as after an update of macOS that removed it.
rm -rf "$ROOT/run"
mkdir -p "$ROOT"/{keys,state,log}
# New files, because an old one would keep its permissions. The second app is its name from before.
rm -rf "$ROOT/$APP_NAME.app" "$ROOT/RemoteDesktopAgent.app" "$ROOT"/{rdd,build,common.sh,restart.sh,agent.yaml,daemon.yaml}
ditto --noqtn "$APP_NAME.app" "$ROOT/$APP_NAME.app"
ditto --noqtn rdd "$ROOT/rdd"
cp daemon.yaml common.sh restart.sh "$ROOT/"
sed "s/uid: 501 /uid: $SERVICE_UID /" agent.yaml > "$ROOT/agent.yaml"
choose
chown -R "$OWNER":wheel "$ROOT"
chown -R "$SERVICE_UID":wheel "$ROOT"/{keys,state}
chmod 700 "$ROOT/keys"
# The agents of all users connect to a socket in there. The files are only for their owner.
chmod 711 "$ROOT/state"
find "$ROOT/state" -type f -exec chmod 600 {} +
touch "$ROOT"/log/{agent,rdd,ssh}.log
chown root:wheel "$ROOT/log" "$ROOT"/log/{agent,ssh}.log
chown "$SERVICE_UID":wheel "$ROOT/log/rdd.log"
# Agents of all users write here, but only root may replace the file.
chmod 666 "$ROOT/log/agent.log"

install -o root -g wheel -m 644 agent.plist "$AGENT_PLIST"
install -o root -g wheel -m 644 daemon.plist "$DAEMON_PLIST"
plutil -replace UserName -string "$SERVICE_USER" "$DAEMON_PLIST"
install -d -o root -g wheel -m 755 "$(dirname "$SSH_HELPER")"
install -o root -g wheel -m 755 rd-ssh "$SSH_HELPER"
install -o root -g wheel -m 644 ssh.plist "$SSH_PLIST"
plutil -replace Sockets.Listeners.SockPathOwner -integer "$SERVICE_UID" "$SSH_PLIST"
# A Mac that never had Remote Login on has no keys for sshd yet. This makes only the missing ones.
ssh-keygen -A
# Makes the keys, so it has to run as their owner.
CODE=$(cd "$ROOT" && sudo -u "$SERVICE_USER" ./rdd code daemon.yaml)
launchctl bootstrap system "$SSH_PLIST"
launchctl bootstrap system "$DAEMON_PLIST"
for uid in $(logged_in); do
    launchctl bootstrap "gui/$uid" "$AGENT_PLIST"
done
restart_login_page
# Last, so that the next try does everything again if something above went wrong.
install -o "$OWNER" -g wheel -m 644 build "$ROOT/build"
echo "Installed. Allow $APP_NAME under Screen & System Audio Recording and Accessibility, if you have not yet."
echo "If this Mac is not on your tailnet yet, $ROOT/state/status.yaml shows a link for signing in."
echo "When you first connect, $VIEWER_NAME on your other Mac must show this code: $CODE"
if grep -q '^block_restarts: *true' "$INSTALLED"; then
    echo "Restart this Mac only over SSH, with $ROOT/restart.sh. Otherwise it waits for the disk password."
fi
if [[ $(defaults read /Library/Preferences/com.apple.SoftwareUpdate AutomaticallyInstallMacOSUpdates 2>/dev/null) == 1 ]]; then
    echo "WARNING: macOS installs its updates by itself on this Mac, and may restart for them. Turn that off in"
    echo "System Settings > General > Software Update."
fi
