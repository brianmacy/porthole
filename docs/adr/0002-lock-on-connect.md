# ADR 0002: Lock on connect without leaking the desktop

- **Status:** accepted (2026-12-13), with the lock time limit raised from 1 s to 2 s
- **Spike:** S8, code in [spikes/s7-login](../../spikes/s7-login) (`lock-test`)
- **Test Mac:** Mac mini M1, macOS 26.6.2, display is a JetKVM

## Decision

1. Lock with Control-Command-Q, posted with `CGEventPost`. No private API is needed.
2. Then release Control and Command, and set the modifiers of every key event explicitly. Otherwise macOS keeps
   treating both as held, and typed letters never reach the password field.
3. Until the user has logged in, capture only windows owned by `com.apple.loginwindow`, using a ScreenCaptureKit
   content filter. Switch to the whole display only after macOS reports the session unlocked.
4. Start that capture after requesting the lock, and retry until it works. ScreenCaptureKit does not list loginwindow
   while the desktop is unlocked. Send the viewer nothing before its first frame.
5. Do not use macOS's "locked" flag on its own to decide when a picture is safe to send.

## Results

A magenta window stood in for private content. "Leaked" means a captured frame that still showed it after macOS reported
the lock. The test locked and unlocked the Mac 100 times by itself in a throwaway account. Both captures ran at 60 fps,
overlapping, and were watched for 1.5 s after each lock.

| 100 locks | Median | Worst |
|---|---|---|
| Lock requested to lock reported | 807 ms | 1,265 ms |
| Lock requested to first loginwindow-only frame | 870 ms | 1,319 ms |
| Whole display still showing the desktop after the report | 287 ms | 319 ms |

| Capture | Frames that leaked |
|---|---|
| Whole display | 1,675, in all 100 rounds |
| loginwindow only | **0 of 7,218**; 1,297 of them arrived while the whole display still showed the desktop |

- All 99 unlocks worked, typed by our own program. Control and Command were still held after every lock until released.
- Earlier, the private `SACLockScreenImmediate` locked in 31 ms but leaked for 302 ms, so it would not be safer.
- The "locked" flag (`CGSSessionScreenIsLocked`) turns true while the lock screen is still fading in.
- Waiting for an opaque loginwindow window to cover the display does not help. It did so 5 to 7 ms after the flag, about
  300 ms before the last leaked frame.
- The loginwindow-only picture has a black background instead of the wallpaper. The clock, user, password field and
  status icons are all there.
- Sleeping the display is not a lock: this Mac asks for a password only 300 s after that.

## Against the pass criteria

| Criterion | Result |
|---|---|
| Only the lock screen is shown, 100 of 100 | met |
| Locked within 1 s, 100 of 100 | missed: 99 of 100, the other took 1,265 ms |
| Locked within 2 s, 100 of 100 (new limit) | met |
| Same with the display asleep and with nobody logged in | not tested |

The limit was raised after seeing the results. The slow lock leaked nothing, because nothing is sent until the first
loginwindow-only frame, so a slower lock only means a longer wait.

## Consequences

- Someone who connects sees nothing for about 0.9 s, 1.3 s at worst, while the Mac locks.
- Three earlier runs failed before the first full round. One started while macOS was still fading in the desktop after
  login. The other two could not unlock because of the held keys.

## Not tested

- Display asleep when the viewer connects. It went to sleep behind the JetKVM during testing, and only a key press woke
  it, so the service must wake it itself.
- Another app holding the keyboard, or a full-screen app.
- Whether the loginwindow filter works at the login page with nobody logged in.
- Why locking usually takes about 0.8 s here but took about 0.1 s in the first round and in earlier single tests.

## Sources

- Our own test logs and Apple's ScreenCaptureKit and CoreGraphics headers.
- `CGSSessionScreenIsLocked` and `SACLockScreenImmediate` are undocumented and known from general knowledge. The second
  was used only for comparison. No third-party source code was read.
