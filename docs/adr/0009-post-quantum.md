# ADR 0009: Post-quantum at every layer, and no fallback

- **Status:** accepted and in use on the mini (2026-12-14)
- **Test setup:** as in [ADR 0003](0003-tailscale-node-in-the-host.md), with the official Tailscale app 1.106.4 on the MacBook

## Decision

1. The host's Tailscale node uses the same post-quantum handshake as the official client (X25519 with ML-KEM-768). We ported it and
   invented nothing: the cryptography is Tailscale's own unfinished Rust code, the rest follows their Go client.
2. The classical handshake is not in the program: our fork leaves its code out unless somebody builds it with the feature
   `classical-fallback` (until `0.8.0+brianmacy.13` it was the other way round, with `post-quantum-only`). A device with Tailscale older than 1.106 cannot reach the host at all, and neither a setting nor Tailscale's servers can change that.
3. Our own QUIC encryption inside the tunnel stays ([ADR 0004](0004-post-quantum-quic.md)). It does not rely on Tailscale.

## What is post-quantum

| Connection | Against recording now and decrypting later | Proof of who it is |
|---|---|---|
| Screen, keyboard, mouse (QUIC) | yes, ML-KEM-768 | yes, ML-DSA-65 |
| Tailscale tunnel between host and viewer | yes, ML-KEM-768 | classical |
| SSH | yes, ML-KEM-768 or NTRU Prime | classical host key |
| TLS to Tailscale's control and relay servers | yes, ML-KEM-768 | classical certificates |

"Classical" in the last column means that somebody needs a working quantum computer **during** the attack. Recordings do not help them.
We cannot change these yet:

- **SSH host key:** OpenSSH 10.5 on the MacBook has ML-DSA keys, but the mini with macOS 26.6.2 has 10.3, without them. Once
  macOS brings them, create one and add it to `host_keys` in `daemon.yaml`.
- **Tailscale's device keys and certificates,** and Apple's code signing.

Inside the TLS to its control server, Tailscale runs a second, classical encryption. The outer one protects it.

## Checked

| Check | Result |
|---|---|
| The official client starts the handshake with our node | works, counted by its own `debug metrics` |
| Our node starts it | works, counted the same way |
| A device without it, or with it switched off on one side | refused, automatic test |
| The finished `rdd` | has only the name of the post-quantum handshake in it, not the classical one's; `package/build.sh` fails otherwise |
| Repeated attempts are marked as in the Go client | automatic test |
| TLS to `controlplane.tailscale.com` and `derp1.tailscale.com` | both agreed on X25519MLKEM768 |

The first try failed. Tailscale's unmerged code (#498) wrote the counter of the second encryption to the wrong byte, and its test
compared the code only with itself. The Noise specification (section 12.3) and the Go client agree on the right one.

## Sources

- [tailscale-rs #498](https://github.com/tailscale/tailscale-rs/pull/498) (BSD-3-Clause), Tailscale's wireguard-go (MIT) and client
  (BSD-3-Clause), the Noise Protocol Framework specification.
