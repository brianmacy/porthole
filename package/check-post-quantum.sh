#!/bin/bash
# Fail unless the program has the post-quantum handshake of Tailscale's tunnel, and not the classical one. Usage:
# check-post-quantum.sh [path of rdd]. See docs/adr/0009.
set -euo pipefail
cd "$(dirname "$0")/.."
RDD=${1:-target/release/rdd}
# The names of the handshakes that are compiled in.
HANDSHAKES=$(strings "$RDD")
[[ $HANDSHAKES == *Noise_IKhfs+psk2_25519+MLKEM768* && $HANDSHAKES != *Noise_IKpsk2* ]] ||
    { echo "$RDD must have the post-quantum handshake, and not the classical one" >&2; exit 1; }
echo "$RDD: only the post-quantum handshake"
