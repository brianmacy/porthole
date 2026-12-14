#!/bin/bash
# Restart this Mac so that it can be reached again without typing the disk password at it. Run it over SSH, without sudo:
# it asks for the password itself.
set -euo pipefail
cd "$(dirname "$0")"
source common.sh
fail() { echo "Not restarting: $1" >&2; exit 1; }

[[ -n ${SSH_CONNECTION:-} ]] || fail "connect with SSH first, so that you know it works"
id -Gn | tr ' ' '\n' | grep -qx admin || fail "only an administrator can do this"

# Whatever is missing now would be missing afterwards.
disabled=$(launchctl print-disabled system)
for service in "$DAEMON_ID" "$SSH_ID"; do
    launchctl print "system/$service" &>/dev/null || fail "$service is not installed"
    [[ $disabled != *"\"$service\" => disabled"* ]] || fail "$service is switched off"
done
[[ $(launchctl print "system/$DAEMON_ID") == *"state = running"* ]] || fail "$DAEMON_ID is not running"
[[ -f $AGENT_PLIST ]] || fail "$AGENT_PLIST is missing"

others=$(logged_in | xargs -n 1 id -un 2>/dev/null | paste -s -d , -)
echo "Logged in now: ${others:-nobody}. Programs end at once, and what is not saved is lost."
if [[ $(fdesetup isactive) == true ]]; then
    [[ $(fdesetup supportsauthrestart) == true ]] || fail "this Mac cannot skip the disk password"
    echo "macOS asks for your password for sudo, then for a user name and password that unlock the disk."
    exec sudo fdesetup authrestart
fi
exec sudo shutdown -r now
