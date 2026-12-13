# S1: our own Tailscale node as the host (throwaway spike)

Question: can the host join the tailnet by itself, connect directly, carry the traffic we need, and tell which
Tailscale user is calling? Plan and pass criteria: [docs/m0-plan.md](../../docs/m0-plan.md), sections S1 and S2.

The host runs our tailscale-rs fork and does not use the Tailscale app. The viewer uses ordinary sockets through the
Tailscale app, like the real one will. Only users in `allowed_users` get answers; tagged and unknown devices do not.

Set up the fork once with `../../patches/setup.sh`. It is upstream v0.7.1 plus our patches:

1. Look up which user a peer acts as (upstream issue #478).
2. Configurable UDP buffers (upstream issue #489).
3. Reconnect to Tailscale's servers after a network loss (upstream issue #439).
4. Stop trusting a certificate authority whose keys leaked (Tailscale bulletin TS-2026-013).
5. Ignore repeated handshakes (upstream issue #441).

With `forward` set, the host also passes a tailnet port on to a server on its own machine, such as SSH. Only allowed
users get through, and the server still does its own login. This keeps SSH working when the firewall blocks everything.

## Run

1. Build and copy: `cargo build --release -p s1-transport`, then copy the program, `config/host.yaml` and `save-key.sh`
   to a private folder on the host.
2. On the host, run `./save-key.sh` and paste a key tagged `tag:remote-desktop`. Fill in `host.yaml`.
3. On the host: `./s1-transport host host.yaml`
4. On the viewer: `s1-transport viewer config/viewer.yaml TEST`

| Test | Measures |
|---|---|
| `who` | which user and device the host thinks is calling |
| `rtt` | round trip times and lost packets |
| `loss` | host-to-viewer UDP loss at each rate |
| `tcp` | host-to-viewer TCP throughput |
| `watch` | gaps in the replies, to time recovery after the network drops |

To drop the host's network during `watch`, run `sudo ./drop-network.sh 60` on the host. It comes back by itself.

`tailscale ping` on the viewer tells whether the path is direct or relayed.

## Known security advisories

`cargo deny check advisories` reports three, all from tailscale-rs v0.7.1:

- RUSTSEC-2026-0620, curve25519-dalek: only the AVX-512 code is wrong. Apple silicon does not use it.
- RUSTSEC-2026-0543 (chrono) and RUSTSEC-2024-0436 (paste): unmaintained. Upstream has already replaced chrono.
