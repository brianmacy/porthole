# ADR 0008: SSH through our node, and restarts that do not lock anybody out

- **Status:** in use on the mini since 2026-12-14. SSH is tested there, restarting is not, see below

## Decision

1. **macOS's own `sshd` serves SSH, our node only carries it.** `rdd` accepts port 22 on its Tailscale address from users on the
   list and passes the bytes to a Unix socket. launchd then starts `rd-ssh` as root, which runs `sshd -i` for that one connection.
   `tailscale ssh` works too, because the node announces sshd's key.
2. **Both logins are required:** a Tailscale user on the list, then the key or password of a macOS user. `root` cannot log in.
3. **Only post-quantum key exchange** (ML-KEM-768 or NTRU Prime, each together with X25519). The host's key is still classical, see
   [ADR 0009](0009-post-quantum.md).
4. **The Mac restarts only over SSH**, with `restart.sh`. It checks that the service will be there afterwards, then runs
   `fdesetup authrestart`, which skips the disk password once.
5. **Every other way to restart is turned off**, first by macOS's own settings for the login page and the Apple menu, then by the
   agent, which refuses when macOS asks apps to quit for a restart.

## Why not our own SSH server

An SSH server in `rdd` would need our own code for logins, terminals, file transfer and running programs as any user, all as root.
macOS's `sshd` has all that, and Apple updates it. Ours is about 100 lines that only pass on bytes, and read none of them.

`sshd` refuses a connection without an IP address: it ended right after the login when it got a Unix socket. So `rd-ssh` gives it one
end of a TCP connection inside the Mac. The two ends connect to each other at the same moment (a "simultaneous open", RFC 9293), so
**nothing ever listens**, and no other program can connect. 1000 of 1000 tries worked the first time, the slowest in 0.5 ms.

## What each part could do if broken into

| Part | Runs as | Reach |
|---|---|---|
| `rdd` | ordinary user | could open SSH connections, but still needs a macOS login |
| `rd-ssh` | root, in a folder only root can change | has a fixed command line and reads nothing but passes it on |
| `sshd` | root | macOS's own, the same as with Remote Login |

## Limits

- sshd sees every connection as coming from `127.0.0.1`. The real address and user are in `rdd`'s log.
- An ordinary `shutdown` by an administrator, a crash, a power failure or a forced update still end at the disk password.
- The guard also applies to somebody who sits at the Mac. They can use the power button.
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
| Telling a restart from a logout | automatic test with the codes from Apple's headers |
| Log in with a password on the mini; the agent's refusal; a real restart; the firewall closed | open |
