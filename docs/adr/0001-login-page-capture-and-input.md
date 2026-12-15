# ADR 0001: Login page capture and input from a LaunchAgent

- **Status:** accepted (2026-12-13); all three pass criteria met
- **Spike:** S7, code in [spikes/s7-login](https://github.com/brianmacy/porthole/tree/f468c856ecd1692e4e0ecada6eabe1af2cf10399/spikes/s7-login), removed since
- **Test Mac:** Mac mini M1, macOS 26.6.2, FileVault on, display is a JetKVM

## Decision

Use a Developer ID signed LaunchAgent, loaded in both the `LoginWindow` and `Aqua` sessions. It captures with
ScreenCaptureKit and posts input with `CGEventPost`. The binary must contain an empty `__CGPreLoginApp` section.

## Results

Each run captured at 1280x800, moved the pointer, typed two characters and deleted them.

| Screen | Build | Capture | Pointer error | Typing |
|---|---|---|---|---|
| Lock screen | without marker | works | 0.0 pt | works |
| Login page, run 1 | without marker | works | invalid | invalid: a macOS prompt and the user's mouse interfered |
| Login page, run 2 | without marker | works | 490.5 pt | **fails**, no pixels changed |
| Login page, run 3 | with marker | works | 0.0 pt | works |

Then, in a throwaway account, with nobody touching the Mac:

| Case | Result |
|---|---|
| Log in after a logout | works: password typed, Return pressed, desktop started within 1 s. One run. |
| Log in after a restart | works: the agent started 9 s after boot and the desktop 17 s after boot. One run, with `fdesetup authrestart`. |
| Unlock the lock screen | works, 99 of 99, in the S8 run ([ADR 0002](0002-lock-on-connect.md)) |

- At the login page the agent runs as root. In run 3 its capture was set up 0.4 s after it started.
- The first stream at the login page stops within a second (ScreenCaptureKit error -3815, no displays) while the
  session changes over. Restarting it once was enough each time. The real agent must do the same.
- The same error appears while the display is off, and repeats until it wakes. S8 has to cover this.

## Why the marker is needed

In run 2 macOS had granted both permissions, but logged: "This program is not permitted to connect to or launch Window
Server before login." Apple's own pre-login programs (loginwindow, SecurityAgent, ScreensharingAgent, VoiceOver) all
carry the `__CGPreLoginApp` section and ours did not. Adding it was the only change between runs 2 and 3. The build
script now fails if it is missing.

## Permissions

- Screen Recording and Accessibility, granted once in System Settings. They also apply at the login page, and they
  survived installing a new build signed with the same identity.
- A further prompt asks to "bypass the system private window picker". It was asked separately in the user session and
  **on the login page itself**, where it took the keyboard. It did not return in runs 2 and 3. We expect macOS to
  repeat it over time, which would block a Mac with no screen. Apple's persistent content capture entitlement is meant
  for this, but we have not tested it.
- While we capture, the lock screen shows "Your screen is being observed".

## Other findings

- In run 1 the mini was offline on the tailnet while logged out, although Tailscale's network extension was running,
  and back once the user logged in. It stayed reachable on the local network. Our service must not depend on the
  Tailscale app's connection. S1 must check that the embedded node stays up while logged out.

## Not tested yet

- Whether mouse clicks do anything. The login test clicked the password field with the pointer 0.0 pt off, but that
  field already had the keyboard, so the click proves nothing. Choosing another user would.
- An ordinary restart or a power loss. With FileVault on, both stop at Apple's disk unlock screen, before macOS and our
  agent start. Only `fdesetup authrestart` skips it, once, and it must be run before the restart.

## Sources

- Our own test logs, the macOS unified log, and `otool -l` on programs shipped with macOS.
- The meaning of the `__CGPreLoginApp` section is general knowledge, confirmed by run 3. No third-party source code was
  read.
- Apple DTS on ScreenCaptureKit before login: <https://developer.apple.com/forums/thread/814152>
