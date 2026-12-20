#!/bin/bash
# Let a new device connect to this Mac. Run it over SSH or here, without sudo: it asks for the password itself.
#   ./let-in.sh ABCD 2345
# The new device shows its code after it has tried to connect.
set -euo pipefail
cd "$(dirname "$0")"
source common.sh
fail() { echo "$1" >&2; exit 1; }

CODE=$(tr -d ' -' <<<"$*" | LC_ALL=C tr '[:lower:]' '[:upper:]')
LC_ALL=C grep -qxE '[A-HJ-NP-Z2-9]{8}' <<<"$CODE" || fail "Give the code that the new device shows, such as: let-in.sh ABCD 2345"
# The service, which is another user, has to read it.
# shellcheck disable=SC2016
sudo /bin/bash -c 'umask 022 && echo "$1" > "$2"' let-in "${CODE:0:4} ${CODE:4}" "$LET_IN"
echo "Entered. Now click Try Again on the new device and log in. The code works once, and only for that device."
