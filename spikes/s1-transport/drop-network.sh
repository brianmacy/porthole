#!/bin/bash
# Run with sudo on the host: take its network down for a while, then bring it back by itself.
set -euo pipefail
SECONDS_DOWN=${1:?usage: drop-network.sh SECONDS}
[[ $EUID == 0 ]] || { echo "run this with sudo" >&2; exit 1; }
[[ $SECONDS_DOWN =~ ^[0-9]+$ ]] || { echo "SECONDS must be a whole number" >&2; exit 1; }
PORT=$(route -n get default | awk '/interface:/ {print $2}')
[[ $PORT == en* ]] || { echo "no network port found" >&2; exit 1; }

echo "$PORT goes down in 10 seconds and comes back $SECONDS_DOWN seconds later."
# Detached, because the SSH connection that started it dies with the network.
nohup /bin/bash -c '
    trap "/sbin/ifconfig $0 up" EXIT
    sleep 10
    echo "down $(date +%T)"; /sbin/ifconfig "$0" down
    sleep "$1"
    echo "up $(date +%T)"
' "$PORT" "$SECONDS_DOWN" >"$(dirname "$0")/drop.log" 2>&1 </dev/null &
disown
