#!/bin/bash
# Check that macOS will not give an agent older than OLDEST what the user allows this one. macOS keeps an app's designated
# requirement with each permission, and later looks whether the program that asks meets it. Starts no agent.
# Usage: check-agent-requirement.sh APP OLDEST
set -euo pipefail
APP=${1:?which app?}
OLDEST=${2:?from which version on?}
fail() { echo "$APP: $1" >&2; exit 1; }

# A `#` is in front of it if macOS made it up itself.
RULE=$(codesign --display --requirements - "$APP" 2>/dev/null | sed -En 's/^(# )?designated => //p')
VERSION="info[CFBundleVersion] >= \"$OLDEST\""
[[ $RULE == *" and $VERSION" ]] || fail "takes any version: $RULE"
codesign --verify --strict -R="$RULE" "$APP" || fail "does not meet its own rule"

# The same app with other version numbers, on the version alone, because nobody else can sign as this developer.
COPIES=$(mktemp -d)
trap 'rm -rf "$COPIES"' EXIT
is_met_by() {
    local copy=$COPIES/$1.app
    cp -R "$APP" "$copy"
    plutil -replace CFBundleVersion -string "$1" "$copy/Contents/Info.plist"
    codesign --force --sign - "$copy" 2>/dev/null
    codesign --verify -R="$VERSION" "$copy" 2>/dev/null
}
is_met_by "$OLDEST" || fail "its rule refuses $OLDEST too"
for old in 0.1.0 0.1.9 0.1.9.999; do
    ! is_met_by "$old" || fail "its rule takes $old too"
done
echo "$APP: permissions only from version $OLDEST on"
