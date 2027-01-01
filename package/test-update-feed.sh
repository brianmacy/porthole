#!/bin/bash
# Make a local copy of a release, for the test a_real_release_is_found_checked_and_installed. Nothing listens anywhere: the app
# reads the files with curl.
# Usage: test-update-feed.sh APP DMG FOLDER
#   APP     a Porthole.app, for its settings
#   DMG     a published Porthole-VERSION.dmg, as the release workflow makes it
#   FOLDER  a new folder for the copy, and for a viewer.yaml that names it
# With that settings file the copy is GitHub's latest release. Releases up to 0.1.16 take its path as an argument, and newer ones
# only their own settings. A development build takes it, but never installs an update itself.
set -euo pipefail
APP=$1
DMG=$2
FOLDER=$3
NAME=$(basename "$DMG")
VERSION=${NAME#Porthole-}
VERSION=${VERSION%.dmg}
[[ $VERSION =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "$DMG is not named like Porthole-1.2.3.dmg" >&2; exit 1; }
[[ ! -e $FOLDER ]] || { echo "$FOLDER exists already" >&2; exit 1; }
mkdir -p "$FOLDER/v$VERSION"
FOLDER=$(cd "$FOLDER" && pwd)
cp "$DMG" "$FOLDER/v$VERSION/$NAME"
SHA=$(shasum -a 256 "$DMG" | cut -d ' ' -f 1)
SIZE=$(stat -f %z "$DMG")
# The parts of GitHub's answer that the app reads.
cat > "$FOLDER/latest.json" <<JSON
{
  "tag_name": "v$VERSION",
  "draft": false,
  "prerelease": false,
  "assets": [
    {
      "name": "$NAME",
      "state": "uploaded",
      "size": $SIZE,
      "digest": "sha256:$SHA",
      "browser_download_url": "file://$FOLDER/v$VERSION/$NAME"
    }
  ]
}
JSON
# The app's own settings, with these two addresses instead of GitHub's.
sed -e "s|^\(  latest: \)[^ ]*|\1file://$FOLDER/latest.json|" \
    -e "s|^\(  downloads: \)[^ ]*|\1file://$FOLDER/|" \
    "$APP/Contents/Resources/viewer.yaml" > "$FOLDER/viewer.yaml"
grep -q "file://$FOLDER/latest.json" "$FOLDER/viewer.yaml" || { echo "$APP has no updates in its settings" >&2; exit 1; }
echo "Made $FOLDER for version $VERSION, with settings in $FOLDER/viewer.yaml"
