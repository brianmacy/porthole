#!/bin/bash
# Check that an agent refuses settings that somebody other than root can change, as every release must. Run it as an ordinary user.
# Usage: check-agent-settings.sh PROGRAM
set -euo pipefail
PROGRAM=${1:?which program?}
# This script, which belongs to whoever builds. It is no settings file, so an agent that reads it ends too, but says something else.
if SAYS=$("$PROGRAM" "$(cd "$(dirname "$0")" && pwd -P)/$(basename "$0")" 2>&1); then
    echo "$PROGRAM took a script for its settings" >&2
    exit 1
fi
[[ $SAYS == *"is not only root's"* ]] || { echo "$PROGRAM reads settings that are not root's: $SAYS" >&2; exit 1; }
echo "$PROGRAM: only root's settings"
