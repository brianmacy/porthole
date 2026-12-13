# ADR 0003: The host is its own Tailscale node

- **Status:** accepted for continuing to S2 (2026-12-13); three checks are still open, see below
- **Spike:** S1, code in [spikes/s1-transport](../../spikes/s1-transport)
- **Test setup:** Mac mini M1, macOS 26.6.2, on Ethernet and Wi-Fi; MacBook viewer on the same network, using the
  Tailscale app 1.106.4. The MacBook blocks all incoming connections; the mini did not during this test.

## Decision

1. The host embeds tailscale-rs v0.7.1 from our fork and joins the tailnet as its own device, `tag:remote-desktop`. It
   does not use the Tailscale app on the Mac.
2. The viewer uses ordinary sockets through the Tailscale app.
3. The host looks up the caller's Tailscale user from the source address and answers only users on the list. Unknown
   users, tagged devices and failed lookups are refused. The lookup is repeated every 5 s.
4. The fork carries three patches, in [patches/tailscale-rs](../../patches/tailscale-rs): peer users (#478), UDP buffer
   sizes (#489), and reconnecting after a network loss (#439).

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

- **Slow after being idle.** After 200 s without traffic the host took 16 to 19 s to answer; after 150 s it was fine. The
  viewer kept using an encrypted session that the host had already dropped. Why the two disagree is not known yet.
  Restarting the host has a similar effect for 4 to 5 s.
- **Device approval.** This tailnet requires new devices to be approved. tailscale-rs reports that as "auth key
  rejected". The service should say it is waiting for approval, and keep trying.
- **CPU** is high for the rate. Sending one datagram at a time may be the reason; not investigated.

## Not tested or not explained

- Both Macs blocking incoming connections, and speed over DERP. Both belong to S2.
- In the second network-drop run about 9 s of replies at the start are missing, before the network went down. The test
  did not report it then; it does now. Repeating the sequence twice did not reproduce it.
- The 1.9% loss at 20 Mbit/s happened once, right after a restart.

## Sources

- Our own test logs. tailscale-rs source and issues (BSD-3-Clause), and Tailscale's public documentation.
