#!/bin/bash
# Install the S7 agent. Run with sudo from a normal login session on the test Mac.
set -euo pipefail
cd "$(dirname "$0")"
source common.sh
[[ $EUID -eq 0 && -n ${SUDO_UID:-} ]] || { echo "run with sudo" >&2; exit 1; }
[[ ! -e $ROOT && ! -e $PLIST ]] || { echo "already installed; run uninstall.sh first" >&2; exit 1; }
id "$TEST_USER" &>/dev/null || { echo "create the throwaway account $TEST_USER first" >&2; exit 1; }

read -rsp "Password of the throwaway account $TEST_USER (not yours): " PASSWORD && echo
read -rsp "Again: " AGAIN && echo
[[ $PASSWORD == "$AGAIN" ]] || { echo "they differ; nothing installed" >&2; exit 1; }
[[ $PASSWORD =~ ^[a-z0-9]+$ ]] || { echo "use only a-z and 0-9; nothing installed" >&2; exit 1; }

mkdir -p "$ROOT/out"
ditto "$APP_NAME.app" "$ROOT/$APP_NAME.app"
cp s7.yaml s8.yaml "$ROOT/"
chown -R root:wheel "$ROOT"
# The login page agent and the user's agent run as different users; both write here.
chown root:staff "$ROOT/out"
chmod 1770 "$ROOT/out"
# Only root and the throwaway account can read it, so the lock test cannot run in any other account.
install -o "$TEST_USER" -m 400 /dev/null "$PASSWORD_FILE"
printf '%s\n' "$PASSWORD" >"$PASSWORD_FILE"
install -o root -g wheel -m 644 agent.plist "$PLIST"
install -o root -g wheel -m 644 lock-agent.plist "$LOCK_PLIST"

# Asks macOS for Screen Recording and input control, as this app rather than as Terminal.
launchctl asuser "$SUDO_UID" sudo -u "#$SUDO_UID" open "$ROOT/$APP_NAME.app" --args request-permissions
cat <<TEXT
Installed, not yet running.
1. In System Settings > Privacy & Security, allow $APP_NAME under
   "Screen & System Audio Recording" and under "Accessibility".
2. Log out, then log in as $TEST_USER. The lock test starts by itself. Do not touch anything until it ends.
3. Log out of $TEST_USER. The login test then logs in to it again by itself, once.
Results go to $ROOT/out.
TEXT
