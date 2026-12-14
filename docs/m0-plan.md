# M0 proposal: findings, workspace layout, spike plan

Status: approved 2026-12-13. Target: macOS 26 and newer, on host and viewer.

tailscale-rs facts come from the `v0.7.1` tag (latest release) and its open issues. Apple facts come from
the macOS 27.2 SDK headers and man pages unless a link says otherwise.

## 1. What contradicts the kickoff document

### 1.1 Needs a decision

| Kickoff says | What I found | Proposal |
|---|---|---|
| §1, §8: no OS-level listeners, `lsof` shows none | tailscale-rs always binds two OS UDP sockets (`0.0.0.0:0` and `[::]:0`) for direct WireGuard paths. `lsof` will show them. | Reword the rule: no TCP `LISTEN` sockets, and no UDP sockets except tailscale-rs's own two. The host must still work if the firewall drops all unsolicited traffic to them. |
| §4: identify the peer by user + node | The API maps a tailnet IP to a node (stable ID, hostname, tags) but exposes **no user**. Open upstream as [#478](https://github.com/tailscale/tailscale-rs/issues/478). | You want to choose which Tailscale users are allowed, so we need this. tailscale-rs already receives and parses the user data, then drops it. Expose it in our fork (1.3), and offer it upstream on #478. |
| §4: no passwords | Our service still has none. You also want the standard macOS login required, so every session starts at the login page or lock screen. | See section 2. |
| §9: license allowlist | Two dependencies fall outside the listed licenses: `dyn-eq` (MPL-2.0, [#488](https://github.com/tailscale/tailscale-rs/issues/488)) and `webpki-roots` (CDLA-Permissive-2.0). Neither is GPL, AGPL or LGPL. | Allow both as per-crate `cargo-deny` exceptions. All other non-dev dependencies passed. |
| §5.2: intra-refresh | The public VideoToolbox headers expose no intra-refresh setting. | Use an infinite GOP with acknowledged long-term reference frames (`EnableLTR`, `ForceLTRRefresh`). After loss, the encoder sends a P-frame against a frame the viewer confirmed, so there is no IDR spike. |

### 1.2 Out of date or incomplete

- **`TS_RS_EXPERIMENT` is gone** since 0.6.0, which also fixed the security-relevant findings of a third-party
  audit of the tunnel cryptography.
- **Hostname lookup already exists** in the Rust API (`peer_by_name`), although the README lists it as coming soon.
- **macOS direct connections** reached parity with Linux and Windows in 0.6.0. The README still says traffic may
  fall back to DERP more often.
- **No public call reports whether a peer is on a direct or DERP path.** Spikes will read it from the viewer's
  Tailscale app and from trace logs.
- **FileVault can be unlocked remotely** over SSH since macOS 26, but only with Remote Login on. Constraint 1 rules
  that out, so your conclusion still holds.
- **Pasteboard `detect` APIs** find patterns and metadata; they do not list types. `NSPasteboard.types` does that.
  S5 checks whether reading it triggers an alert.
- **HEVC 4:4:4 is not offered** (4:2:2 10-bit is), so the lossless path stays necessary for sharp text.
- **Low-latency rate control** is documented in H.264 terms ("only High profiles"). HEVC support needs measuring.

### 1.3 tailscale-rs risks to design around

- **Small UDP buffers.** Each socket gets 4 KiB, about three full packets, and the public API cannot change it
  ([#489](https://github.com/tailscale/tailscale-rs/issues/489)). Receiving is worst hit: one report saw 32 of
  60 fps delivered, and 60 of 60 with a 1 MiB buffer. Our video is sent by the host, where a full buffer blocks
  the sender instead of dropping.
- **Small packets.** The MTU is 1280, leaving 1252 bytes of UDP payload over IPv4.
- **Panics when the network drops** ([#439](https://github.com/tailscale/tailscale-rs/issues/439), still open).
  `rdd` must detect a dead node and restart it.
- **Key file permissions.** 0.7.1 and earlier create the node key file with loose permissions. We will save it
  ourselves as 0600 in a root-only directory.
- **No connection tracking** ([#540](https://github.com/tailscale/tailscale-rs/issues/540)). Replies to connections
  the host opens get dropped. Viewers must always connect to the host, never the reverse.

- **The tunnel is not post-quantum yet.** Tailscale 1.106 added a hybrid ML-KEM-768 handshake
  ([announcement](https://tailscale.com/blog/pqc-key-exchange)), but both ends must support it. tailscale-rs does
  not yet ([#529](https://github.com/tailscale/tailscale-rs/issues/529), work in progress), so connections to our
  host use the classical handshake. Section 2 adds our own layer.

**We fork tailscale-rs** and fix what we need, starting from `v0.7.1`:

| Fix | Upstream issue | When |
|---|---|---|
| Expose the peer's Tailscale user | #478 | S1, required for the allowlist |
| Configurable UDP buffer sizes | #489 | S1 |
| No panics when the network drops | #439 | S1 |
| Hybrid post-quantum handshake | #529 | Take it from upstream when it ships; we do not write our own cryptography |

Each fix is a small separate commit, written by us, so it can be offered upstream (issue-first, with AI use
disclosed) and dropped once upstream has it. We rebase on each upstream release. GitHub does not allow a private
fork of a public repo, so this is either a public fork or a private copy.

### 1.4 The login window is the biggest Apple-side risk

- Apple DTS says ScreenCaptureKit works before login on macOS 14.4 and later, from a LaunchAgent
  ([thread](https://developer.apple.com/forums/thread/814152)).
- Developers report it failing on macOS 15 ([thread](https://developer.apple.com/forums/thread/768146)). I found
  nothing that settles macOS 26 or 27, the versions we target.
- Apple offers a [persistent content capture](https://developer.apple.com/forums/thread/761641) entitlement for
  screen-sharing products. You must apply for it. I could not confirm whether pre-login capture needs it.

You want this to work on the login page, so it is now a requirement:
- S7 runs first and is **go/no-go**: M1 does not start until login-page capture and input work, or you accept an
  alternative.
- The service and its LoginWindow agent move from M4 to M1. The notarized installer stays in M4; until then a
  script installs the service.
- I suggest applying for the entitlement now, because I found no reliable approval time.

**FileVault limits this.** With FileVault on, a reboot stops at the pre-boot unlock screen, before macOS or our
service starts. The login page is then unreachable until someone unlocks the disk. Logging out without a reboot is
not affected.

## 2. How it runs and who gets in

**It runs as a service.** `rdd` is a LaunchDaemon: it starts at boot with nobody logged in, and launchd restarts it
if it dies. macOS does not let a daemon capture the screen properly, so launchd also runs a small helper agent in
the login page session and in the user session. Nothing needs to be opened by hand.

**What it is for.** Developers typing and moving around in apps, with the Mac at best on a remote Wi-Fi network. Delay
matters more than picture quality or full-screen video, and it must stay usable over a WAN. So:
- Small changes (a typed letter, a moved highlight, a menu) take the fastest path and never wait behind larger ones.
- When the network is slow, sharpness and frame rate give way first; typing delay gives way last.
- Old frames are dropped, not queued. A lost packet must not freeze the picture until the next full frame.

Every spike and milestone from here on is also tested under these conditions (my proposal), which our own UDP layer
simulates, so no system settings change:

| Network | Speed | Round trip | Variation | Loss | Delay we may add to the network's own, p50 / p95 |
|---|---|---|---|---|---|
| Good Wi-Fi | 50 Mbit/s | 10 ms | 5 ms | 0.1% | 40 / 60 ms |
| WAN | 20 Mbit/s | 60 ms | 10 ms | 0.5% | 45 / 80 ms |
| Poor WAN | 5 Mbit/s | 120 ms | 30 ms | 2% | 60 / 150 ms |

"Delay we add" runs from a key press at the viewer to the changed pixels on its screen, minus one network round trip.

**Getting in takes three steps:**

1. **Tailscale.** The host is reachable only over your tailnet.
2. **Allowlist.** The connecting device's Tailscale user must be on your list. Otherwise the connection closes.
3. **Standard macOS login.** You see the real login page or lock screen and log in as if you were at the Mac.
   We add no password prompt of our own, and only forward keystrokes like any others.

```yaml
access:
  allowed_users:            # Tailscale login names; required, an empty list allows nobody
    - you@example.com
```

Allowlist rules:
- If the user is unknown or the lookup fails, access is refused.
- Tagged devices belong to no user, so they are refused.
- Looking up the user relies on our tailscale-rs fork (1.3).

Login rules:
- If the Mac is unlocked when you connect, the host locks it first. No picture, input, clipboard or file data flows
  until macOS confirms it is at the login page or lock screen. If that cannot be confirmed, the session is refused.
- Clipboard and file transfer stay off until you have logged in.
- The host locks the screen when a session ends. A network blip under 60 s from the same device does not count
  (proposed).
- The audit log records each connection, refusal, unlock and lock. Keystrokes are never logged.

macOS has no documented call to lock the screen, so S8 finds a dependable way to lock it and confirm the lock.

**The attached display shows the same thing.** Whoever looks at a monitor or KVM on the Mac sees exactly the
desktop the remote user is working on:
- The host creates a virtual display, which also works with nothing attached. An attached monitor or KVM mirrors it, with
  black bars where the shapes differ. The host never blanks it.
- The host moves the Mac's real pointer. The viewer also draws its own copy at once, so an attached display's pointer trails it
  by the network delay.

**Post-quantum encryption.** Everything we send (video, input, clipboard, files) runs over QUIC with TLS 1.3 inside
the Tailscale tunnel:
- Key exchange is X25519MLKEM768 only, which combines a classical and a post-quantum algorithm. There is no
  classical fallback: a viewer that cannot do it is refused.
- Traffic uses 256-bit ciphers (AES-256-GCM or ChaCha20-Poly1305).
- Traffic recorded today therefore stays private against a future quantum computer, whatever tailscale-rs supports.
- Host and viewer prove their identity with pinned ML-DSA-65 keys, also post-quantum. S9 found the support ready.
- Candidate libraries are `quinn` and `rustls` with `aws-lc-rs`, all permissively licensed. QUIC also supplies
  streams, datagrams and congestion control, so `mux` gets smaller.

What we cannot make post-quantum: Tailscale's own sign-in and device identity, and Apple's code signing. Attacking
those needs a working quantum computer at the time of the attack. It does not expose recorded sessions.

## 3. Workspace layout

```
crates/
  proto/        wire + IPC messages, versioning, bounded parsers      no I/O, no unsafe
  engine/       tiles, classification, scroll, codec, rate control,   depends on proto
                clipboard and file-transfer state machines
  mux/          post-quantum QUIC session, channels, priorities, FEC  generic over a datagram trait
  tailnet/      tailscale-rs node, peer identity, node supervision    host only
  mac-sys/      all hand-written unsafe, one module per framework
  daemon/       rdd: the service. No macOS calls, no access to the screen
  agent/        rd-agent: screen and input (LoginWindow + Aqua)
  viewer/       decode, present, input, clipboard
xtask/          packaging, signing, notarization
fuzz/           cargo-fuzz targets for proto
spikes/         separate throwaway workspace, one crate per spike
config/         example YAML
docs/           adr/, provenance.md, threat-model.md
```

Changes from the kickoff list:
- **`core` becomes `engine`**, because `core` collides with Rust's built-in crate.
- **`net` splits into `mux` and `tailnet`**, so the viewer never compiles tailscale-rs and the mux can be tested
  over plain sockets.
- **`host` splits into `daemon` and `agent`**, so the part that faces the network cannot even link code that sees the screen.
- **The viewer is pure Rust**, so there is no FFI crate. Every crate except `mac-sys` forbids `unsafe`.
- **`spikes/` is separate**, so throwaway code never enters the product tree.

## 4. Spikes

Order: S7 and S8 first, then S1 and S2 together, then S9, S3 and S4. On 2026-12-13 the owner chose to go straight from S4
to a first usable version; S6, S5 and S2 follow as the [M1 plan](m1-plan.md) says. The first four can change the architecture, so
they report before anything depends on them. Thresholds are my proposals.

Baseline today: the Tailscale app on this MacBook reaches `minimac` directly in 4–6 ms after warm-up (8 pings).

### S1. tailscale-rs transport and identity
- **Status:** done 2026-12-13, continue with S2. Open: p95 against the Tailscale app, and a live test with a tagged
  device. See [ADR 0003](adr/0003-tailscale-node-in-the-host.md).
- **Measure:** time to a direct path over 10 starts; UDP round trip at 100 packets/s for 10 minutes (p50/p95/p99);
  host-to-viewer UDP loss from 5 to 200 Mbit/s; TCP throughput; CPU. Repeat with direct paths disabled to force
  DERP. With our fork's identity fix, look up the peer's user and node from its source address. Drop the network for 60 s and time recovery.
- **Pass:** direct within 10 s in 9 of 10 starts; p95 within 3 ms of the Tailscale app's; under 0.5% loss at
  50 Mbit/s; correct user and node every time; a user not on the list and a tagged device are both refused;
  recovery within 30 s.
- **DERP target, not a blocker:** 10 Mbit/s usable. Measured over a phone's hotspot: 1.4 to the mini, 4.0 from it.
- **If it fails:** stop and review the transport before any other work.

### S2. Firewall
- **Measure:** S1 with "Block all incoming" on; `lsof` on the host; a port scan of the host's LAN address;
  reachability after 12 idle hours; tailnet join after a reboot with nobody logged in.
- **Pass:** still a direct path; no TCP `LISTEN` and only the two expected UDP sockets; scan finds nothing of ours;
  reachable after idle and before login.
- **If only DERP works:** usable but slower. Your call whether that is good enough.
- **Starting state, 2026-12-13:** "Block all incoming" is **off** on the mini (the firewall itself is on), and Apple
  Screen Sharing answers over Tailscale. Turn the setting on for this spike, then also check whether it blocks traffic
  arriving through the Tailscale app.

### S3. ScreenCaptureKit on a headless Mac
- **Status:** measured 2026-12-13. The host uses a virtual display at 120 Hz, mirrored on whatever is attached, and compares
  frames itself. It works with nothing attached. Open: a virtual display on the login page. See
  [ADR 0005](adr/0005-headless-display.md).
- **Measure:** dummy plug versus virtual display: frames delivered on a static screen for 60 s, dirty-rect accuracy
  against a pixel diff, frame rate, capture delay, and available HiDPI sizes.
- **Pass:** no new frames while static; dirty rects cover every changed pixel; 60 fps under motion.
- **Output:** a recommendation on the headless display question, with numbers.

### S4. HEVC encode latency
- **Status:** measured 2026-12-13. Video misses the targets (9.8 ms at 1440p, 18.2 ms at 4K), but typing and scrolling do
  not need it: exact changed pixels take 1 to 2 ms. See [ADR 0006](adr/0006-what-to-send.md).
- **Measure:** encode time at 1080p, 1440p and 4K at 60 fps, with and without low-latency rate control; frame-size
  overshoot; whether LTR refresh works for HEVC; H.264 for comparison.
- **Also measure (added):** what developers do most: typing, a blinking cursor, scrolling code, opening a menu, dragging a
  window. Time and bytes per change with HEVC against sending only the changed area without loss. This decides whether
  the lossless path moves from M2 to M1.
- **Pass:** p95 at or under 8 ms at 1440p and 16 ms at 4K; no frame over 2x its budget after the first.

### S5. Finder paste of promised files
- **Status:** measured between two programs, see [ADR 0010](adr/0010-clipboard.md). Finder itself is still open.
- **Measure:** 1 KB, 50 MB and 1 GB pastes at throttled speeds, with stalls of 1 to 120 s; multiple files and
  folders; cancel; which pasteboard calls trigger privacy alerts.
- **Pass:** a 50 MB paste at 10 MB/s completes cleanly.
- **Output:** the size and time limit where Finder hangs or gives up. That sets the automatic threshold.

### S6. Latency harness
- **Issue:** a headless host has no screen to film.
- **Build:** the viewer sends an input, a host test app flips a patch, and the viewer times the patch's arrival.
  One clock, no camera, runs on every change. A 240 fps phone recording of the viewer calibrates it. The
  mini needs no monitor: its picture comes from the virtual display, so only the viewer's screen counts.
- **Pass:** median repeatable within 4 ms (one camera frame) across 5 runs.

### S7. Login-page capture and input (added, go/no-go)
- **Status 2026-12-13: passed, go.** Our program logs in after a logout, logs in after a restart and unlocks the lock
  screen by itself on macOS 26.6.2. See [ADR 0001](adr/0001-login-page-capture-and-input.md).
- **Measure:** with a signed agent in the LoginWindow session: is the captured image real or black; do injected keys
  and clicks land; does it survive the switch into the user session. Test after a reboot, after a logout, and on the
  lock screen. Record which permissions and entitlements are needed.
- **Pass:** in all three cases you can log in or unlock using only our capture and input.
- **If it fails:** retest with the entitlement. If that fails too, I bring you options before any M1 work. Apple's
  older capture APIs are obsolete on macOS 26, so they are not a fallback.

### S8. Lock on connect (added)
- **Status 2026-12-13:** 100 locks, no desktop frame in the lock-screen-only capture. The slowest took 1.27 s, so
  the limit was raised from 1 s to 2 s. Display asleep and nobody logged in are still to test. See [ADR 0002](adr/0002-lock-on-connect.md).
- **Measure:** ways to lock the screen from the service; how to confirm it is locked; time from request to confirmed
  lock; whether any unlocked frame can escape; the same with nobody logged in and with the display asleep.
- **Pass:** 100 of 100 connects show only the lock screen or login page, locked within 2 s (was 1 s).
- **If it fails:** fall back to our own macOS password check before the session starts.

### S9. Post-quantum QUIC over the tailnet (added)
- **Status:** passed 2026-12-13, with ML-DSA-65 signatures. See [ADR 0004](adr/0004-post-quantum-quic.md).
- **Measure:** QUIC through the tailscale-rs UDP socket: handshake time and size (it no longer fits one packet),
  added latency and CPU, loss at 50 Mbit/s, the effect of the 4 KiB receive buffer, and how mature ML-DSA is.
- **Pass:** X25519MLKEM768 negotiated every time; a classical-only client refused; under 2 ms added at p95; under 1 s
  to connect on a direct path.
- **If it fails:** keep the same key exchange but replace QUIC with a simpler record layer over UDP.

Each spike ends with an ADR in `docs/adr/` holding the numbers, the decision and the sources used.

### Test equipment: JetKVM

The mini is an M1 (Macmini9,1) with 16 GB. It has FileVault on and no Rust or Xcode tools, so we build elsewhere and
copy the signed app over.

**Since 2026-12-13 the HDMI cable is unplugged and stays that way** (owner's choice), because headless is the normal case.
Only USB is still connected, so the JetKVM can type but shows no picture. With both cables, it gave us:
- **An independent view.** In S7 and S8 we compare its picture of the login page with what our capture returns.
- **A remote console.** Permission prompts, the login page and the FileVault unlock screen can be handled from
  anywhere, also when our own code is broken.
- **A display.** The mini sees a 1920x1200 monitor, so S3 needed no dummy plug. Its largest HiDPI size is 1024x640
  points.

Typing into it from browser automation loses the Shift key, so it is not safe for entering commands.

It is a testing and recovery tool; the product does not depend on it. We use it as it ships and do not read its
source, because I have not checked its license (kickoff section 9).

## 5. Open decisions

| Decision | Recommendation | Needed by |
|---|---|---|
| Project name (private repo under github.com/brianmacy) | Yours to pick | Before the first commit |
| Reworded listener rule (1.1) | Accept | S2 |
| tailscale-rs fork: public or private copy | Public: the fixes are meant for upstream, and nothing in them is specific to this project | S1 |
| License exceptions (1.1) | Accept both | S1 |
| Classical signatures until ML-DSA support matures (2) | Not needed: S9 found ML-DSA ready | closed |
| Lock when a session ends; 60 s grace for network blips (2) | On; 60 s | M1 |
| Headless display | Virtual, mirrored on attached displays, decided by the owner ([ADR 0005](adr/0005-headless-display.md)) | closed |
| FileVault on the mini | Off, if you are comfortable with its physical security. It is the only way to reach the login page after every reboot. If on, planned reboots can use `fdesetup authrestart`, but a power loss needs you at the console. | S7 reboot test |
| Viewer UI | Pure Rust, decided by the owner: Swift adds a layer and little benefit | closed |
| Lossless tile codec | zstd level 1 ([ADR 0006](adr/0006-what-to-send.md)) | M1, see the [M1 plan](m1-plan.md) |

## 6. What I need from you

1. For S1: in the Tailscale admin console, create `tag:remote-desktop`, allow only the users you want to reach it,
   and generate a tagged auth key. Save it to a file on the mini. Do not paste it into chat.
2. For everything: Remote Login on the mini during M0, so builds can be copied over and logs read. Tailscale SSH is not
   an option, because on macOS its server needs the open-source `tailscaled`.
3. For S7: time at the mini to approve Screen Recording, and the entitlement request sent from your Apple Developer
   account. I can draft the text.
4. For S3: nothing more. The HDMI cable is unplugged and stays that way.
