# ADR 0003: The host is its own Tailscale node

- **Status:** accepted for continuing to S2 (2026-12-13); three checks are still open, see below
- **Spike:** S1, code in [spikes/s1-transport](https://github.com/brianmacy/porthole/tree/f468c856ecd1692e4e0ecada6eabe1af2cf10399/spikes/s1-transport), removed since
- **Test setup:** Mac mini M1, macOS 26.6.2, on Ethernet and Wi-Fi; MacBook viewer on the same network, using the
  Tailscale app 1.106.4. The MacBook blocks all incoming connections; the mini did not during this test.

## Decision

1. The host embeds tailscale-rs from our fork and joins the tailnet as its own device, `tag:remote-desktop`. Since M1
   it belongs to whoever signs it in, unless the choices name tags. It does not use the Tailscale app on the Mac.
2. The viewer uses ordinary sockets through the Tailscale app.
3. The host looks up the caller's Tailscale user from the source address and answers only users on the list. Unknown
   users, tagged devices and failed lookups are refused. The lookup is repeated every 5 s, and made anew for each
   connection, because an address can change hands.
   Since `0.8.0+brianmacy.41` the node itself is the first check: it gets the same list, and drops the packets of everybody
   else before its network stack sees them. See [below](#who-reaches-the-network-stack).
4. We use [our own fork](#our-fork) of tailscale-rs, which follows upstream's `main`.

## Our fork

[Our fork](https://github.com/brianmacy/tailscale-rs)'s `main` is upstream's `main` with these change sets merged, each on its own
branch. Based on upstream's `0499070` since 2026-12-16; the results below are from v0.7.1 with the first four.

| Branch | Change | Upstream |
|---|---|---|
| `user-of-a-peer` | tells which user a peer acts as | #478 |
| `udp-buffer-sizes` | configurable UDP buffers | #489 |
| `network-loss-recovery` | reconnects after a network loss | #439 |
| `security-fixes` | ignores repeated handshakes; does not trust a certificate authority whose keys leaked | #441, TS-2026-013 |
| `ssh-host-keys` | announces SSH host keys, see [ADR 0008](0008-ssh-and-restarts.md) | |
| `post-quantum-handshake` | WireGuard's post-quantum handshake as in Tailscale 1.106, see [ADR 0009](0009-post-quantum.md) | #498, #531, #532 |
| `require-post-quantum` | a build feature that leaves the classical handshake out | |
| `handshake-flood-protection` | limits floods of WireGuard handshakes, as wireguard-go does | #20, #336 |
| `path-trust-timeout` | gives up a direct path 6.5 s after its last answer, and goes through DERP then | |
| `disco-known-peers` | accepts disco messages only from peers, and survives malformed ones | |
| `expired-peers` | cuts off devices whose key has expired, and no longer returns their user | |
| `quiet-unauthenticated-packets` | does not log invalid packets as errors or with their content | |
| `replay-window-size` | accepts packets that arrive up to 8128 packets late, as wireguard-go does | |
| `request-tags` | asks Tailscale for the tags in the settings | |
| `derp-tolerate-frames` | skips unknown and short messages of a DERP server | |
| `control-input-limits` | survives keys and names that move to another device, and refuses huge messages from Tailscale's server | |
| `mirror-handshake-retries` | sends repeated post-quantum handshakes through DERP too | |
| `rebind-blocked-socket` | opens a UDP socket again, on the same port, when macOS has closed it, and an extra one for a peer that macOS blocks, see [ADR 0017](0017-finding-a-direct-path.md#2b-repairing-one-peer) | tailscale/tailscale#23124 |
| `fixed-udp-port` | uses the UDP port in the settings, see [ADR 0017](0017-finding-a-direct-path.md#1-a-fixed-port) | |
| `path-changes` | logs when a peer is reached in another way, and when the home region changes, see [ADR 0017](0017-finding-a-direct-path.md#2-seeing-the-path) | |
| `derp-disco-pings` | answers pings that arrive through DERP, so that `tailscale ping` works without a direct path | |
| `quiet-unreachable-endpoints` | does not warn about addresses of peers that can't be reached from here | |
| `peer-key-change` | starts from scratch with a peer whose key has changed | |
| `register-errors` | reports why Tailscale refused to register the node | |
| `no-authkey-in-logs` | keeps the auth key out of the log | |
| `atomic-key-file` | replaces the key file in one step, so a crash cannot leave half of it | |
| `disco-limits` | ignores disco messages from devices whose key has expired | |
| `escaped-netmap-strings` | reads names with escaped characters, such as "AT&T" | |
| `go-field-names` | reads a device's details under the names and types that Go uses | |
| `escaped-register-strings` | reads escaped characters in the answer to a registration | |
| `selfsigned-hash-size` | reads the certificate hash of a DERP server of your own | |
| `control-reconnect-hang` | survives many reconnects to Tailscale's server, see [ADR 0017](0017-finding-a-direct-path.md#the-node-that-hung) | |
| `bounded-packet-queues` | limits the memory for packets that wait; based on the fork's `main` with the branch above, not on upstream's | |
| `netcheck-stun` | finds all outside addresses as Go does; based on the fork's `main` with the branches above, see [ADR 0017](0017-finding-a-direct-path.md#3-stun-as-in-go) | |
| `derp-home-region` | chooses the DERP region again and again as Go does; based on `netcheck-stun`, see [ADR 0017](0017-finding-a-direct-path.md#4-the-derp-region) | #512 |
| `port-mapping` | asks the router for a port, and waits for the end when the node shuts down; based on `derp-home-region`, see [ADR 0017](0017-finding-a-direct-path.md#5-port-mapping) | |
| `post-quantum-default` | leaves the classical handshake out by default, with `classical-fallback` to bring it back; based on `port-mapping`, see [ADR 0009](0009-post-quantum.md) | |
| `netmon-linux-dumps` | finds all addresses and routes on Linux, which the tests of the port mapping need | |

Upstream accepts code only from Tailscale's employees for now, so the fork is where these live. When upstream solves one itself, its
branch goes away.

Versions are upstream's number and the number of our release on top of it, such as `0.8.0+brianmacy.1`. The node reports that to
Tailscale. Since `0.8.0+brianmacy.36` it also reports the version of macOS, the Mac's model, and that its keys are not stored
encrypted, for a tailnet's device posture rules. Since `0.8.0+brianmacy.37` the version that it reports is Porthole's own, such as
`porthole-0.1.10`: Tailscale's admin console took the bare number of before for a client without its security updates. The release has a tag of the same name, which Porthole's `Cargo.toml` asks for. The
tag has no `v` in front, because upstream's workflows publish packages for tags that start with it. For a new release: merge the branches into the fork's `main`,
raise the version there, tag it, and change the tag here. To try a change before that, build with
`--config 'patch."https://github.com/brianmacy/tailscale-rs".tailscale.path="forks/tailscale-rs"'`, always after the subcommand, because
`cargo clippy` ignores it before. If the fork already has the next version, run `cargo update tailscale` with the same `--config` first, and again after
each command without it, such as `cargo fmt`, which puts the tagged version back into `Cargo.lock`. Otherwise Cargo builds that one, with only
a warning.

### Who reaches the network stack

The node has a network stack of its own, which reads the packets of the tailnet's other devices. The service's check of the
user comes after that: until `0.8.0+brianmacy.41`, every device that the tailnet's rules let through could send packets to the stack.

- **The node drops what others send** ([porthole#100](https://github.com/brianmacy/porthole/issues/100)): other users, tagged devices, devices whose key has
  expired, and those whose user Tailscale's server has not told yet. It follows each change of a device or a user. They get no answer at all, not even
  to `ping`. `tailscale ping` still works, because it does not need the stack.
- **The service's own check stays** as the second one, and it alone says in the log who was refused and why. Now it hardly ever has to.

### When the network stack crashes

A crash of the stack used to end `rdd`, as any crash does. launchd started it again, but the viewer had to connect again. Since
`0.8.0+brianmacy.41` the node starts only a new stack, with the same addresses.

- **A viewer stays connected.** The service opens its UDP socket again, and QUIC sends again what was lost.
- **SSH connections end,** because their TCP state was in the old stack. The service listens again at once.
- **Three times at most.** The count begins anew after an hour without a crash. The next crash ends `rdd` as before, and so does every crash
  elsewhere, at any time.
- **Each crash is in the log** as an error, with the number of the restart.

### What Tailscale's server says is wrong

Tailscale's server may give a node no addresses, as when the node's OS is another one than at its last connection. Since
`0.8.0+brianmacy.37` the node then stays connected, and gets its address without a restart. Before, it connected again without end.

- **Porthole needs an IPv4 address,** because the viewers look for one. Without it the service waits, and says so. It never makes one up.
- **An IPv6 address is only for SSH.** Connections over IPv4 do not wait for it, and those over IPv6 begin when it comes.
- **Messages of Tailscale's server** go into the log and `state/status.yaml`, and **Settings → This Mac** shows them, at most five, the worst first.
- **They come from outside,** so they are cleaned first: control characters and those that turn the direction of text become spaces, a title has at most 100
  characters and a text 500, and a link is there whole or not at all, only with `https`, and opens only with a click. The node's own line
  with the text as it came is kept out of the log.

### Compared with Tailscale 1.106.5

Checked on 2026-12-14 against Tailscale's security bulletins of 2025 and 2026 and its changelog from 1.96.2 on. Not checked: the
changelog from 1.82 to 1.95, older bulletins, and how the fork reads disco messages.

| Gap in the fork | What it means for us | Status |
|---|---|---|
| Nothing limited floods of WireGuard handshakes, which wireguard-go does with cookies and a limit per address | whoever could reach the node and knew its public key could keep its processor busy, but did not get in | fixed in `0.8.0+brianmacy.2` |
| Invalid handshakes were logged as errors | the same flood filled the log | fixed in `0.8.0+brianmacy.2` |
| A direct path that stopped working was never given up | the connection stayed dead instead of going through DERP | fixed in `0.8.0+brianmacy.3` |
| A malformed disco message crashed the part that reads it | whoever knew the node's disco key could trigger it | fixed in `0.8.0+brianmacy.3` |
| Disco messages were accepted from anyone | the node could be made to send packets to strangers | fixed in `0.8.0+brianmacy.3` |
| Devices whose key has expired were kept, and still counted as their user | they passed our list of allowed users. Only macOS's login was left | fixed in `0.8.0+brianmacy.3` |
| Junk that is not WireGuard was logged as an error, with its content | filled the log | fixed in `0.8.0+brianmacy.3` |
| A device that got a new key kept the sessions of the old one, and we could not reach it | a replaced key worked for up to 3 more minutes | fixed in `0.8.0+brianmacy.7` |
| The auth key was in the most detailed log of test builds | only in builds for testing | fixed in `0.8.0+brianmacy.7` |
| The key file was written in place | a crash at that moment lost the node's keys, and somebody had to sign in again | fixed in `0.8.0+brianmacy.7` |
| A name with an escaped character, such as "AT&T", made the list of devices unreadable | the node did not get its list | fixed in `0.8.0+brianmacy.8` |
| Most of what a device says about itself was read under other names than Go's, and dropped | none, we do not use it | fixed in `0.8.0+brianmacy.8` |
| The flood limit counts single IPv6 addresses | somebody with many addresses gets more tries. wireguard-go has the same | open |
| The replay window was 192 packets, in Go 8128 | packets that arrived out of order could be lost | fixed in `0.8.0+brianmacy.3` |
| Requested tags were not sent | our `tags` setting did nothing, the auth key decided | fixed in `0.8.0+brianmacy.3` |
| Unknown or short messages of a DERP server caused a reconnect or a crash | connections through DERP were interrupted | fixed in `0.8.0+brianmacy.3` |
| A key that moved to another device caused a crash, and messages from Tailscale's server could take 4 GB of memory | only Tailscale's server could cause it | fixed in `0.8.0+brianmacy.3` |
| Repeated post-quantum handshakes were not also sent through DERP | no connection over paths with small packets | fixed in `0.8.0+brianmacy.3` |
| A busy or stopped part of the node made its registry crash ([kameo#307](https://github.com/tqwewe/kameo/issues/307)) | the node was dead while `rdd` went on: no connections until a restart. Happened once, on 2026-12-14 | fixed in `0.8.0+brianmacy.4`. `rdd` also ends with any crash now, and launchd starts it again. [The network stack](#when-the-network-stack-crashes) is the exception |
| Shutting down while the node reconnected caused a crash | only a crash report in the log, because the program was ending anyway | fixed in `0.8.0+brianmacy.5` |
| A blocked way back to one peer stayed blocked as long as we sent to it, see [below](#through-the-relay-and-switching-networks) | 42 s through DERP after the viewer changed its network, although the direct path was there | fixed in `0.8.0+brianmacy.6` |
| Pings through DERP were not answered | `tailscale ping` timed out without a direct path. Connections worked | fixed in `0.8.0+brianmacy.6` |
| Each address without a route was logged every 5 s | filled the log | fixed in `0.8.0+brianmacy.6` |
| A blocked peer was only repaired while no other peer was reached directly | a viewer stayed on DERP while another device was connected | fixed in `0.8.0+brianmacy.9` |
| The UDP port was a different one after every start | no router could have a rule for it. Go has the setting too | fixed in `0.8.0+brianmacy.9` |
| After many reconnects to Tailscale's server, two parts of the node could wait for each other forever | the node was no longer reached directly, and everything went through DERP until a restart. Happened on 2026-12-15 | fixed in `0.8.0+brianmacy.10` |
| Packets that came faster than they were handled took more and more memory, whoever sent them | 4 GB in 20 s in a test on one Mac, and nobody else got an answer. "Block all incoming connections" keeps strangers' UDP packets out, but not what comes through DERP | fixed in `0.8.0+brianmacy.10` |
| Shutting the node down returned before it had cleaned up | none until the port mapping, which has to be removed then | fixed in `0.8.0+brianmacy.13` |
| A node kept using the connection of a peer that had restarted and no longer knew it | a viewer whose node went on running could not reach the host for up to 3 minutes after `rdd` had started again. With two local nodes 112 s, now 0.2 s, or 15.5 s if Tailscale's server does not tell about the restart | fixed in `0.8.0+brianmacy.15`, on the side that did not restart |
| A direct path that answered was used only from the next search on | traffic went through DERP for 5 s after each start and each idle time. Now 0.02 s between two local nodes | fixed in `0.8.0+brianmacy.15` |
| Two nodes with this library answered each other's keepalives | the viewer's and the host's node never went idle and searched for paths forever, once they had been connected | fixed in `0.8.0+brianmacy.15` |
| Packets that came in several fragments were dropped | none seen; a large packet that a peer had to split would not have arrived | fixed in `0.8.0+brianmacy.16` |
| The node did not answer pings, and a rule for single ports kept them out | `ping` and `tailscale ping --icmp` to the host timed out, although connections worked: 0 of 4 answered, now 5 of 5 | fixed in `0.8.0+brianmacy.18` |
| No key renewal. Waiting for a device's approval looks like a rejected key | rarely matters for a tagged host | open |
| Tailnet Lock is not checked | matters only for a tailnet that uses it | fixed in `0.8.0+brianmacy.28`: the node checks every peer's signature against the chain it has verified, which the host keeps in `tailnet.tailnet_lock_dir` ([config/daemon.yaml](../../config/daemon.yaml)), and leaves out peers that nobody has signed. Without that folder it would leave out every peer that needs a signature |

Most of these come from a review of `0.8.0+brianmacy.1` that the user had made on the same day. Each fix has tests that failed before
it. On the mini, the official client made 2112 connections in four minutes without a failure, and its direct path was never given up
by mistake. Not tried with real devices: a path that dies, an expired device, and a path with small packets. The fork's tests for the
first two pass on a Mac (`0.8.0+brianmacy.37`, 2026-12-30): a dead path is given up, a lost one is replaced at once, a short loss changes nothing, and an expired
device is left out, also if Tailscale's server does not tell.

Since `0.8.0+brianmacy.39` the node notices within seconds when a path loses full packets without a word. It keeps the path as long as packets of 1280 bytes get
through, and splits what is larger in two before it encrypts it. Porthole's QUIC packets are always 1252 bytes, which makes full packets, so on such a path each
becomes two. A path that loses packets of 1280 bytes too is left for DERP, as long as DERP delivers. The fork's tests for this use links that they make up. A test
with real routers runs only on Linux.

Each side does this only for what it sends itself, so it depends on what the viewer's Mac uses:

- **Taillight 0.1.10 or later** has the same version of the fork. It treats every packet of the Mac like this, QUIC's as well as TCP's, so both directions fit.
- **Tailscale's own app** does not look for such paths. By the fork's notes, large packets from it that are not TCP are still lost there, and the viewer's QUIC
  packets can be such. So Porthole may still not work on a path like that.

This is from the fork's code. Its tests split single UDP packets and put them together again, but send no large ones over such a path. Porthole was not tried on one.

The fork notices a flood by its rate, above 128 handshakes per second. wireguard-go looks at the length of its queue, which the fork
does not have. Measured on the mini, with a program on the same network that sends handshakes of unknown devices for 5 s:

| | Before | With the protection |
|---|---|---|
| 8,000 per second: processor time | 3.8 s | 3.1 s |
| 8,000 per second: written to the log | 6.0 MB | 6 KB |
| About 15,000 per second: processor time | 6.0 s | 3.7 s |
| About 15,000 per second: opening a connection (median) | 788 ms | 66 ms |

What remains is mostly macOS receiving the packets and sending the cookies, which no program can avoid. A flood that fills the
network connection still gets through to it.

The other bulletins concern parts that the fork or our host does not have, or are fixed in the fork.

### Finding a direct path, compared with Go

Checked on 2026-12-15 against the fork at `0.8.0+brianmacy.8` and tailscale-rs's README. The tables above compare changes and
bulletins, so they missed features that the fork never had. This one compares features.

At home, `tailscale netcheck` says `MappingVariesByDestIP: true`, and there is no IPv6. This ADR first blamed a router that gives each
destination a new outside port. That was wrong: the outer of two routers spreads the traffic over two internet lines, see
[ADR 0017](0017-finding-a-direct-path.md#what-is-wrong-at-home). That ADR also has the design for each row. The second column is how the fork was then.

| Tailscale's Go client | The fork | What it means for us | Status |
|---|---|---|---|
| Asks the router for a fixed port, with UPnP, NAT-PMP or PCP | does not; upstream lists port mapping as coming soon | nothing at home, where the inner router has no public address; helps in homes with one router | [built](0017-finding-a-direct-path.md#5-port-mapping) in `0.8.0+brianmacy.13` |
| Asks several DERP servers for its outside address, over IPv4 and IPv6, and so notices a router that changes the port | asks over IPv4 only, every 20 s, and stops at the first server that answers | the mini publishes the address of only one line, perhaps not the one that its packets take | [built](0017-finding-a-direct-path.md#3-stun-as-in-go) in `0.8.0+brianmacy.11` |
| Peer relays: a device of the tailnet passes packets on when no direct path works | not supported before `0.8.0+brianmacy.37` | DERP was the only way through | [in the fork](0017-finding-a-direct-path.md#peer-relays), not tried with a real relay |
| Measures the DERP regions again and again, and moves only to one that is clearly faster | measures once for each DERP map and keeps the fastest of that one measurement | after the outage on 2026-12-15 the mini stayed on a region that was 14 ms slower | [built](0017-finding-a-direct-path.md#4-the-derp-region) in `0.8.0+brianmacy.12` |
| Direct paths over IPv6 | the same: a second socket, and the device's IPv6 addresses | would give direct paths if the home network had IPv6 | the same |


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

### Through the relay, and switching networks

Measured on 2026-12-14 with both Macs blocking all incoming connections, and the viewer's Mac on a phone's hotspot, where only DERP
got through:

| | Direct, at home | DERP, over the hotspot |
|---|---|---|
| Round trip, median | 8 to 9 ms | 90 to 100 ms |
| Copying over SSH, to / from the mini | 39 / 45 Mbit/s | 1.4 / 4.0 Mbit/s |
| Connecting / first picture | | 0.9 s / 3.5 s |

That is below S1's target of 10 Mbit/s. The numbers include the phone's own connection, which was not measured alone.

| Switch while connected | Nothing arrived for | |
|---|---|---|
| Home to hotspot, first time | 2.8 s, then 7.1 s | the session ended, and the viewer had it back 30 s after the switch |
| Home to hotspot, second time | 6.4 s | the session survived |
| Hotspot to home | 2.9 s | the session survived, but went through DERP for 42 s |

The 42 s came from macOS's firewall, which tailscale/tailscale#23123 and #23124 also describe. If a packet from an address arrives
before our socket has sent one there, macOS blocks that address for this socket in both directions: our own packets to it fail with
"Broken pipe", while all other peers still work. Both Macs do this. Tried with a small script between them:

| What the blocked side does | Result |
|---|---|
| keeps sending, or the other side does | still blocked after 75 s |
| opens the socket again on the same port and sends at once | works in both directions, also while the other side sends 20 times per second |
| opens a socket on another port | the other Mac's firewall blocks the unknown port |

So the fork opened the socket again on the same port, at most every 5 s, as the official client does, and only while no peer was
reached directly, because the new socket would be blocked for the others. Since `0.8.0+brianmacy.9` it repairs the one peer alone, see
[ADR 0017](0017-finding-a-direct-path.md#2b-repairing-one-peer), which also has more measurements of the block.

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
| Tailnet Lock is not enforced | None unless it is turned on; then this host would ignore it | Fixed in the fork (`0.8.0+brianmacy.28`); the host keeps the chain in `state/tailnet-lock` |
| A device's expired key is not checked locally (TS-2023-002) | A device stays reachable and is heard after its key has expired | Fixed in the fork |
| No outside audit found | An undiscovered flaw in the tunnel could expose the host | Our own encryption and pinned keys (S9), and the macOS login, do not depend on it |

A device that signs in again gets a new key. From reading the code, the host may keep using the old key for part of the
handshake until it restarts. This has not been tested.

Before each release: merge upstream's `main`, run `cargo deny check`, and read new security bulletins.

## Not tested or not explained

- The fix for the blocked way back, with real Macs. It runs on the mini since 2026-12-14, but macOS has not blocked the way back since.
  When the viewer's Wi-Fi dropped for 6 s, the direct path was back within a second and the session survived.
- DERP over a fast connection.
- In the second network-drop run about 9 s of replies at the start are missing, before the network went down. The test
  did not report it then; it does now. Repeating the sequence twice did not reproduce it.
- The 1.9% loss at 20 Mbit/s happened once, right after a restart.

## Sources

- Our own test logs. tailscale-rs source and issues (BSD-3-Clause), and Tailscale's public documentation.
