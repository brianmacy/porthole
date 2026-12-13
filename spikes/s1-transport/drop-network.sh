#!/bin/bash
# Run with sudo on the host: take its network down for a while, then bring it back by itself.
set -euo pipefail
SECONDS_DOWN=${1:?usage: drop-network.sh SECONDS}
[[ $EUID == 0 ]] || { echo "run this with sudo" >&2; exit 1; }
[[ $SECONDS_DOWN =~ ^[0-9]+$ ]] || { echo "SECONDS must be a whole number" >&2; exit 1; }
# Every port with an address, so it cannot switch from cable to Wi-Fi.
PORTS=$(for port in $(ifconfig -lu); do
    if [[ $port == en* ]] && ipconfig getifaddr "$port" >/dev/null; then echo "$port"; fi
done)
[[ -n $PORTS ]] || { echo "no network port found" >&2; exit 1; }

echo "The network (${PORTS//$'\n'/, }) goes down in 10 seconds and comes back $SECONDS_DOWN seconds later."
# Detached, because the SSH connection that started it dies with the network.
export PORTS
nohup /bin/bash -c '
    turn() { for port in $PORTS; do /sbin/ifconfig "$port" "$1"; done; echo "$1 $(date +%T)"; }
    trap "turn up" EXIT
    sleep 10
    turn down
    sleep "$0"
' "$SECONDS_DOWN" >"$(dirname "$0")/drop.log" 2>&1 </dev/null &
disown
