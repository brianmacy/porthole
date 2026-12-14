#!/bin/bash
# Turn the service off. Its keys and settings stay for the next time. Porthole's settings run this as root.
set -euo pipefail
cd "$(dirname "$0")"
source common.sh
[[ $EUID -eq 0 ]] || { echo "run with sudo" >&2; exit 1; }
turn_off
restart_login_page
echo "Turned off."
