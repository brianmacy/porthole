#!/bin/bash
# Turn the service on, update it, or change who may connect. Porthole's settings run this as root. Without the app:
#   sudo ./install.sh [--mine] [CHOICES.yaml]
# CHOICES.yaml looks like config/choices.yaml. Leave it out to keep the installed one.
# --mine is for testing: you own the programs, so later builds need no sudo. At the login page the agent runs as root, so
# whoever can write as you can then also run programs as root. The folder itself and agent.yaml stay root's.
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
[[ $EUID -eq 0 ]] || { echo "run with sudo" >&2; exit 1; }
INSTALLED=$ROOT/choices.yaml
: "${CHOICES:=$INSTALLED}"
# Before anything changes.
./rdd check "$CHOICES"

OWNER=0
if [[ -n $MINE ]]; then OWNER=${SUDO_UID:?run with sudo}; fi

# Without FileVault, nothing waits for a password after a restart.
restarts_are_blocked() { grep -q '^block_restarts: *true' "$INSTALLED" && fdesetup isactive >/dev/null; }

choose() {
    # Everyone may read it. It becomes the new one at once or not at all.
    install -o "$OWNER" -g wheel -m 644 "$CHOICES" "$INSTALLED.new"
    mv "$INSTALLED.new" "$INSTALLED"
    if restarts_are_blocked; then block_restarts; else allow_restarts; fi
}

if is_loaded "system/$DAEMON_ID" && cmp -s build "$ROOT/build"; then
    choose
    launchctl kickstart -k "system/$DAEMON_ID"
    echo "Changed."
    exit
fi

# Before the service stops, because this may be the only way to reach this Mac. The agent would refuse its settings there.
"$APP_NAME.app/Contents/MacOS/rd-agent" check "$(dirname "$ROOT")"
[[ ! -L $ROOT ]] || { echo "$ROOT is a symbolic link" >&2; exit 1; }
# Also before, because macOS may ask about a new user or refuse it.
make_service_user
SERVICE_UID=$(id -u "$SERVICE_USER")
sudo -u "$SERVICE_USER" true

stop_all
unlock_log
# launchd makes the folder for the SSH socket anew, as after an update of macOS that removed it.
rm -rf "$ROOT/run"
make_root_folder
mkdir -p "$ROOT"/{keys,state,log}
# New files, because an old one would keep its permissions. The second app is its name from before.
rm -rf "$ROOT/$APP_NAME.app" "$ROOT/RemoteDesktopAgent.app" "$ROOT"/{rdd,build,common.sh,restart.sh,new-code.sh,agent.yaml,daemon.yaml}
ditto --noqtn "$APP_NAME.app" "$ROOT/$APP_NAME.app"
ditto --noqtn rdd "$ROOT/rdd"
cp daemon.yaml common.sh restart.sh new-code.sh "$ROOT/"
choose
find "$ROOT" -mindepth 1 -maxdepth 1 -exec chown -R "$OWNER":wheel {} +
# After that, because the agent takes its settings only from root.
write_agent_settings "$SERVICE_UID"
# Also what belonged to an administrator before the service had a user of its own. New files get the group of their folder, and
# the service lets that group read its status.
chown -R "$SERVICE_UID":wheel "$ROOT/keys"
chown -R "$SERVICE_UID":admin "$ROOT/state"
chmod 700 "$ROOT/keys"
# The agents of all users connect to a socket in there. The files are only for their owner.
chmod 711 "$ROOT/state"
find "$ROOT/state" -type f -exec chmod 600 {} +
touch "$ROOT"/log/{agent,rdd,ssh}.log
chown root:wheel "$ROOT/log" "$ROOT/log/ssh.log"
chown "$SERVICE_UID":wheel "$ROOT/log/rdd.log"
# The agents of all users send their log to the service, which alone writes it. Only administrators read it, because it has
# the names of copied files.
chown "$SERVICE_UID":admin "$AGENT_LOG"
chmod 640 "$AGENT_LOG"

install -o root -g wheel -m 644 agent.plist "$AGENT_PLIST"
install -o root -g wheel -m 644 daemon.plist "$DAEMON_PLIST"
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
echo "It then asks for a code that works once. Porthole's settings here make one, and so does $ROOT/new-code.sh, over SSH too."
if restarts_are_blocked; then
    echo "Restart this Mac only over SSH, with $ROOT/restart.sh. Otherwise it waits for the disk password."
fi
