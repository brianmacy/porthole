#!/bin/bash
# Put Porthole.app into a disk image with a link to /Applications, and sign the image. Usage: make-dmg.sh APP DMG [signing identity]
# Like build.sh, it signs without Apple's timestamp unless SECURE_TIMESTAMP is set.
set -euo pipefail
source "$(dirname "$0")/common.sh"
APP=$1
DMG=$2
IDENTITY=${3:-Developer ID Application}
TIMESTAMP=(--timestamp=none)
[[ -z ${SECURE_TIMESTAMP:-} ]] || TIMESTAMP=(--timestamp)

FOLDER=$(mktemp -d)
trap 'rm -rf "$FOLDER"' EXIT
# ditto keeps the signature and the stapled ticket as they are.
ditto "$APP" "$FOLDER/$(basename "$APP")"
ln -s /Applications "$FOLDER/Applications"
rm -f "$DMG"
hdiutil create -quiet -volname "$VIEWER_NAME" -srcfolder "$FOLDER" -format UDZO "$DMG"
codesign --force "${TIMESTAMP[@]}" --sign "$IDENTITY" "$DMG"
echo "Made $DMG"
