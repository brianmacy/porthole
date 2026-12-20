#!/bin/bash
# Check what Apple and macOS check. Usage:
#   verify.sh signed APP        every program is signed by a Developer ID, with the hardened runtime and Apple's timestamp
#   verify.sh notarized APP     the app is also accepted by Gatekeeper and has Apple's ticket
#   verify.sh notarized DMG     the same for a disk image, and for the app inside it
set -euo pipefail
source "$(dirname "$0")/common.sh"
MODE=$1
FILE=$2

fail() { echo "$1" >&2; exit 1; }

# $1 is what codesign says about a program: who signed it, and how.
is_for_release() {
    local what authority
    what=$(codesign --display --verbose=4 "$1" 2>&1)
    authority=$(grep -c '^Authority=Developer ID Application' <<<"$what" || true)
    [[ $authority -eq 1 ]] || fail "$1 is not signed with a Developer ID Application certificate"
    grep -Eq '^CodeDirectory .*flags=0x[0-9a-f]+\([a-z,]*runtime' <<<"$what" || fail "$1 has no hardened runtime"
    grep -q '^Timestamp=' <<<"$what" || fail "$1 has no secure timestamp"
}

signed() {
    local app=$1 host=$1/Contents/Resources/host
    codesign --verify --strict --deep --verbose=2 "$app"
    for code in "$app" "$host/$APP_NAME.app" "$host/rdd" "$host/rd-ssh"; do
        is_for_release "$code"
    done
    echo "Signed: $app"
}

notarized_app() {
    signed "$1"
    spctl --assess --type execute --verbose=2 "$1"
    xcrun stapler validate "$1"
}

case "$MODE $FILE" in
    "signed "*.app) signed "$FILE" ;;
    "notarized "*.app) notarized_app "$FILE" ;;
    "notarized "*.dmg)
        codesign --verify --strict --verbose=2 "$FILE"
        spctl --assess --type open --context context:primary-signature --verbose=2 "$FILE"
        xcrun stapler validate "$FILE"
        # What people will get: the app as they will find it after opening the image.
        MOUNT=$(mktemp -d)
        # Gatekeeper may still be reading the image: then only -force detaches it.
        trap '{ hdiutil detach -quiet "$MOUNT" || hdiutil detach -quiet -force "$MOUNT"; } && rmdir "$MOUNT"' EXIT
        hdiutil attach -quiet -readonly -nobrowse -mountpoint "$MOUNT" "$FILE"
        notarized_app "$MOUNT/$VIEWER_NAME.app"
        ;;
    *) fail "usage: verify.sh signed APP | notarized APP | notarized DMG" ;;
esac
