#!/bin/bash
# Take pictures of the app's windows in all their states, as PNGs in the folders light and dark of FOLDER. They open and close
# on this screen for about half a minute. Some are in the README. Usage: pictures.sh FOLDER
set -euo pipefail
mkdir -p "$1"/{light,dark}
OUT=$(cd "$1" && pwd)
cd "$(dirname "$0")/.."
cargo build -q --locked -p mac-sys --example looks --example icon
# In an app of its own, because its icon and colors come from there.
APP=target/Pictures.app/Contents
rm -rf target/Pictures.app target/Pictures.iconset
mkdir -p "$APP"/{MacOS,Resources} target/Pictures.iconset
target/debug/examples/icon target/Pictures.iconset
iconutil --convert icns --output "$APP/Resources/Porthole.icns" target/Pictures.iconset
package/compile-assets.sh "$APP/Resources"
cp package/viewer-Info.plist "$APP/Info.plist"
plutil -replace CFBundleExecutable -string looks "$APP/Info.plist"
plutil -replace CFBundleIdentifier -string io.github.brianmacy.porthole.pictures "$APP/Info.plist"
plutil -remove CFBundleURLTypes "$APP/Info.plist"
cp target/debug/examples/looks "$APP/MacOS/"
"$APP/MacOS/looks" "$OUT/light" -NSRequiresAquaSystemAppearance YES
"$APP/MacOS/looks" "$OUT/dark"
