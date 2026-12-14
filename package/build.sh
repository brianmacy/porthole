#!/bin/bash
# Build and sign everything into target/package. Usage: build.sh [signing identity]
set -euo pipefail
cd "$(dirname "$0")/.."
source package/common.sh
IDENTITY=${1:-Developer ID Application}
OUT=target/package
APP=$OUT/$APP_NAME.app
VIEWER=$OUT/$VIEWER_NAME.app
export MACOSX_DEPLOYMENT_TARGET=26.0

cargo build --release --workspace --locked
rm -rf "$OUT"
mkdir -p {"$APP","$VIEWER"}/Contents/MacOS "$VIEWER/Contents/Resources"
cp target/release/rd-agent "$APP/Contents/MacOS/"
otool -l "$APP/Contents/MacOS/rd-agent" | grep __cgpreloginapp >/dev/null ||
    { echo "missing the pre-login marker; input would not work at the login page" >&2; exit 1; }
# The names of the handshakes that are compiled in. See docs/adr/0009.
HANDSHAKES=$(strings target/release/rdd)
[[ $HANDSHAKES == *Noise_IKhfs+psk2_25519+MLKEM768* && $HANDSHAKES != *Noise_IKpsk2* ]] ||
    { echo "rdd must have the post-quantum handshake, and not the classical one" >&2; exit 1; }
cp package/agent-Info.plist "$APP/Contents/Info.plist"
cp target/release/rd-viewer "$VIEWER/Contents/MacOS/"
cp package/viewer-Info.plist "$VIEWER/Contents/Info.plist"
cp config/viewer.yaml "$VIEWER/Contents/Resources/"
ICONS=target/Porthole.iconset
rm -rf "$ICONS"
mkdir "$ICONS"
cargo run --release -q -p mac-sys --example icon -- "$ICONS"
iconutil --convert icns --output "$VIEWER/Contents/Resources/Porthole.icns" "$ICONS"
cp target/release/{rdd,rd-ssh} package/{common,install,restart,uninstall}.sh package/{agent,daemon,ssh}.plist "$OUT/"
cp config/agent.yaml "$OUT/"
plutil -lint -s "$OUT"/{agent,daemon,ssh}.plist {"$APP","$VIEWER"}/Contents/Info.plist
sign() { codesign --force --options runtime --timestamp=none --sign "$IDENTITY" "$@"; }
sign "$APP"
sign "$VIEWER"
sign --identifier "$DAEMON_ID" "$OUT/rdd"
sign --identifier "$SSH_ID" "$OUT/rd-ssh"
codesign --verify --strict "$APP" "$VIEWER" "$OUT"/{rdd,rd-ssh}
echo "Built $OUT"
