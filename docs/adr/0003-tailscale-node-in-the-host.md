# ADR 0003: The host is its own Tailscale node

- **Status:** accepted for continuing to S2 (2026-12-13); three checks are still open, see below
- **Spike:** S1, code in [spikes/s1-transport](../../spikes/s1-transport)
- **Test setup:** Mac mini M1, macOS 26.6.2, on Ethernet and Wi-Fi; MacBook viewer on the same network, using the
  Tailscale app 1.106.4. The MacBook blocks all incoming connections; the mini did not during this test.

## Decision

1. The host embeds tailscale-rs from our fork and joins the tailnet as its own device, `tag:remote-desktop`. It
   does not use the Tailscale app on the Mac.
2. The viewer uses ordinary sockets through the Tailscale app.
3. The host looks up the caller's Tailscale user from the source address and answers only users on the list. Unknown
   users, tagged devices and failed lookups are refused. The lookup is repeated every 5 s.
4. We use [our own fork](#our-fork) of tailscale-rs, which follows upstream's `main`.

## Our fork

[Our fork](https://github.com/brianmacy/tailscale-rs)'s `main` is upstream's `main` with these change sets merged, each on its own
branch. Based on upstream's `850e4b7` since 2026-12-14; the results below are from v0.7.1 with the first four.

| Branch | Change | Upstream |
|---|---|---|
| `user-of-a-peer` | tells which user a peer acts as | #478 |
| `udp-buffer-sizes` | configurable UDP buffers | #489 |
| `network-loss-recovery` | reconnects after a network loss | #439 |
| `security-fixes` | ignores repeated handshakes; does not trust a certificate authority whose keys leaked | #441, TS-2026-013 |
| `ssh-host-keys` | announces SSH host keys, see [ADR 0008](0008-ssh-and-restarts.md) | |
| `post-quantum-handshake` | WireGuard's post-quantum handshake as in Tailscale 1.106, see [ADR 0009](0009-post-quantum.md) | #498, #531, #532 |
| `require-post-quantum` | a build feature that leaves the classical handshake out | |

Upstream accepts code only from Tailscale's employees for now, so the fork is where these live. When upstream solves one itself, its
branch goes away.

Versions are upstream's number and the number of our release on top of it, such as `0.8.0+brianmacy.1`. The node reports that to
Tailscale, and the release has a tag of the same name, which Porthole's `Cargo.toml` asks for. The tag has no `v` in front, because
upstream's workflows publish packages for tags that start with it. For a new release: merge the branches into the fork's `main`,
raise the version there, tag it, and change the tag here. To try a change before that, build with
`--config 'patch."https://github.com/brianmacy/tailscale-rs".tailscale.path="forks/tailscale-rs"'`.

### Compared with Tailscale 1.106.5

Checked on 2026-12-14 against Tailscale's security bulletins of 2025 and 2026 and its changelog from 1.96.2 on. Not checked: the
changelog from 1.82 to 1.95, older bulletins, and how the fork reads disco messages.

| Gap in the fork | What it means for us | Status |
|---|---|---|
| Nothing limits floods of WireGuard handshakes, which wireguard-go does with cookies and a limit per address | whoever can reach the node and knows its public key can keep its processor busy, but does not get in | open |
| Invalid handshakes are logged as errors | the same flood fills the log | open |
| Peers whose key has expired are kept | Tailscale's servers should already leave them out | open |
| Tailnet Lock is not checked | matters only for a tailnet that uses it | open; the README should say so |

The other bulletins concern parts that the fork or our host does not have, or are fixed in the fork.

## Results

| Measurement | Result |
|---|---|
| Start to listening, 10 starts | 1.4 to 2.1 s |
| Listening to a direct path, 10 starts | all within 2.1 s |
| Round trip, 100 packets/s for 10 minutes | p50 8.0 ms, p95 31 ms, p99 54 ms, worst 520 ms; 0 of 60,000 lost |
| Same for 2 minutes / plain ping at the same time | p50 8.6 / 3.8 ms, p95 39 / 24 ms, p99 71 / 50 ms |
| TCP, host to viewer | 37 and 40 Mbit/s |
| Memory | 23 to 28 MB |
| CPU, share of one core | idle under 1%; 41% at 20 Mbit/s, 87% at 50, 88% at 200 |

| UDP, host to viewer | 5 | 10 | 20 | 50 | 100 | 200 Mbit/s |
|---|---|---|---|---|---|---|
| Lost, first run | 0% | 0% | 0% | 0% | 0% | 0.22% |
| Lost, second run | | | 1.9% | 0% | | 0.46% |

| Network down for 60 s | v0.7.1 | With our patch |
|---|---|---|
| Traffic returns after the network does | 19 s | about 5 s, worked out from the reply count |
| Back online with Tailscale | never; still offline 6 minutes later | yes |
| DERP connection reopened | no | yes |

The host opened two UDP sockets on the Mac and no listening TCP port.

## Against the pass criteria

| Criterion | Result |
|---|---|
| Direct within 10 s in 9 of 10 starts | met, 10 of 10 |
| Under 0.5% loss at 50 Mbit/s | met, 0% twice |
| Correct user and device every time | met, with the one user this tailnet has |
| A user not on the list is refused | met: no UDP answer, TCP closed |
| A tagged device is refused | unit test only |
| Recovery within 30 s | met |
| p95 within 3 ms of the Tailscale app's | not measured; the app on the mini was offline |

## Problems to fix before the real service

- **Slow after being idle: fixed.** After 200 s without traffic the host took 15 to 19 s to answer. The cause was the
  repeated-handshake bug (#441): the old version went silent for 15.3 s in both runs of a direct comparison, and the
  fixed one answered at once after 200 s (twice) and after 10 minutes (once).
- **After a restart** the host still takes 2 to 6 s to answer.
- **Device approval.** This tailnet requires new devices to be approved. tailscale-rs reports that as "auth key
  rejected". The service should say it is waiting for approval, and keep trying.
- **CPU** is high for the rate. Sending one datagram at a time may be the reason; not investigated.

## Security compared with Tailscale's Go client

Checked 2026-12-13: tailscale-rs v0.7.1, and Tailscale's security bulletins for 2025 and 2026 plus the earlier ones about
the core protocol.

- **Maintenance:** written by Tailscale staff; 122 commits in the last three months; ten releases from May to November.
  It calls itself a work in progress. We found no mention of an outside security audit, and it has published no security
  advisories of its own.
- **Bulletins:** most are about parts tailscale-rs does not have or we do not use: Tailscale SSH, Serve, the web
  interface, the Kubernetes operator, subnet routers and the desktop apps. Others were fixed on Tailscale's servers.
- **Source addresses** are checked against the sending device before the packet filter runs, which is what our user
  lookup depends on. The packet filter is enforced.

| Gap in tailscale-rs | Effect on us | What we do |
|---|---|---|
| Repeated handshakes were accepted (#441) | Interrupted connections being set up; does not expose data | Fixed in the fork |
| Trusted eMudhra's certificates, whose keys leaked (TS-2026-013) | Someone in the network path could pose as Tailscale's servers | Fixed in the fork |
| Tailnet Lock is not enforced | None unless it is turned on; then this host would ignore it | Keep in mind; not needed now |
| A device's expired key is not checked locally (TS-2023-002) | We rely on Tailscale's servers to drop expired devices | Check it in our service |
| No outside audit found | An undiscovered flaw in the tunnel could expose the host | Our own encryption and pinned keys (S9), and the macOS login, do not depend on it |

A device that signs in again gets a new key. From reading the code, the host may keep using the old key for part of the
handshake until it restarts. This has not been tested.

Before each release: merge upstream's `main`, run `cargo deny check`, and read new security bulletins.

## Not tested or not explained

- Both Macs blocking incoming connections, and speed over DERP. Both belong to S2.
- In the second network-drop run about 9 s of replies at the start are missing, before the network went down. The test
  did not report it then; it does now. Repeating the sequence twice did not reproduce it.
- The 1.9% loss at 20 Mbit/s happened once, right after a restart.

## Sources

- Our own test logs. tailscale-rs source and issues (BSD-3-Clause), and Tailscale's public documentation.
