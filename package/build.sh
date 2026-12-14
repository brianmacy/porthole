#!/bin/bash
# Build and sign Porthole.app, which holds everything for both sides, in target/package. Usage: build.sh [signing identity]
set -euo pipefail
cd "$(dirname "$0")/.."
source package/common.sh
IDENTITY=${1:-Developer ID Application}
OUT=target/package
VIEWER=$OUT/$VIEWER_NAME.app
# What a Mac needs that others may connect to.
HOST=$VIEWER/Contents/Resources/host
APP=$HOST/$APP_NAME.app
export MACOSX_DEPLOYMENT_TARGET=26.0

cargo build --release --workspace --locked
rm -rf "$OUT"
mkdir -p {"$APP","$VIEWER"}/Contents/{MacOS,Resources}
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
cp "$VIEWER/Contents/Resources/Porthole.icns" "$APP/Contents/Resources/"
cp target/release/{rdd,rd-ssh} package/{common,install,restart,stop,uninstall}.sh package/{agent,daemon,ssh}.plist "$HOST/"
cp config/{agent,daemon}.yaml "$HOST/"
plutil -lint -s "$HOST"/{agent,daemon,ssh}.plist {"$APP","$VIEWER"}/Contents/Info.plist
sign() { codesign --force --options runtime --timestamp=none --sign "$IDENTITY" "$@"; }
# From the inside out, because the app's signature covers the rest.
sign "$APP"
sign --identifier "$DAEMON_ID" "$HOST/rdd"
sign --identifier "$SSH_ID" "$HOST/rd-ssh"
# Differs if anything of the host's part does.
BUILD=$(cd "$HOST" && find . -type f -print0 | sort -z | xargs -0 shasum -a 256 | shasum -a 256)
echo "${BUILD%% *}" > "$HOST/build"
sign "$VIEWER"
codesign --verify --strict "$APP" "$HOST"/{rdd,rd-ssh} "$VIEWER"
echo "Built $OUT"
