#!/bin/bash
# Check that the agent accepts its settings as the installer leaves them, also after an older version or --mine, and refuses them
# otherwise. Run with sudo on a Mac for CI: it makes a folder in /Library and removes it again.
# Usage: test-agent-settings.sh PROGRAM
set -euo pipefail
PROGRAM=$(cd "$(dirname "${1:?which program?}")" && pwd)/$(basename "$1")
cd "$(dirname "$0")"
source common.sh
[[ $EUID -eq 0 ]] || { echo "run with sudo" >&2; exit 1; }
fail() { echo "FAILED: $1" >&2; exit 1; }
accepts() { "$PROGRAM" check "$ROOT/agent.yaml"; }
refuses() { ! accepts 2>/dev/null || fail "accepted $1"; }
ROOT=$(mktemp -d /Library/porthole-test.XXXXXX)
DISK=$(mktemp -d /tmp/porthole.XXXXXX)
VOLUME=/Volumes/$(basename "$DISK")
clean_up() {
    if [[ -d $VOLUME ]]; then hdiutil detach -quiet "$VOLUME"; fi
    rm -rf "${ROOT:?}" "${DISK:?}"
}
trap clean_up EXIT
user=${SUDO_USER:?run with sudo}
cd ../config
install_settings() { make_root_folder; write_agent_settings 499; }

"$PROGRAM" check "$(dirname "$ROOT")" || fail "/Library"
install_settings
accepts || fail "a new installation"
[[ $(grep -c "uid: 499 " "$ROOT/agent.yaml") == 2 ]] || fail "the service's user is not in it"
chown "$user" "$ROOT/agent.yaml"
refuses "a user's file"
install_settings
chmod 775 "$ROOT"
refuses "a folder that a group can write"
chmod 755 "$ROOT"
chmod +a "$user allow add_file,delete_child" "$ROOT"
refuses "a folder with an access control list"
# As --mine left it, and worse.
chown -R "$user" "$ROOT"
chmod 777 "$ROOT"
refuses "a user's folder"
install_settings
accepts || fail "an update"

# Any user can say that the files of a disk image are root's.
hdiutil create -quiet -size 2m -fs HFS+ -uid 0 -gid 0 -mode 755 -volname "$(basename "$DISK")" "$DISK/disk.dmg"
chown -R "$user" "$DISK"
sudo -u "$user" hdiutil attach -quiet -nobrowse -owners on "$DISK/disk.dmg"
cp agent.yaml "$VOLUME/"
[[ $(stat -f %u "$VOLUME/agent.yaml") == 0 ]] || fail "the disk image is not as it should be"
! "$PROGRAM" check "$VOLUME/agent.yaml" 2>/dev/null || fail "accepted a disk image"
echo "The agent takes only root's settings."
