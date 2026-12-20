#!/bin/bash
# Make a code that lets one new device connect to this Mac. Run it here or over SSH, without sudo: it asks for the password
# itself. Enter the code on the new device. Porthole's settings run this too, and read only the first line.
set -euo pipefail
cd "$(dirname "$0")"
source common.sh
# As the service, which has to read the code.
exec sudo -u "$SERVICE_USER" ./rdd new-code daemon.yaml
