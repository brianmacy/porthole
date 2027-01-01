#!/bin/bash
# Make the service's user, check it and remove it again. Run with sudo on a Mac without the service, such as one for CI.
set -euo pipefail
cd "$(dirname "$0")"
source common.sh
[[ $EUID -eq 0 ]] || { echo "run with sudo" >&2; exit 1; }
fail() { echo "FAILED: $1" >&2; exit 1; }
user_exists() { dscl . -read "/Users/$SERVICE_USER" &>/dev/null; }
! user_exists || fail "$SERVICE_USER is there already"
folder=
clean_up() {
    if [[ -n $folder ]]; then rm -rf "$folder"; fi
    remove_service_user
}
trap clean_up EXIT

make_service_user
uid=$(id -u "$SERVICE_USER")
((uid >= 450 && uid <= 499)) || fail "its id is $uid"
make_service_user
[[ $(id -u "$SERVICE_USER") == "$uid" ]] || fail "the second time made another one"
! id -Gn "$SERVICE_USER" | tr ' ' '\n' | grep -qx admin || fail "it is an administrator"
[[ $(sudo -u "$SERVICE_USER" id -u) == "$uid" ]] || fail "nothing can run as it"
! dscl . -authonly "$SERVICE_USER" "" &>/dev/null || fail "it can log in without a password"
! dscl . -authonly "$SERVICE_USER" '*' &>/dev/null || fail "it can log in"

# Who can read the status and the keys, with the owners and modes that install.sh and rdd give them.
# Not in $TMPDIR, which only its owner can enter.
folder=$(mktemp -d /tmp/porthole.XXXXXX)
cd "$folder"
mkdir "$folder"/{keys,state}
chmod 755 "$folder"
export ROOT=$folder
owner() { stat -f '%Su %Lp' "$folder/$1"; }
# As before the service had a user of its own.
echo old | tee keys/old > state/old
give_service_folders "$uid"
[[ $(owner keys/old) == "$SERVICE_USER "* ]] || fail "the service did not get its old keys"
[[ $(owner state/old) == "$SERVICE_USER 600" ]] || fail "the service did not get its old state"
sudo -u "$SERVICE_USER" sh -euc 'umask 077; echo link > state/status.yaml; chmod 640 state/status.yaml
    echo secret | tee state/node.json > keys/key'
admin=${SUDO_USER:?run with sudo}
sudo -u "$admin" cat "$folder/state/status.yaml" >/dev/null || fail "an administrator cannot read the status"
for file in state/node.json keys/key; do
    ! sudo -u "$admin" cat "$folder/$file" &>/dev/null || fail "an administrator can read $file without root"
done
! sudo -u nobody cat "$folder/state/status.yaml" &>/dev/null || fail "everyone can read the status"

# The service gives root's file another name in its folders. An update must not give it that file.
echo system > "$folder/system"
chmod 644 "$folder/system"
for name in keys state; do
    if ! sudo -u "$SERVICE_USER" ln system "$name/planted"; then
        echo "macOS does not let the service link a file of root in $name" >&2
        ln system "$name/planted"
    fi
done
give_service_folders "$uid"
[[ $(owner system) == "root 644" ]] || fail "the service got a file of root: $(owner system)"
# Also while the folders are not the service's. Then the installer says which files it has left alone, and a name that the service
# has chosen cannot write anything else there.
ln system $'state/two\nlines \e[2J é'
chown root "$folder"/{keys,state}
give_service_folders "$uid" > "$folder/said"
cat "$folder/said"
[[ $(wc -l < "$folder/said") -eq 3 ]] || fail "not one line for each file with more than one link"
for name in keys/planted state/planted 'two\nlines'; do
    [[ $(grep -cF "$name" "$folder/said") == 1 ]] || fail "$name was not named once"
done
[[ -z $(LC_ALL=C tr -d '\n -~' < "$folder/said") ]] || fail "a name was written as it is"
[[ $(owner system) == "root 644" ]] || fail "the service got a file of root with its folders: $(owner system)"
[[ $(owner keys) == "$SERVICE_USER 700" && $(owner state) == "$SERVICE_USER 711" ]] || fail "the folders are not the service's"

cd /
clean_up
! user_exists || fail "it is still there"
echo "The service's user works."
