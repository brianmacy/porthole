#!/bin/bash
# Build, bundle and sign. Usage: build.sh [signing identity]
set -euo pipefail
cd "$(dirname "$0")/.."
source package/common.sh
IDENTITY=${1:-Developer ID Application}
OUT=out/$APP_NAME
export MACOSX_DEPLOYMENT_TARGET=26.0

cargo build --release
rm -rf "$OUT"
mkdir -p "$OUT/$APP_NAME.app/Contents/MacOS"
cp "../target/release/$BINARY" "$OUT/$APP_NAME.app/Contents/MacOS/"
otool -l "$OUT/$APP_NAME.app/Contents/MacOS/$BINARY" | grep __cgpreloginapp >/dev/null ||
    { echo "missing the pre-login marker; input would not work at the login page" >&2; exit 1; }
cp package/Info.plist "$OUT/$APP_NAME.app/Contents/"
cp package/{common,install,uninstall}.sh package/{agent,lock-agent}.plist config/{s7,s8,s8-filter-check}.yaml "$OUT/"
plutil -lint -s "$OUT/agent.plist" "$OUT/lock-agent.plist" "$OUT/$APP_NAME.app/Contents/Info.plist"
codesign --force --options runtime --timestamp=none --sign "$IDENTITY" "$OUT/$APP_NAME.app"
codesign --verify --strict --verbose=1 "$OUT/$APP_NAME.app"
ditto -c -k --keepParent "$OUT" "out/$APP_NAME.zip"
echo "built out/$APP_NAME.zip"
