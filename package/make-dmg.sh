#!/bin/bash
# Put Porthole.app into a disk image, and sign the image. Usage: make-dmg.sh APP DMG [signing identity]
# Its window shows the app, an arrow and a link to /Applications on a picture, as disk-image.json lays them out. dmgbuild, as
# dmgbuild-requirements.txt pins it, makes the image: it must be on the PATH, or named by DMGBUILD.
# Like build.sh, it signs without Apple's timestamp unless SECURE_TIMESTAMP is set.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
source "$HERE/common.sh"
APP=$1
DMG=$(cd "$(dirname "$2")" && pwd)/$(basename "$2")
IDENTITY=${3:-Developer ID Application}
TIMESTAMP=(--timestamp=none)
[[ -z ${SECURE_TIMESTAMP:-} ]] || TIMESTAMP=(--timestamp)
SETTINGS=$HERE/disk-image.json

FOLDER=$(mktemp -d)
trap 'rm -rf "$FOLDER"' EXIT
# ditto keeps the signature and the stapled ticket as they are. dmgbuild copies with ditto too.
ditto "$APP" "$FOLDER/$VIEWER_NAME.app"
# Built by build.sh. Not here, where a release has its certificate at hand.
"$HERE/../target/release/examples/disk-image-background" "$SETTINGS" "$FOLDER"
rm -f "$DMG"
# What disk-image.json names, dmgbuild looks for in the folder it runs in.
(cd "$FOLDER" && "${DMGBUILD:-dmgbuild}" -s "$SETTINGS" "$VIEWER_NAME" "$DMG")
codesign --force "${TIMESTAMP[@]}" --sign "$IDENTITY" "$DMG"
echo "Made $DMG"
