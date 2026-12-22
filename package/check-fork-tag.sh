#!/bin/bash
# Fails if Cargo.toml pins an older tag of our tailscale-rs fork than the newest one there, so that we never fall behind on our
# own fixes. Tags look like 0.8.0+brianmacy.28; the number after "brianmacy." counts up across them.
#
# Usage: package/check-fork-tag.sh [Cargo.toml]
# Other projects can copy this file as it is. FORK may name another fork, as its URL in Cargo.toml.
set -euo pipefail

MANIFEST=${1:-Cargo.toml}
FORK=${FORK:-https://github.com/brianmacy/tailscale-rs}

number() { sed -n 's/^.*+brianmacy\.\([0-9][0-9]*\)$/\1/p' <<<"$1"; }

newest=$(git ls-remote --tags --refs "$FORK" | sed -n 's|^.*refs/tags/||p' | while read -r tag; do
    n=$(number "$tag")
    [[ -n $n ]] && printf '%s %s\n' "$n" "$tag"
done | sort -n | tail -1)
[[ -n $newest ]] || { echo "no tag like 0.8.0+brianmacy.N in $FORK" >&2; exit 1; }
newest_number=${newest%% *}
newest_tag=${newest#* }

pinned=$(grep -F "$FORK" "$MANIFEST" | sed -n 's/^.*tag *= *"\([^"]*\)".*$/\1/p' | sort -u)
[[ -n $pinned ]] || { echo "$MANIFEST pins no tag of $FORK" >&2; exit 1; }

status=0
while read -r tag; do
    n=$(number "$tag")
    if [[ -z $n ]]; then
        echo "$MANIFEST pins $tag of $FORK, which is not one of our tags" >&2
        status=1
    elif ((n < newest_number)); then
        echo "$MANIFEST pins $tag of $FORK, but $newest_tag is out: move to it" >&2
        status=1
    else
        echo "$MANIFEST pins $tag of $FORK, the newest"
    fi
done <<<"$pinned"
exit "$status"
