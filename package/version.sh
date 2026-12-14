#!/bin/bash
# Print Porthole's version: the one in the workspace's Cargo.toml, which is the only place that has it. The app, the file name
# of the download and the release tag come from it.
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION=$(awk '/^\[/ { section = $0 } section == "[workspace.package]" && /^version *=/ { gsub(/[" ]/, ""); sub(/^version=/, ""); print; exit }' Cargo.toml)
[[ $VERSION =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "no version like 1.2.3 in [workspace.package] of Cargo.toml" >&2; exit 1; }
echo "$VERSION"
