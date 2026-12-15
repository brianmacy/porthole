# Connectivity plan: more direct paths from away

**Status:** the design is approved (2026-12-15, [ADR 0017](adr/0017-finding-a-direct-path.md)). Step 2b waits for a test between the two Macs. Nothing is built yet. This file goes away when the plan is
done, as the earlier ones did.

Today almost every connection from away goes through Tailscale's relay (DERP), with a round trip of 90 to 100 ms instead of 8 to 9.

## Steps

Sizes are first guesses of the changed lines, tests included: S up to 300, M up to 1000, L more.

| Step | You can | Fork branch | Size | Needs |
|---|---|---|---|---|
| 1. Fixed port | make a router rule for Porthole's own traffic | `fixed-udp-port` | S | |
| 2. See the path | read in the title and the log whether a relay is used | `path-changes` | S | |
| 2b. Repair one peer | connect directly also while another device is, though macOS blocked you | `rebind-blocked-socket` | S | 1 |
| 3. All outside addresses | connect directly from more networks | `netcheck-stun` | M | 1, 2b |
| 4. Best DERP region | trust that the relay is a near one, also after an outage | `derp-home-region` | M | 3 |
| 5. Port mapping | connect directly to a home with one router that changes ports; turn it off in the settings | `port-mapping` | L | 1, 2b, 3 |
| Deferred: peer relays | | `peer-relay-client` | L | a device that can be the relay |

Steps 1, 2 and 2b make one release of the fork together, because step 2 shows whether the others work, and steps 3 and 5 make blocks by macOS more
frequent. Each later step is a release of its own.

**For every step:**

1. A branch of the fork off upstream's `main`, as in [ADR 0003](adr/0003-tailscale-node-in-the-host.md#our-fork), or off the branch it needs. Ported from Go, with Go's tests
   where there are any. Upstream's checks pass.
2. Merge into the fork's `main`, raise its version, try Porthole against it with `--config 'patch…'`. Then tag it and raise the tag in `Cargo.toml`.
   Pushing and tagging need the owner's yes.
3. In Porthole: `cargo fmt`, `cargo clippy`, `cargo test`, `cargo deny check`. Rows for the branch in ADR 0003, results in ADR 0017.
4. On the mini: installing a build needs the owner's yes each time. No restarts of the Mac.

## Testing on the mini

The firewall stays on "Block all incoming connections" on both Macs. Before and after each test,
`/usr/libexec/ApplicationFirewall/socketfilterfw --getblockall` has to say so.

| Place | Viewer's connection | Who |
|---|---|---|
| A | home Wi-Fi | anybody |
| B | the phone's hotspot | the owner |
| C | another Wi-Fi, such as a café or a friend's | the owner |

For each place, before step 1 and after each step: `tailscale netcheck` on the viewer, then connect and use it for two minutes, and
`tailscale ping` the node. Note direct or relay, the round trip, and how long it took to get direct. Addresses stay out of the repository.

Going from home to the hotspot and back while connected has to work as well as in ADR 0003: the session survives.

## 1. Fixed port

- **Fork:** `udp_port` in `src/config/mod.rs`, passed on to `ts_runtime/src/direct.rs`. `Socket::bind` tries that port, then any. `reopen` keeps its
  port as today.
- **Porthole:** `udp_port` in `tailnet::Config` and `config/daemon.yaml`, 41642.
- **Tests:** the port is used; taken by another socket, the node takes another one and logs it; after `reopen` it is the same.
- **Done when** `lsof -nP -iUDP` on the mini shows `rdd` on 41642, also after the network was away.
- **Then, by the owner:** add packets *from* UDP port 41642 to the router's rule for Tailscale. Before the rule, about half of the STUN servers see the second
  line; with it, all should see the first. If not, see the limit in
  [ADR 0017](adr/0017-finding-a-direct-path.md#1-a-fixed-port).

## 2. See the path

- **Fork:** one INFO line for each change, from `path_discoverer.rs` and `multiderp`, under one log target.
- **Porthole:** that target in `log` of `daemon.yaml`. In the viewer, `Peer` in `tailnet.rs` reads `CurAddr`, `Relay` and `PeerRelay` of
  `tailscale status --json`, and `session.rs` puts the words into the title, together with those for copying. A line in the user guide.
- **Tests:** real answers of `tailscale status`, with made-up names and addresses: direct, relay, not connected yet. One line for each change and none without one.
- **Done when** going to the hotspot and back shows the right words within 10 s, and the log on the mini has the same changes.

## 2b. Repair one peer

- **First, between the two Macs,** before any code: the script of 2026-12-15 with the mini as the other side. It needs no new build and changes no setting.
  The mini sends 20 packets per second to a socket that has not sent yet. Then a second socket on the same port, connected to the mini, sends. Both
  directions have to work within a second, while a third device keeps its connection over the first socket. The same the other way round, and
  over IPv6 with link-local addresses. If it fails, the repair stays as it is, and step 5 has to be decided again.
  Tried on 2026-12-15 without a result, see [ADR 0017](adr/0017-finding-a-direct-path.md#not-tested-or-not-explained): on the mini the script has to be
  started in Terminal, or by root, not over SSH.
- **Fork:** `Socket::bind` in `ts_runtime/src/direct.rs` sets `SO_REUSEPORT`. `send` looks for a socket of that address first. `should_rebind` asks whether
  the socket is dead and no longer looks at `has_direct_path`. The limits are in [ADR 0017](adr/0017-finding-a-direct-path.md#2b-repairing-one-peer).
- **Tests:** a connected socket gets the packets of its address and the shared one all others; the limits on number, time and repeats; a change of network closes them; a
  dead socket is opened again on the same port; another user can't open the port.
- **Done when,** on the mini, with a second device connected directly: the viewer goes to the hotspot and back, is direct again within 10 s, and the
  second device's path does not change in the log.

## 3. All outside addresses

- **Fork:** `stunner.rs` becomes a report as in Go's netcheck: several servers at once, one socket for each of IPv4 and IPv6, counted answers, "varies" and IPv6.
  `direct.rs` publishes a list in place of one address, with the types that Tailscale's server knows (`Stun`, `Stun4LocalPort`).
  `control_runner.rs` sends the rest in `NetInfo`. `path_discoverer.rs` fills `endpoints_cmm`, and
  pings before it sends "call me maybe".
- `ts_netcheck/src/stun.rs`: no `unwrap` on what came from the network, DEBUG in place of ERROR, and a fuzz test.
- **Tests:** local STUN servers that give the same address, different ones, none, garbage, and an answer nobody asked for. Addresses go away after their time.
- **Done when** Tailscale's admin page lists the addresses of both lines for the node (or only the first line's, once the router's rule
  catches them all), and place C gives a direct path if `netcheck` there says `MappingVariesByDestIP: false`. Place B is noted, not required.

## 4. Best DERP region

- **Fork:** `derp_latency.rs` keeps the reports of 5 minutes and applies Go's rule. The measurement over HTTPS runs in a task of its own and only when
  STUN gives nothing.
- **Tests:** Go's table of cases for the rule, the 43 and 29 ms of 2026-12-15 (stays), 43 and 20 ms (moves), a region that fails and
  comes back. With tokio's paused time. An unchanged region sends nothing to Tailscale's server.
- **Done when** the node stays a day on the mini with at most a few changes of region, each explained by the times in the log.

## 5. Port mapping

Two parts. The first changes nothing for anybody until the second.

**5a. The fork, off by default there:**

- A new crate `ts_portmapper` with a pure parser for each protocol, and one actor that looks for the router, asks, renews and releases.
  `port_mapping` in `Config`. The gateway comes from `ts_netmon`. `NetInfo` gets `UPnP`, `PMP`, `PCP` and `HavePortMap`.
- `roxmltree` through `cargo deny`.
- Fuzz tests for NAT-PMP, PCP, SSDP, the device description and the SOAP answers, and for packet type, disco and the WireGuard
  handshake. One hour each before the release, a minute each in CI.
- **Tests:** the recorded router answers that come with Go's tests. `miniupnpd` (BSD-3-Clause) in a Linux network namespace as a real router for
  all three protocols: map, renew, release, router restarted, outside address private. On a router that changes ports: a connection through the mapping,
  once with the node sending first and once with the peer.
- A test that sends packets of a stranger to the node and gets no answer.

**5b. Porthole:**

- `port_mapping` in `host::Choices`, on if the line is missing, and in `config/choices.yaml`. `daemon` passes it to `tailnet`.
- The switch in `this_mac.rs`: an `Id`, the `Draft`, the row in **Access** with the words from
  [ADR 0017](adr/0017-finding-a-direct-path.md#the-switch), and the example `looks.rs` for the picture in the README.
- `rdd` ends in an orderly way on SIGTERM, with `Device::shutdown` and a limit of 3 s, which releases the mapping. To check first: what
  `launchctl kickstart -k` in `install.sh` sends. If it is SIGKILL, the script sends SIGTERM itself and waits.
- **Tests:** an old `choices.yaml` without the line loads and means on; the switch is a change that can be applied and reverted; it gives no
  warning; an update keeps "off".
- **Words,** which go in with the code:
  - `SECURITY.md`, first point: "Somebody on the internet, or in your own network, gets no answer from the other Mac through Porthole. If the firewall
    blocks all incoming connections, their packets do not even reach Porthole."
  - User guide, Security: "**Porthole may ask your router to open one port.** It leads only to Porthole's encrypted connection, which does
    not answer strangers. For the strictest setup, let macOS's firewall block all incoming connections, or turn off **Ask the router for a direct
    connection** in **Settings → This Mac**."
  - Release notes: that it is new, on by default, and where to turn it off.
- **Done when,** on the mini: the log says once that the router has no public address and that nothing was mapped, the router has no entry from
  Porthole, the switch works in both directions, and places A to C are as before.
- **Not possible here:** a mapping on a real router with a public address. Before the release, somebody with one router should try it, or
  the release notes say that it was tested only against `miniupnpd`.

## Deferred: peer relays

Starts when the tailnet has a device that the viewer can reach from anywhere. The design is in
[ADR 0017](adr/0017-finding-a-direct-path.md#deferred-peer-relays). Place B decides how much it is worth: if the phone's network changes the port for each
destination and has no IPv6, nothing else gives a direct path there.

## Open for the owner

- Start the script of step 2b in Terminal on the mini.
- The router's rule after step 1.
- `tailscale netcheck` on the hotspot: the lines `MappingVariesByDestIP` and `IPv6`.
- Who can try step 5 in a home with one router.
