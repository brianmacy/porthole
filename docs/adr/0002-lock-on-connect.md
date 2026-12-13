# ADR 0002: Lock on connect without leaking the desktop

- **Status:** proposed; needs the 100-lock run (2026-12-13)
- **Spike:** S8, code in [spikes/s7-login](../../spikes/s7-login) (`lock-test`)
- **Test Mac:** Mac mini M1, macOS 26.6.2, display is a JetKVM

## Proposed decision

1. Lock with Control-Command-Q, posted with `CGEventPost`. No private API is needed.
2. Until the user has logged in, capture only windows owned by `com.apple.loginwindow`, using a ScreenCaptureKit
   content filter. Switch to the whole display only after macOS reports the session unlocked.
3. Do not use macOS's "locked" flag on its own to decide when a picture is safe to send.

## Results

A magenta window stood in for private content. "Leaked" means captured frames that still showed it after macOS reported
the lock. Capture ran at 60 fps and was watched for 3 s after the lock.

| Lock method | Capture | Reported locked after | Leaked frames | Last leak after the report |
|---|---|---|---|---|
| Shortcut | whole display | 137 ms | 17 of 118 | 420 ms |
| Shortcut | whole display | 45 ms | 19 of 134 | 317 ms |
| Private function | whole display | 31 ms | 18 of 141 | 302 ms |
| Shortcut | loginwindow only | 114 ms | 0 of 146 | none |

- The "locked" flag (`CGSSessionScreenIsLocked`) turns true while the lock screen is still fading in.
- Waiting for an opaque loginwindow window to cover the display does not help. It did so 5 to 7 ms after the flag, about
  300 ms before the last leaked frame.
- The loginwindow-only picture has a black background instead of the wallpaper. The clock, user, password field and
  status icons are all there.
- Sleeping the display is not a lock: this Mac asks for a password only 300 s after that.

## Limits of this evidence

- The loginwindow-only round started capturing after the lock was reported. With 146 frames in 3 s, its first frame came
  about 0.5 s later, when the fade may already have ended. The missing wallpaper shows that the filter excludes other
  windows, but the next run must start this capture before the lock to prove it.
- Four locks, not the 100 the pass criteria require. Nobody can type a password 100 times, so that run needs a throwaway
  account that the test can unlock itself.
- Not tested: display asleep when the viewer connects, another app holding the keyboard, and whether the filter works at
  the login page with nobody logged in.

## Sources

- Our own test logs and Apple's ScreenCaptureKit and CoreGraphics headers.
- `CGSSessionScreenIsLocked` and `SACLockScreenImmediate` are undocumented and known from general knowledge. The second
  was used only for comparison. No third-party source code was read.
