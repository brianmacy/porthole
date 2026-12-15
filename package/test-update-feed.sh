#!/bin/bash
# Make a local copy of a release, for trying the whole update while the repository is private: checking, downloading, checking
# the signatures, replacing the app and starting it again. Nothing listens anywhere: the app reads the files with curl.
# Usage: test-update-feed.sh APP DMG FOLDER
#   APP     the installed Porthole.app that shall update itself, a release older than the one in DMG
#   DMG     a published Porthole-VERSION.dmg, as the release workflow makes it
#   FOLDER  a new folder for the copy, and for a viewer.yaml that names it
# Then start the app with that settings file:  open -n APP --args FOLDER/viewer.yaml
# It finds the copy as GitHub's latest release, and offers Update and Relaunch… under Settings → Updates.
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
echo "Made $FOLDER for version $VERSION. Start: open -n '$APP' --args '$FOLDER/viewer.yaml'"
