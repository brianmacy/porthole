#!/bin/bash
# Replace the installed app and settings, and start the lock test again. Asks for the throwaway
# account's password only if the saved one is wrong.
# Run with sudo while the throwaway account is logged in and unlocked.
set -euo pipefail
cd "$(dirname "$0")"
source common.sh
[[ $EUID -eq 0 ]] || { echo "run with sudo" >&2; exit 1; }
[[ -f $PASSWORD_FILE ]] || { echo "not installed; run install.sh first" >&2; exit 1; }
[[ $(stat -f %Su /dev/console) == "$TEST_USER" ]] || { echo "log in as $TEST_USER first" >&2; exit 1; }

if password_works "$(<"$PASSWORD_FILE")"; then
    echo "The saved password is correct."
else
    echo "The saved password is wrong."
    ask_password
    save_password
fi

rm -rf "${ROOT:?}/$APP_NAME.app"
ditto "$APP_NAME.app" "$ROOT/$APP_NAME.app"
cp s7.yaml s8.yaml "$ROOT/"
chown -R root:wheel "$ROOT/$APP_NAME.app" "$ROOT/s7.yaml" "$ROOT/s8.yaml"
rm -f "$ROOT/out/lock-test-started" "$ROOT/out/lock-test-finished" "$ROOT/out/login-test-started"
launchctl kickstart -k "gui/$(id -u "$TEST_USER")/$BUNDLE_ID.lock-test"
echo "Updated. The lock test is running; do not touch anything until it ends."
