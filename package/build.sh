#!/bin/bash
# Build and sign everything into target/package. Usage: build.sh [signing identity]
set -euo pipefail
cd "$(dirname "$0")/.."
source package/common.sh
IDENTITY=${1:-Developer ID Application}
OUT=target/package
APP=$OUT/$APP_NAME.app
export MACOSX_DEPLOYMENT_TARGET=26.0

cargo build --release --workspace
rm -rf "$OUT"
mkdir -p "$APP/Contents/MacOS"
cp target/release/rd-agent "$APP/Contents/MacOS/"
otool -l "$APP/Contents/MacOS/rd-agent" | grep __cgpreloginapp >/dev/null ||
    { echo "missing the pre-login marker; input would not work at the login page" >&2; exit 1; }
cp package/Info.plist "$APP/Contents/"
cp target/release/{rdd,rd-viewer} package/{common,install,uninstall}.sh package/{agent,daemon}.plist "$OUT/"
cp config/agent.yaml "$OUT/"
plutil -lint -s "$OUT"/{agent,daemon}.plist "$APP/Contents/Info.plist"
sign() { codesign --force --options runtime --timestamp=none --sign "$IDENTITY" "$@"; }
sign "$APP"
sign --identifier "$DAEMON_ID" "$OUT/rdd"
sign --identifier io.github.brianmacy.rd-viewer "$OUT/rd-viewer"
codesign --verify --strict "$APP" "$OUT/rdd" "$OUT/rd-viewer"
echo "Built $OUT"
