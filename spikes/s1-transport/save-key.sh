#!/bin/bash
# Save a Tailscale auth key next to this script, readable only by you. The key is not shown.
set -euo pipefail
cd "$(dirname "$0")"
read -rsp "Paste the Tailscale auth key, then press Return: " KEY && echo
[[ $KEY == tskey-auth-* ]] || { echo "that is not an auth key; nothing saved" >&2; exit 1; }
umask 077
printf '%s\n' "$KEY" >auth-key
echo "Saved."
