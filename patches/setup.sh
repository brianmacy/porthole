#!/bin/bash
# Recreate forks/tailscale-rs: upstream at a fixed release plus our patches. Nothing is pushed anywhere.
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION=v0.7.1
FORK=forks/tailscale-rs
[[ ! -e $FORK ]] || { echo "$FORK already exists" >&2; exit 1; }

git clone --quiet --branch "$VERSION" https://github.com/tailscale/tailscale-rs.git "$FORK"
git -C "$FORK" remote set-url --push origin DISABLED
git -C "$FORK" switch --quiet --create remote-desktop
git -C "$FORK" am --quiet "$PWD"/patches/tailscale-rs/*.patch
git -C "$FORK" log --oneline "$VERSION"..
