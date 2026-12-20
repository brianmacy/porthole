#!/bin/bash
# Compile the app's colors into a folder, as its Assets.car. Needs Xcode. Usage: compile-assets.sh FOLDER
set -euo pipefail
cd "$(dirname "$0")/.."
xcrun actool package/Assets.xcassets --compile "$1" --platform macosx --minimum-deployment-target 26.0 \
    --accent-color AccentColor --output-partial-info-plist target/assets.plist --errors --warnings >/dev/null
