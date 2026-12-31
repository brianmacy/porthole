# ADR 0017: Finding a direct path

- **Status:** design approved by the owner (2026-12-15), and [step 2b](#2b-repairing-one-peer) after it, on the same day.
  All steps are built (2026-12-16): 1, 2 and 2b in the fork's `0.8.0+brianmacy.9`, the fix for [the node that hung](#the-node-that-hung) in
  `.10`, and steps 3, 4 and 5 in `.11`, `.12` and `.13`. None has been tried on the mini yet. The steps are in the [plan](../connectivity-plan.md)
- **Closes:** the open rows of [ADR 0003](0003-tailscale-node-in-the-host.md#finding-a-direct-path-compared-with-go)

## Decision

Port from Tailscale's Go client what our fork lacks, in this order:

1. **A fixed UDP port** for the node, so that a router can have a rule for it.
2. **A log line for every change of path,** and a note in the viewer's title while the connection goes through a relay.

   **2b. Repair only the peer that macOS's firewall blocks,** not the socket that all peers share. Steps 3 and 5 need this.
3. **STUN as in Go:** ask several servers, over IPv4 and IPv6, and publish all outside addresses.
4. **The DERP region measured again and again,** with Go's rule against flapping.
5. **Port mapping** with UPnP, NAT-PMP and PCP, on by default, with a switch in **Settings → This Mac**.

**Peer relays are designed here but deferred** until the tailnet has a device that can be one.

These stay as they are: the firewall on "Block all incoming connections", the Tailscale app on both Macs, no servers of our own, and
no relays but Tailscale's DERP and devices of the tailnet.

## What is wrong at home

`tailscale netcheck` says `MappingVariesByDestIP: true`. We took that for a router that gives each destination a new outside port. It
is something else. Measured on 2026-12-15 from the viewer's Mac, in the same network as the mini:

| Question | Answer |
|---|---|
| Who is connected to the internet? | Not the inner router. Its own outside address is a private one. An outer router in front of it spreads traffic over two internet lines |
| Does a line change the port for each destination? | No. In 24 of 24 tests with one socket and up to 27 servers, each line showed one port for all. On the first line it was the local port |
| So why "varies"? | About half of the servers saw the first line's address and half the second's |
| How long does an idle port stay? | 25 s in 4 of 4 tests. After 45 to 240 s, 9 of 16 had changed |
| Do the routers answer port-mapping requests? | The inner one by UPnP only. The outer one did not answer from behind the inner one |
| IPv6 | no global address |

### Why the router's rule for Tailscale does not catch it

The outer router has a rule that sends Tailscale's traffic through the first line while that works. It catches packets **to** UDP port
41641, the official client's usual port, and nothing else that we tried:

| UDP packets to port | Took the first line |
|---|---|
| 41641 | 24 of 24 |
| 41642 | 12 of 24 |
| 3478, which is STUN | 13 of 24 |
| 50000 | 12 of 24 |
| 12522 | 11 of 23 |

A packet from the mini goes to whatever port the viewer's router or phone network has given the viewer, which is rarely 41641. STUN
goes to 3478. Both are spread over the two lines. The port that a packet comes **from** does not help today either: the fork takes
any free port, so there is nothing to make a rule for. The official client has the same problem here: it
publishes addresses on both lines.

TCP, which carries DERP, could not be measured this way.

## The node that hung

On 2026-12-15 at 5:35 PM ET the mini's node stopped answering pings, and every connection went through DERP from then on, also at home. The
service kept running. Three faults of upstream's code led to each other:

1. When Tailscale's server did not answer an update, the node connected again but kept the old connection's list of devices. The server allows one, ended
   the old one, and that made the node connect again. This went on for 48 minutes, every 20 to 100 s.
2. Each time, the node subscribed once more to its own news about DERP regions. So one change was sent to the server once for every past reconnect.
3. The parts of the node send each other messages over a bus, and both the bus and each part had room for 64. With both full, they waited for each other.

A replay with a server on the same Mac hangs the old version within 10 s of the first change, for good. The log of the mini fits it, but is not detailed
enough to prove that it was the same.

**Fixed** in the branch `control-reconnect-hang`: the old list ends with its connection, a new subscription replaces the old one, and the bus no longer waits for a
part that is slow. What that part has no room for goes into a queue of its own, with a limit:

| Message | When too many wait | Price |
|---|---|---|
| a state, such as the latency of the regions or the best path | only the newest stays | a part may never see the states in between |
| a packet, such as a ping of a peer | of more than 256, the oldest are dropped, and the log says how many | during a flood, pings of others get lost too |
| a list of devices, of which each change counts | its sender waits, which nobody else does for | Tailscale's server has to wait while we are busy |

**A queue without a limit** would have been simpler, but then a peer that floods the node could take all memory.

A test of a whole node under a flood showed that this was already so before the bus: the queues for packets had no limit, and reading from the
socket did not end while more came. The branch `bounded-packet-queues` limits both. Measured on the viewer's Mac with four senders on the same
Mac, about 5 million packets in 20 s, and 10 honest pings per second:

| Flood | Before: memory | Before: pings answered | After: memory | After: pings answered |
|---|---|---|---|---|
| pings of a stranger | 924 MB | almost nothing ran | 9 MB | 142 of 198 |
| junk | 4.3 GB | 3 of 83 | 23 MB | 171 of 198 |
| pings of a peer | 4.3 GB | 1 of 193, and none in the 3 s after it | 24 MB | 110 of 197 |

After the flood all pings are answered at once. The limits cost no speed: two nodes on one Mac reach 570 to 690 Mbit/s over TCP and lose nothing at
500 Mbit/s over UDP, with and without them.

## What macOS's firewall allows

With "Block all incoming connections", a packet gets in only from an address and port that our socket has sent to first. If the other
side's packet comes first, macOS blocks that address and port until the socket is opened again or both sides
have been silent for a while. Both were
[tried between the two Macs](0003-tailscale-node-in-the-host.md#through-the-relay-and-switching-networks).

More about the block, measured on 2026-12-15 on the viewer's Mac (macOS 27.2.1) with a small script. The router was the other side: it
answers a search sent to everybody from an address that the socket has not sent to.

| Question | Answer |
|---|---|
| What is blocked? | one address and port. A DNS query from the same socket was answered meanwhile |
| Is the socket dead? | no. macOS says so if asked (`SO_ISDEFUNCT` is 0), and needs no administrator for it |
| How long? | until nobody has sent for a while. After up to 10 s of silence it was always still there (15 of 15), after 12 to 22 s in 11 of 30 tests, after 24 to 27 s in 1 of 10. With a packet every 3 s it was still there after 45 s. So waiting is no repair |
| How long does a permission last? | at least 120 s of silence |
| What about a second socket on the same port, connected to the blocked address, that sends first? | it works in both directions, while the first socket stays open and serves the others |

Then with a script that plays both sides, with another connection on the first socket all the time:

| Between the two Macs, each one blocked in turn, over IPv4 and over IPv6 with link-local addresses | All four cases |
|---|---|
| Packets that come first are blocked, and the socket lives | yes |
| The second socket gets through while the other Mac keeps sending | yes, in both directions, the first packet within 55 ms at 20 packets per second, twice in a row |
| The other connection on the first socket meanwhile | no packet lost |
| After the second socket is closed, the same repair again | works |
| The first socket opened again instead, while the other connection keeps sending | **that connection is blocked too** |

Tailscale describes the same in tailscale/tailscale#23124: macOS marks one connection, and the socket stays healthy for all other peers. That
all peers fail at once comes from the official client. It opens its one socket again and forgets the paths of all peers. Whoever keeps
sending then reaches the new socket first and is blocked too, see tailscale/tailscale#23123.

So the viewer's outside port must be known **before** its first packet. That decides what can help:

| Viewer's network | Home router | Direct path with "Block all" on |
|---|---|---|
| one outside port for all destinations | the same | yes, once both sides know all addresses (step 3) |
| one outside port for all destinations | a new port for each destination | with a port mapping (step 5) |
| a new port for each destination, as in many phone networks | any | **no, not even with a port mapping.** It brings the packet to the Mac, and macOS drops it. Only IPv6 or a peer relay avoids DERP |
| IPv6, if the home has it too | | yes: nobody changes the ports, so both sides know them |

Without "Block all", a port mapping helps in the third row too.

## 1. A fixed port

- **Fork,** branch `fixed-udp-port`: `Config` gets `udp_port`, 0 for any. As in Go's `bindSocket`, the node tries that port, then the
  one it had, then any free one. It says so in the log if the port was taken. IPv4 and IPv6 use the same number. It tries a taken port for
  0.1 s: a port that was just closed stays taken while the same program starts another one, which has copies of the sockets for a moment.
- **Porthole:** `udp_port: 41642` in the `tailnet` part of `daemon.yaml`. The Tailscale app on the same Mac uses 41641.
- **What it gives us:** a rule for packets **from** UDP port 41642 is now possible. The code alone does not change which line is
  used. The rule is the owner's to make.
- **Its limit:** the inner router translates the port too. On the first line, the number was kept for every new socket we tried, but after a
  pause some got a new one. We don't know from which router. The node sends at least every 26 s, which should avoid that. If the rule
  still misses packets, only a rule for all UDP from the inner router is sure.
- **Risk:** small. The number is easier to guess, but a stranger's packet is dropped by the routers and the firewall as before. The socket is opened
  again on the same port, as today, not on a new one as tailscale/tailscale#23123 proposes: the other Mac's firewall would block a new one.

## 2. Seeing the path

- **Fork,** branch `path-changes`: one line at level INFO when the way to a peer changes between direct, with the round trip, and DERP, with
  the region, and one when the home region changes. It names the peer, not its address. The first line for a peer comes when a direct path is found, or
  after 5 s without one. A peer that was away gets a new line only if its way is another one than before.
- **Porthole:** `daemon.yaml` lets these lines into the log. The viewer asks its own Tailscale app, which it already does for the list
  of Macs, while a window is connected: 5 s after each new answer, then ever less often while it stays the same, at least every 80 s. The title says **through Tailscale’s relay** while that is so.
- **Since `0.8.0+brianmacy.37`** a way can go through a peer relay, which the node's line calls a direct path. So Porthole writes the lines for
  direct paths and peer relays itself, without the round trip, and `daemon.yaml` leaves the node's own line out.
- **Risk:** small. The log belongs to the service and administrators.

## 2b. Repairing one peer

Being blocked is not an exception. Between two Macs that block everything, one always sends first, and the other blocks it unless a router in
between drops that packet. So the repair is part of finding a path.

Before this step, the fork opened its socket again on the same port, at most every 5 s, and only while no peer was reached directly. If
another device was connected directly, a blocked viewer stayed on DERP.

**Fork,** a change to the branch `rebind-blocked-socket`:

- If sending fails with "Broken pipe", the node asks macOS whether the socket is dead, as tailscale/tailscale#23124 does. If so, for example after
  sleep, it opens the socket again as before, but also while other peers are reached directly.
- If the socket lives, the node opens a **second one on the same port, connected to the blocked address,** and sends the packet again at once. All
  packets to that address go through it from then on. Nobody else notices.
- Each address gets at most one new socket every 5 s. There are at most 8, and the one unused for longest goes first. One that has sent nothing for
  60 s is closed, and all are when the network changes. If the address is blocked again later, the same repair runs again.
- macOS lets two sockets have one port only if both allow it (`SO_REUSEPORT`). The shared one allows it just for the moment in which the second one is
  opened, so that no other program can get the port. Only on macOS.

**It differs from Go,** which has no such sockets. Its open pull requests (#23123 to #23126) leave the blocked peer on DERP and open the shared socket
on a new port only if it is dead. The other Mac's firewall would block that new port.

**One socket for every peer from the start** is not needed. It would cost a socket and a task for each, and packets from a new address would still
arrive at the shared one.

**Tested** on the viewer's Mac with its real firewall, which also blocks between two sockets of one Mac if they use its network address: the blocked
peer gets through in both directions, the other one notices nothing, and no other socket can open the port afterwards. (One of the same user
can take it for a single address. macOS allows that with any socket, also without the repair.) On a busy Mac the first packets were sometimes lost
without an error, so that the repair came only with the next try. The node pings a peer that is in use every 5 s.

**Risks:** Asking whether the socket is dead needs one `unsafe` call, in the fork and not in Porthole.

### Does the Mac have to hide its addresses?

No. Steps 3 and 5 invite others to send first, but hiding the addresses would be worse:

| | Who sends first? | What happens |
|---|---|---|
| Addresses found by STUN (step 3) | the viewer | a router that lets in only answers drops its packet, because the mini has not sent there yet. macOS never sees it and blocks nothing. With other routers, see the next row |
| A mapped port (step 5), an open router, or the same network | the viewer | its packet reaches the Mac and is blocked. Its "call me maybe" comes through DERP, the mini pings the addresses in it, and the repair above makes the path |
| No address published | the mini | **never direct** between two Macs that block everything: the viewer's Mac also lets in only what it has sent to, so it must know the mini's address |

Hiding them helps only with a peer that has a fixed public address and no such firewall, such as a server. The tailnet has none.

**"Block all" could be read while running:** `socketfilterfw --getblockall` answers within 10 ms without an administrator. But it is a sentence for people,
not an interface, and nothing here would depend on it. "Broken pipe" on a living socket says the same at the right moment, also when the firewall
blocks only this program.

## 3. STUN as in Go

Ported from `net/netcheck` and `magicsock.determineEndpoints`, branch `netcheck-stun`:

- Every 20 to 26 s, at random, the node asks its home region and the three nearest ones, and every 5 minutes all of them. Over IPv4 and
  IPv6, from the socket that also carries the traffic.
- It publishes the first address that it hears and each one that was seen at least twice, and keeps them for 5 minutes and 10 seconds. If the addresses
  differ, it also publishes the outside address with its own fixed port.
- It tells Tailscale's server whether the mapping varies and whether IPv6 works.
- The node pings first and sends its "call me maybe" afterwards, as Go does. The fork does it the other way round. The peer's answer should
  find the way already open.
- Addresses that a peer sends in a "call me maybe" are remembered and pinged again. The fork has a place for them (`endpoints_cmm`) that
  nothing fills.

As built, peers hear of new addresses only when the list changes, not after each question.

At home this is likely to help most. The fork now publishes the address of one line, the one that the first server happened to see. The
packets to the viewer may take the other. With both published, it does not matter which line they take.

**Risks:** more published addresses mean more pings. Answers from servers are untrusted: the parser gets a fuzz test and no longer panics, an answer must
belong to a request, and a bad packet is logged at level DEBUG, so that nobody can fill the log.

## 4. The DERP region

Ported from `addReportHistoryAndSetPreferredDERP`, branch `derp-home-region`, on top of step 3:

- It uses the times that step 3 measures anyway, and the best one of the last 5 minutes for each region.
- It keeps the region unless a new one is at least 10 ms faster **and** takes at most two thirds of the time, or the old one no longer
  answers. A region that has sent something in the last 8 s counts as there.
- If STUN is blocked, it measures over HTTPS as today, but in a task of its own: the fork now does it inside the message handler, which
  can block (upstream's open pull request #512).
- Tailscale's server hears of a new region, not of every new measurement.

**Go's rule would not have moved the mini back on 2026-12-15.** From 43 ms it asks for 28.7 ms or less, and the better region had 29. We keep the
rule: 14 ms matter little, and a looser one could flap. It does fix larger differences and a region that has failed.

**Risks:** flapping. With two lines, two regions may be measured over different ones; the best of 5 minutes and the rule dampen that.

## 5. Port mapping

Ported from `net/portmapper`, branch `port-mapping`, as a new crate `ts_portmapper`:

- It looks for NAT-PMP, PCP and UPnP on the default gateway at once, and takes the first of them that works, in this order. Leases last 2 hours.
  The mapped address is published with the others, and Tailscale's server hears which protocols the router speaks.
- XML is read with `roxmltree` (MIT or Apache-2.0), with DTDs refused and limits on size and number of nodes. No other new crate.

Differences from Go, each for a reason:

| Go | Here | Why |
|---|---|---|
| maps a port even if the router's outside address is private | asks for that address first, and maps nothing if it is private or shared (100.64.0.0/10) | it can't work. The inner router at home has at least 40 such entries from the Tailscale app |
| first asks UPnP for a random outside port | asks for the node's own port first | the same entry is used again after a restart, so they don't pile up |
| asks for a mapping without an end if the router refuses one with an end | gives up | after a crash it would stay for good, though somebody has turned it off |
| renews at half time, and notices a restarted router by a counter in its answers | asks again every 10 minutes at the latest | also works with routers that don't count. A lost mapping is back within 10 minutes |

How it behaves, as built:

- A private outside address ends the attempt with all protocols. PCP tells the address only together with a mapping, which is removed again at once.
- If the router does not answer or refuses, the next try is after 30 s, then after twice as long each time, at most 10 minutes. A mapping that could
  not be renewed is published until it ends.
- The log has one line for each change, under `ts_runtime::path`.
- When the node shuts down or the network changes, the mapping is removed, for which the router gets 2 s.
- After sleep, or on another network whose router and own address are the same, the mapping can be missing for up to 10 minutes.
- After a crash, a PCP router may refuse the same port until the old mapping ends, because only the number of the old request could renew it. Others are tried.
- Whether a UPnP router really keeps to the 2 hours is not checked.

**It does nothing at the owner's home,** because the inner router has no public address. It is for homes with one router.

### The switch

**Settings → This Mac**, after **Allow Tailscale SSH**. It is there on every Mac, also one without FileVault:

> **Ask the Router for a Direct Connection**
> Faster from some networks. Opens a port on your router for Porthole's encrypted connection. If this is off, the connection may go
> through Tailscale's relay instead.

- It is stored as `port_mapping: true` in `choices.yaml`, where the user's other choices are
  ([ADR 0011](0011-one-app-for-both-macs.md)). `daemon.yaml` is replaced by every update. A file without the line means on.
- It behaves as the other switches: nothing happens until **Apply Settings…**, which asks for an administrator's password and cuts off whoever is
  connected for a few seconds. It needs no warning about locking yourself out, because DERP still works.
- Turning it off removes the mapping when the service ends. launchd sends SIGTERM for that, also with `launchctl kickstart -k`, which `install.sh` uses
  for new choices (tried on macOS 27.2). `rdd` then shuts its node down, for at most 3 s. If it is killed instead, crashes, or is still waiting for somebody
  to sign in, the router forgets the mapping after at most 2 hours.

### Security

A port mapping lets packets from anybody on the internet reach the Mac. What happens to them there:

| The Mac's firewall | A stranger's packet |
|---|---|
| "Block all incoming connections" on, as on the owner's Macs | macOS drops it. Our code never sees it |
| otherwise | it may reach the fork, which has had no outside audit |

On by default is the owner's decision (2026-12-15). So this has to hold for the second row:

- **A stranger gets no answer.** Disco only from known peers, WireGuard handshakes only with the right keys and limited in
  number. A test sends such packets to a whole node, unasked STUN answers too, and expects silence. One exception is part of
  WireGuard: somebody who knows the node's public key and floods it with handshakes gets small cookies instead of nothing.
- **No parser can crash or fill the log.** Fuzz tests for what reads a packet before we know who sent it: packet type, disco, STUN,
  the WireGuard handshake. They run with each of the fork's checks, and for an hour each before a release.
- **The router's answers are untrusted.** Only the gateway's address is asked, redirects are not followed, every answer has a size and a time limit,
  and the PCP nonce has to match. All parsers are fuzzed.
- **Only this one UDP port** is ever asked for, never another port or another device.
- **The release notes and the user guide say so,** because an update turns it on for Macs that already have Porthole.

`SECURITY.md` and the user guide promise that nobody on the internet can reach the other Mac at all. With a mapping and without "Block
all", a packet can, though it gets no answer. Both say so since this step.

## Peer relays

**Since `0.8.0+brianmacy.37` the node can use them,** ported from Go, and it also asks for a place itself. Nothing in Porthole turns it on: it
happens once the tailnet's policy lets a device be a relay. That is always a device of the tailnet, never somebody else's server, and it sees only encrypted
packets. The title says **through a relay in your tailnet**, and the host's log **going through a peer relay**. Not tried with a real relay, because there is
none. What follows is the design from before.

A device of the tailnet passes on the encrypted packets. It is the only way around DERP over IPv4 for a viewer in the third row
[above](#what-macoss-firewall-allows), because the mini contacts the relay first.

**Waits for:** a device that the viewer can reach from anywhere, with one forwarded UDP port, and a rule in the tailnet's policy. There is none
(2026-12-15). Without it the code would do nothing.

**Design,** branch `peer-relay-client`, size L, ported from `magicsock/relaymanager.go`:

- The fork only answers. The viewer's Tailscale app gets the place on the relay and tells the node in `CallMeMaybeVia`, over
  DERP. The fork never asks for a place itself, and contains no relay server.
- It needs that message and the three of the handshake (bind, challenge, answer), the Geneve header on data packets in both directions, and an
  address type of relay plus channel number.
- The order is direct, then peer relay, then DERP, whatever their round trips are.
- Porthole's title would say **through NAME**.

**Risk:** a peer can make the node send packets to addresses that the peer names. Limits as in Go: only known peers, only over DERP, one
handshake for each offer, at most 10 pings and 30 s. Messages from the relay's key are accepted only during its handshake. The relay sees only
encrypted packets.

## Not chosen

- **`igd-next`** for UPnP: lacks Go's workarounds for real routers, and brings an HTTP client.
- **An extra socket for every peer** from the start, and **publishing fewer addresses** while the firewall blocks everything: see
  [step 2b](#2b-repairing-one-peer). This ADR first rejected any extra socket, because Go has none.
- **Guessing ports** for networks that change them: Go does not do it.
- **Reading blocked packets with packet capture:** needs root, and goes around the firewall.

## Not tested or not explained

- Steps 1 to 5 on the mini for longer. They run there since 2026-12-16. The first direct path was there 4 s after the start, with the firewall on "Block all", and the
  router had no public address, so nothing was mapped. The use of both lines of the home network was not looked at.
- Why the first connections after that start failed for 75 s. The bug with restarted peers, fixed in the fork's `0.8.0+brianmacy.15`, fits, but nobody recorded which it was.
- That the hang on the mini was the one in our replay, and why Tailscale's server did not answer that first update.
- Registering has the same time limit of 30 s as the node's other requests since `0.8.0+brianmacy.39`. After that the node connects again. Before, it would
  have waited forever for a server that kept the connection open and never answered. The fork's test has such a server. We have not seen it with Tailscale's own.
- The measurements at home come from the viewer's Mac, not from the mini.
- Whether the router's rule also looks at the port that a packet comes from. No test could show it, because the inner router had changed that port.
- The second socket on the same port between two Macs in the fork itself, and over IPv6 with public addresses, which the home does not have.
- A socket that macOS has really closed. No test can make it do so; the tests only pretend it.
- **A test over SSH through Porthole can't reach other devices in the mini's network.** The script got "No route to host" when started over SSH, and worked
  when started in Terminal on the mini. This is most likely macOS's permission for the local network. Apple exempts Terminal, SSH, root and services, but
  our SSH connections are started by `rd-ssh` and not by macOS. `rdd` is a service, so this does not concern it.
- **What the official client does after #23124.** It would no longer repair a block on the viewer's side, only wait. The fork pings every address of
  a peer every 5 s, which would keep that block alive. If that release comes, test going from the hotspot back home, and if necessary
  let the fork pause for more than 30 s with an address that does not answer.
- A router that changes ports may only redirect incoming packets to the mapped port. `miniupnpd` did so in our test: packets passed in both orders, but if
  the node sent first, the peer saw it under another port than the mapped one. With "Block all" on the peer's side that can cost the first tries.
- That a port mapping gives a direct path in the second row of the [table](#what-macoss-firewall-allows). It follows from what the firewall
  did in our tests.
- What the owner's phone network does with ports, and whether it has IPv6.
- A port mapping on a real router with a public address: there is none here. `miniupnpd` in a Linux container stood in for one, with all three protocols.

## Sources

Tailscale's Go client at 68e9e9d and tailscale-rs (both BSD-3-Clause), tailscale/tailscale#23123 to #23126
(open since 2026-12-11), and our own measurements.
