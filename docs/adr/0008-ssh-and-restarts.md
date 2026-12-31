# ADR 0008: SSH through our node, and restarts that do not lock anybody out

- **Status:** in use on the mini since 2026-12-14. SSH, an update of macOS and `restart.sh` are tested there, see below

## Decision

1. **macOS's own `sshd` serves SSH, our node only carries it.** `rdd` accepts port 22 on its Tailscale address from users on the
   list and passes the bytes to a Unix socket. launchd then starts `rd-ssh` as root, which runs `sshd -i` for that one connection.
   `tailscale ssh` works too, because the node announces sshd's key.
2. **Both logins are required:** a Tailscale user on the list, then the key or password of a macOS user. `root` cannot log in.
3. **Only post-quantum key exchange** (ML-KEM-768 or NTRU Prime, each together with X25519). The host's key is still classical, see
   [ADR 0009](0009-post-quantum.md).
4. **The Mac restarts only over SSH**, with `restart.sh`. It checks that the service will be there afterwards, then runs
   `fdesetup authrestart`, which skips the disk password once.
   **Restart…** in Porthole's list opens Terminal with exactly this command. Porthole itself gets no new right on the host and never
   sees a password.
5. **The other ways to restart are turned off** by macOS's own settings for the login page and the Apple menu, but only while
   FileVault is on. Without it nothing waits for a password.
6. **Automatic updates of macOS stay on** (the owner, 2026-12-14). The service has to cope with them.
7. **SSH is the last thing to fail.** It needs only `choices.yaml`, `daemon.yaml` and the node's own key. If anything that the screen
   needs fails, the service reports it and tries again every 10 s. If the node itself crashes, the service ends, and launchd starts it
   again. If only the node's network stack crashes, the service listens again on a new one, up to three times
   ([ADR 0003](0003-tailscale-node-in-the-host.md#when-the-network-stack-crashes)).
8. **If there is no room, a new connection closes the one that has been silent the longest, even another device's** (decided
   2026-12-27, issues 74 and 87). It must have been silent for 3 minutes. [Below](#why-a-new-connection-may-close-a-silent-one) is why.

## Why not our own SSH server

An SSH server in `rdd` would need our own code for logins, terminals, file transfer and running programs as any user, all as root.
macOS's `sshd` has all that, and Apple updates it. Ours is about 100 lines that only pass on bytes, and read none of them.

`sshd` refuses a connection without an IP address: it ended right after the login when it got a Unix socket. So `rd-ssh` gives it one
end of a TCP connection inside the Mac, at `::1`, or at `127.0.0.1` if `::1` fails. The two ends connect to each other at the same moment (a "simultaneous open", RFC 9293), so
**nothing ever listens**, and no other program can connect. 1000 of 1000 tries worked the first time, the slowest in 0.5 ms.

## Why a new connection may close a silent one

Since 0.1.9 `sshd` waits 15 minutes for a client that does not answer, so that a Mac can sleep for a while and keep its sessions (issue
74). The price is that connections of clients that never come back stay as long. Without this rule they could fill all places, and nobody
could log in until the first of them ends, although SSH is meant to be the last thing to fail.

- **Only when it is full:** 8 connections of one device, or 20 in all. If one device is full, only its own connections can go.
- **Only who is not there:** an idle client answers `sshd` every minute. 3 minutes of silence are three missed answers.
- **What it costs:** somebody whose Mac sleeps can lose a session that would have lasted up to 15 minutes, because of another device.
  Only devices of users on the list can cause that. They could as well fill all places with connections that do answer, which never have
  to go. So sparing other devices' silent connections would protect little, and would lock out whoever comes next.

## What each part could do if broken into

| Part | Runs as | Reach |
|---|---|---|
| `rdd` | ordinary user | could open SSH connections, but still needs a macOS login |
| `rd-ssh` | root, in a folder only root can change | has a fixed command line and reads nothing but passes it on |
| `sshd` | root | macOS's own, the same as with Remote Login |

## Limits

- SSH is on both tailnet addresses of the Mac, IPv4 and IPv6, because a Mac that looks up its name gets both and may try IPv6
  first. The limit of connections for one device counts each address of it on its own.
- sshd sees every connection as coming from `::1`, this Mac itself. The real address and user are in `rdd`'s log. **Rules in
  `sshd_config` or `authorized_keys` that trust `::1` (`Match Address`, `from=`) then trust everybody on the list of users.** Rules
  that trust only `127.0.0.1` do not, unless `::1` failed, which `rd-ssh` logs. sshd cannot be shown the real address: without an IP
  address macOS ends the session at its audit step, `fe80::1` on the loopback interface cannot connect without a listening socket,
  and the device's own address on the loopback interface would change this Mac's network.
- One device can have 8 connections and all together 20. If there is no room, a new one takes the place of the one that has been
  silent the longest, of its own device or, if all 20 are taken, of any. Only one that has sent nothing for 3 minutes has to go. A
  client that is there answers `sshd` every minute, so a session in use or idle is never replaced.
- **What ends a session:** a client that does not answer for 15 minutes, a new connection that needs its place as above, and a restart
  of `rdd`, for an update or by Apply Settings. Up to 0.1.8 `sshd` gave up a silent client after 4 minutes, so a Mac that had slept
  for longer lost its sessions (issue 74).
- Removing a user from the list ends their connections, because Apply Settings restarts `rdd`. Removing their device from the tailnet
  ends them too.
- An ordinary `shutdown` by an administrator, a crash or a power failure still end at the disk password.
- Blocking restarts also applies to somebody who sits at the Mac. They can use the power button.
- If FileVault is turned on or off later, the block follows only once somebody clicks Apply Settings.
- `authrestart` keeps a key to the disk in memory until the restart is over.
- The apps and folders that macOS protects separately, such as Documents, may be refused to SSH users until `rd-ssh` is allowed under
  Full Disk Access. Not tested.

## Checked

| Check | Result |
|---|---|
| On the MacBook, without root: log in with a key through `rd-ssh` and macOS's `sshd` | works; exit code, terminal and 20 MB of data arrive intact |
| Every byte in both directions, and either side ending first | automatic tests |
| On the mini, through the node: `ssh` with a key, and `tailscale ssh` | both log in; exit code and 50 MB in each direction arrive intact |
| On the mini: `root`, or a client with only classical key exchange | refused |
| Listening ports of our programs on the mini | none |
| The settings against restarting on the mini | set by the installer; their effect is not tested |
| On the mini: an automatic update to macOS 27.2.1, with FileVault on and somebody logged in | macOS skipped the disk password and logged the user in again. Our service did not start, because the folder for its sockets was gone, see [ADR 0011](0011-one-app-for-both-macs.md). Fixed |
| On the mini: the host's key unreadable, the list of devices broken, something in place of the agent's socket, sshd's public key missing, the folder `run` missing | SSH through the node works each time. The screen comes back by itself within about 10 s of the repair, or is not affected |
| On the mini, without a screen and with FileVault on: `restart.sh` over SSH through the node | nobody had to touch the Mac. The node was back 16 s after macOS had started, with SSH and the agent at the login page |
| On the mini, with "Block all incoming connections" on: SSH and `scp` through the node, an open session and a new one | all work, the open session directly and not through DERP. macOS's own SSH port is closed |
| On the MacBook, through two whole test nodes, `rd-ssh` and macOS's `sshd`, with the client paused as if it slept (2026-12-24) | `sshd` as in 0.1.8: goes on after 150 s and 210 s, ended after 241 s. As now: goes on after 10 and 14 minutes, ended after 901 s |
| Log in with a password on the mini | open |

## Not chosen

**The agent refuses when macOS asks it to quit for a restart.** We had this until 2026-12-14. The log of the update shows that it never
did anything: macOS asks apps without a Dock icon only after the "point of no return".

**Asking the node every 30 s whether it still works**, and ending the service if it doesn't answer. We had this for 25 minutes. The
node does not answer while it looks for Tailscale's server, although it goes on serving whoever is connected. So a short loss of
internet access ended a session that still worked.
