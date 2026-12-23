#!/bin/bash
# Check whether programs use the private calls of macOS that send and receive several datagrams at once. Apple's App Store
# refuses them. Usage:
#   check-private-calls.sh with PROGRAM...      each has them, as in a release on GitHub and Homebrew
#   check-private-calls.sh without PROGRAM...   none has them, as in a build for the App Store
set -euo pipefail
MODE=${1:?with or without}
shift
[[ $MODE == with || $MODE == without ]] || { echo "with or without, not $MODE" >&2; exit 1; }
(($# > 0)) || { echo "which programs?" >&2; exit 1; }
for program in "$@"; do
    # What it takes from macOS.
    imports=$(nm -u "$program")
    has=without
    [[ ! $imports =~ _(send|recv)msg_x ]] || has=with
    [[ $has == "$MODE" ]] || { echo "$program is $has private calls of macOS, not $MODE" >&2; exit 1; }
    echo "$program: $MODE private calls of macOS"
done
