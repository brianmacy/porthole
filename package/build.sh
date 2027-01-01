#!/bin/bash
# Build and sign Porthole.app, which holds everything for both sides, in target/package. Usage: build.sh [signing identity]
# Signs with no timestamp, which is enough for this Mac. For a release, set SECURE_TIMESTAMP=1: Apple's notary refuses anything
# without Apple's timestamp, which needs the internet. FEATURES, if set, are Cargo features to build with, such as
# viewer/taillight,viewer/private-udp,daemon/private-udp.
# With BUILT=1 it builds no programs, and packages those that are in target/release. A release does that, because dependencies run
# their own code while they are built, and the certificate is there by then.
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

# The version of Cargo.toml is the only one. The About window of the app shows it.
VERSION=$(package/version.sh)
# Only a release is signed with a timestamp. Other builds have the same version, so they also say which commit they are from.
BUNDLE_VERSION=$VERSION
if [[ -z ${SECURE_TIMESTAMP:-} ]]; then
    PORTHOLE_TEST_BUILD=$(git rev-list --count HEAD)
    export PORTHOLE_TEST_BUILD
    BUNDLE_VERSION=$VERSION.$PORTHOLE_TEST_BUILD
fi

if [[ -z ${BUILT:-} ]]; then
    # Without `bench`, whose feature of the daemon would be on here too.
    cargo build --release --workspace --exclude bench --locked ${FEATURES:+--features "$FEATURES"}
    # These draw the app's icon and what make-dmg.sh shows.
    cargo build --release -p mac-sys --example icon --example disk-image-background --locked
fi
rm -rf "$OUT"
mkdir -p {"$APP","$VIEWER"}/Contents/{MacOS,Resources}
cp target/release/rd-agent "$APP/Contents/MacOS/"
otool -l "$APP/Contents/MacOS/rd-agent" | grep __cgpreloginapp >/dev/null ||
    { echo "missing the pre-login marker; input would not work at the login page" >&2; exit 1; }
package/check-agent-settings.sh target/release/rd-agent
package/check-post-quantum.sh target/release/rdd
package/check-serve-here.sh without target/release/{rdd,rd-agent,rd-viewer,rd-ssh}
for part in daemon:rdd viewer:rd-viewer; do
    private=without
    [[ ,${FEATURES:-}, != *,"${part%%:*}"/private-udp,* ]] || private=with
    package/check-private-calls.sh "$private" "target/release/${part#*:}"
done
cp package/agent-Info.plist "$APP/Contents/Info.plist"
cp target/release/rd-viewer "$VIEWER/Contents/MacOS/"
cp package/viewer-Info.plist "$VIEWER/Contents/Info.plist"
for info in "$APP" "$VIEWER"; do
    plutil -replace CFBundleShortVersionString -string "$VERSION" "$info/Contents/Info.plist"
    plutil -replace CFBundleVersion -string "$BUNDLE_VERSION" "$info/Contents/Info.plist"
done
cp config/viewer.yaml "$VIEWER/Contents/Resources/"
ICONS=target/Porthole.iconset
rm -rf "$ICONS"
mkdir "$ICONS"
target/release/examples/icon "$ICONS"
iconutil --convert icns --output "$VIEWER/Contents/Resources/Porthole.icns" "$ICONS"
# The blue of buttons and switches, unless the user has chosen a color in System Settings.
package/compile-assets.sh "$VIEWER/Contents/Resources"
cp "$VIEWER/Contents/Resources/Porthole.icns" "$APP/Contents/Resources/"
cp target/release/{rdd,rd-ssh} package/{common,install,new-code,restart,stop,uninstall}.sh package/{agent,daemon,ssh}.plist "$HOST/"
cp config/{agent,daemon}.yaml "$HOST/"
plutil -lint -s "$HOST"/{agent,daemon,ssh}.plist {"$APP","$VIEWER"}/Contents/Info.plist
TIMESTAMP=(--timestamp=none)
[[ -z ${SECURE_TIMESTAMP:-} ]] || TIMESTAMP=(--timestamp)
sign() { codesign --force --options runtime "${TIMESTAMP[@]}" --sign "$IDENTITY" "$@"; }
# From the inside out, because the app's signature covers the rest.
if [[ $IDENTITY == - ]]; then
    sign "$APP"
else
    # macOS keeps the agent's rule with what the user allows it. The usual rule takes every version, so also those from before
    # 0.1.10, which obey whoever starts them. The service refuses the same ones.
    OLDEST=$(sed -En 's/^  oldest: ([0-9.]+).*/\1/p' config/daemon.yaml)
    codesign --force --timestamp=none --sign "$IDENTITY" "$APP"
    RULE=$(codesign --display --requirements - "$APP" 2>/dev/null | sed -En 's/^(# )?designated => //p')
    sign --requirements "=designated => ($RULE) and info[CFBundleVersion] >= \"$OLDEST\"" "$APP"
    package/check-agent-requirement.sh "$APP" "$OLDEST"
fi
sign --identifier "$DAEMON_ID" "$HOST/rdd"
sign --identifier "$SSH_ID" "$HOST/rd-ssh"
# Differs if anything of the host's part does.
BUILD=$(cd "$HOST" && find . -type f -print0 | sort -z | xargs -0 shasum -a 256 | shasum -a 256)
echo "${BUILD%% *}" > "$HOST/build"
sign "$VIEWER"
codesign --verify --strict "$APP" "$HOST"/{rdd,rd-ssh} "$VIEWER"
echo "Built $OUT, version $VERSION${PORTHOLE_TEST_BUILD:+, test build $PORTHOLE_TEST_BUILD}"
