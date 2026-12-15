# ADR 0004: Everything runs over post-quantum QUIC

- **Status:** accepted (2026-12-13). How the two sides get to know each other's keys is now in
  [ADR 0007](0007-finding-and-pairing.md)
- **Spike:** S9, code in [spikes/s9-quic](https://github.com/brianmacy/porthole/tree/f468c856ecd1692e4e0ecada6eabe1af2cf10399/spikes/s9-quic), removed since
- **Test setup:** as in [ADR 0003](0003-tailscale-node-in-the-host.md), direct path, MacBook on Wi-Fi. Plain UDP and QUIC
  were measured through the same Tailscale node.

## Decision

1. Video, input, clipboard and files run over QUIC (`quinn`) with TLS 1.3 (`rustls`, `aws-lc-rs`), inside the Tailscale
   tunnel.
2. The only key exchange is X25519MLKEM768. There is no classical fallback.
3. Host and viewer prove their identity with pinned **ML-DSA-65** keys. The earlier plan to start with classical
   signatures is dropped, because the support is ready.
4. The cipher is AES-256-GCM. rustls also insists on AES-128 in the list, because QUIC uses it for its first packets; the
   host picks by its own order, and a test checks that a session gets AES-256.
5. No session resumption and no early data, so every connection proves both keys.
6. The host asks the Tailscale allowlist before it starts any cryptography.

## Results

| Connect to first answer, 50 connections each | p50 | p95 | Worst | Bytes sent + received |
|---|---|---|---|---|
| Classical signatures (ECDSA P-256) | 21 ms | 106 ms | 115 ms | 4.5 + 2.2 KB |
| ML-DSA-65 | 33 ms | 83 ms | 86 ms | 13.4 + 11.0 KB |
| ML-DSA-65, final build | 34 ms | 173 ms | 188 ms | 13.5 + 11.0 KB |

| Round trip, 12,000 at 100/s, sent at the same moments | p50 | p95 | p99 |
|---|---|---|---|
| Plain UDP | 8.7 ms | 31.9 ms | 52.4 ms |
| QUIC | 9.4 ms | 32.9 ms | 53.3 ms |

Compared pair by pair, QUIC added 0.2 ms at p50 and 3.3 ms at p95. The second number includes ordinary jitter between
two packets.

| Host to viewer | Plain UDP | QUIC |
|---|---|---|
| Lost at 20 Mbit/s | 0% | 0% |
| Lost at 50 Mbit/s, 8 runs | 0 to 0.05% | 0% in 7 runs, 1.6% in one |
| Lost at 100 Mbit/s, 1 run | 7.4% | 0.02% |
| CPU at 20 / 50 / 100 Mbit/s, share of one core | 43 / 91 / 122% | 50 / 92 / 115% |

| Bulk speed | Host to viewer | Viewer to host |
|---|---|---|
| QUIC, 1 MiB receive buffer, 3 runs | 261 to 341 Mbit/s | 88 to 255 Mbit/s |
| QUIC, tailscale-rs's default 4 KiB buffer, 2 runs | 98 and 324 Mbit/s | 5 Mbit/s |
| Plain TCP through tailscale-rs (S1) | 37 and 40 Mbit/s | not measured |

Memory grew to 105 MB after the bulk transfers, against 23 to 28 MB in S1.

## Against the pass criteria

| Criterion | Result |
|---|---|
| X25519MLKEM768 every time | met, 150 of 150 |
| A classical-only client is refused | met, "no key exchange in common"; an unknown key is refused too |
| Under 2 ms added at p95 | met, 1.0 ms between the two p95 values |
| Under 1 s to connect on a direct path | met, 188 ms at worst |

## Is ML-DSA ready?

Yes, for keys we pin ourselves. It is a finished NIST standard (FIPS 204). `aws-lc-rs` declared its interface stable in
1.18 (August 2026), and `rustls` turned it on by default in 0.23.44 (September 2026). The document that adds it to TLS 1.3
is still an Internet-Draft, so its code numbers could in theory change; we control both ends and can update them together.

## What this means for the design

- **Keep our larger UDP receive buffer.** With the default, traffic to the host drops to 5 Mbit/s. Needs our fork until
  #489 is fixed.
- **Use QUIC streams for bulk data, never TCP through tailscale-rs.**
- **Fix the packet size at 1252 bytes** (`min_mtu`). After heavy loss quinn otherwise shrinks its packets, and datagrams
  of 1200 bytes no longer fit.
- **Keep quinn up to date.** It had eleven published flaws in 2026, most of which let a peer crash it or exhaust its memory.
  The versions used here have the fixes. The real service should also drop packets from devices that are not on the list
  before quinn sees them; the spike checks only new connections.
- **CPU is still high** and comes from the Tailscale node, not from QUIC: plain UDP costs about the same.

## Not tested

- How QUIC over DERP does at high rates. It works, also while switching networks, see
  [ADR 0003](0003-tailscale-node-in-the-host.md#through-the-relay-and-switching-networks).
- Connecting with lost packets on purpose. ML-DSA sends about four times as much as ECDSA while connecting.
- Priorities between video, input and files. That belongs to the `mux` crate.

## Sources

- Our own test logs.
- Documentation, release notes, security advisories and source of `quinn`, `rustls`, `aws-lc-rs` and `rcgen` (MIT, Apache-2.0,
  ISC).
- FIPS 204, RFC 9001, and the status page of
  [draft-ietf-tls-mldsa](https://datatracker.ietf.org/doc/draft-ietf-tls-mldsa/06/).
