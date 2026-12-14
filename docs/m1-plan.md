# M1 plan: a first version you can use

**Status:** approved 2026-12-13. Steps 1 and 2 are built and run on the mini. Of step 3, the login page and the service that
starts at boot are installed, and it survives a restart. Locking on connect works, and the
mini hears when the window is closed. Locking from an unlocked desktop, after a lost connection, and staying unlocked while the
window changes its size, are not tested on the mini yet. Step 3b is installed on the mini: SSH and restarting over it work, also with the firewall closed and through Tailscale's relay ([ADR 0003](adr/0003-tailscale-node-in-the-host.md#through-the-relay-and-switching-networks)). Porthole.app lists the hosts, and devices pair at their first login ([ADR 0007](adr/0007-finding-and-pairing.md)).
The app's settings can also let others connect to the Mac it runs on ([ADR 0011](adr/0011-one-app-for-both-macs.md)); the mini still has
the installation from before that.
Of step 4, copying text, pictures and files is built ([ADR 0010](adr/0010-clipboard.md)). Pictures and files, which were planned for M3,
are not tried on the mini yet.
Measurements with named apps are still to come.

First login through our own viewer, 2026-12-13 18:40 ET, over Wi-Fi: from the login page to the desktop of `s7test` by typing the
password in the viewer's window. The viewer followed to the user's session by itself within 2 s. Resizing the window took about
0.35 s on the host.

| Screen | Data per update, median / 95% | From capture until the viewer confirmed it, median / 95% |
|---|---|---|
| Login page | 23 to 26 KB / 118 to 185 KB | 16 ms / 38 to 64 ms |
| Desktop, first 13 s | 9 KB / 110 KB | 9 ms / 31 ms |

The first pictures of the login page took 2 to 3.4 s each, while the connection was new and its round trip still about 1 s.

First real screen, the lock screen of `s7test` at 2560x1600 over Wi-Fi: the viewer showed exactly the host's picture. macOS's moving
wallpaper took about 7 MB per picture and allowed only 3 pictures per second. Leaving it out of the capture
(`hidden_apps`) reduced that to nothing. Other big moving pictures, such as videos, will still need step 4.

You open a window on the MacBook, see the mini, log in with your macOS password, and work. Typing and scrolling text come
first.

## What changes from the kickoff

- **Exact pixels come before video.** S4 showed that sending only what changed is faster than video for everything but
  big moving pictures ([ADR 0006](adr/0006-what-to-send.md)). So the first version has no video codec at all.
  Videos and window drags will work, but stutter until step 4.
- **The login page moves into M1** (decided earlier), because logging in is how you get in.
- **S6 (measuring delay) is built into the viewer in step 2. S5 (Finder paste) and S2 (firewall) come after step 3.**

## Steps

Each step ends with something that runs on your mini, with numbers.

| Step | You can | What I build | Done when |
|---|---|---|---|
| 1. See it | watch the s7test desktop in a window on the MacBook | capture of the virtual display, tiles, scroll detection, the encrypted connection, the Tailscale allowlist, the viewer window | exact picture; numbers from real apps (Terminal, an editor, Safari) |
| 2. Use it | type, click and scroll | keyboard, mouse, scrolling, a pointer the viewer draws itself, delay measurement | key press to changed pixels within the plan's targets on good Wi-Fi, WAN and poor WAN |
| 3. Log in | connect to the login page and log in to your own account | the service that starts at boot, the helper on the login page, lock on connect and at the end | works after a reboot with nobody logged in, and after a lost connection |
| 3b. Close the door | reach the mini with "Block all incoming connections" on, and never get locked out by a restart | see [below](#restarts-and-the-firewall): SSH in our own node, a restart command, no other restarts from the menus, the firewall test S2 | the mini restarts and is reachable again without anybody touching it, with the firewall closed |
| 4. Round it off | copy text both ways, play a video | text clipboard, video for changes that are too big | targets still met while a video plays |
| After the MVP | work well over slow or distant connections | adapting to the connection: the more lag, the less is sent (stronger compression, then blurry first and sharp once things calm down). The send window already measures speed and delay | targets on a poor WAN |

**Step 3 is the first version for daily use.** Until then it runs only in the throwaway account `s7test`. The allowlist and
the encryption are on from step 1.

## How a picture travels

1. The host creates the virtual display in the size of your window and captures it at up to 120 frames per second.
2. It compares each frame with **what the viewer has confirmed or will surely get**, not just with the last frame. So a
   slow connection skips frames and never builds a queue.
3. It sends moved areas and changed tiles in the post-quantum QUIC connection from S9.
4. The viewer applies a change as one piece, so you never see half of it. Only big changes come in several pieces, so that
   something happens on a slow connection.

Keys and mouse have their own stream and never wait behind pixels.

## Restarts and the firewall

The point of the project is a Mac with **all incoming connections blocked**. The usual ways in are then gone, so a restart that
stops at the FileVault password means a trip to the Mac. What the owner asked for:

1. **Restart only by SSH, never from the remote desktop.** Our node passes SSH on to macOS's own `sshd`. `restart.sh` there asks
   for the password and runs macOS's `fdesetup authrestart`, which skips the disk password once.
2. **No other restart from the menus while FileVault is on.** macOS's own settings turn off Restart and Shut Down. See
   [ADR 0008](adr/0008-ssh-and-restarts.md).
3. **As few other ways to get stuck as possible.** Automatic updates of macOS stay on, and the service has to survive
   them. `authrestart` with a
   delay of -1 might prepare the next restart in advance, whoever starts it.

| To find out on the mini | Why it matters |
|---|---|
| Does `authrestart` work without anyone at the Mac, and does our login page then come up? | Yes, on 2026-12-14. Everything depends on it |
| Does `authrestart -delayminutes -1` make the next ordinary restart skip the password? | It would cover restarts that the settings cannot stop |
| Do the settings really stop a restart from the Apple menu? | `shutdown` and crashes cannot be stopped this way |
| Does macOS 26's unlocking by SSH at the disk password work with the firewall closed? | The only remote way in after a power failure, and only from the local network. Probably blocked |

`authrestart` keeps a key to the disk in memory until the restart is over, so it lowers FileVault's protection for that time.
After a power failure somebody has to unlock the disk at the Mac, unless the last row turns out well. A UPS helps.

SSH asks for both: the Tailscale user on the list, and the key or password of the macOS user. Decided by the owner on 2026-12-14.

## Code

The product starts here, in `crates/` as laid out in the [M0 plan](m0-plan.md#3-workspace-layout): `proto`, `engine`, `mux`,
`tailnet`, `mac-sys`, `daemon`, `agent` and `viewer`. Spike code is not copied as is; its findings and tests are. Parsers get
size limits and fuzzing from the first commit.

## Decisions

| Decision | Recommendation | Why |
|---|---|---|
| Viewer | Pure Rust, no Swift. Decided by the owner | Swift adds a layer and little benefit. I will say so if that changes |
| Compression of exact pixels | zstd level 1 | Same speed as lz4, half the size. zstd is offered under BSD or GPLv2; we use it under BSD |
| Project name | Porthole, under Apache 2.0 | Chosen on 2026-12-13. `rdd` remains the name of the service |
| Releases | CI builds, signs and notarizes one download, a `.dmg` | First planned as a `.pkg`, because the host needs a service. Since [ADR 0011](adr/0011-one-app-for-both-macs.md) the app installs it itself, so a disk image is enough, see [ADR 0012](adr/0012-dmg-release.md). Signing needs the Developer ID in protected CI secrets. Part of M4 |

## What I need from you

- **Step 1:** once, run the agent's install script with `sudo`, then allow the new app to record the screen, in `s7test` on
  the mini. The mini has no monitor, so this goes through Apple's Screen Sharing.
- **Step 3:** run one install command with `sudo`, because a service that starts at boot needs it. I will show you what it
  does first. It is a plain script; the signed download stays in M4.
