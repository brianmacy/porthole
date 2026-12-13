# ADR 0005: Capture a virtual display, at the display's own rate

- **Status:** proposed (2026-12-13). Measurements are done; the choice of display is the owner's (plan, section 5).
- **Spike:** S3, code in [spikes/s3-capture](../../spikes/s3-capture)
- **Test setup:** Mac mini M1, macOS 26.6.2, user logged in, screen unlocked. The "real" display is the JetKVM, which
  looks like an ordinary 1920x1200 monitor and stands in for a dummy plug. The virtual displays were made by our own
  program with no hardware.

## Proposal

1. The host creates a virtual display that fits the viewer. If macOS refuses, it captures whatever display is attached.
2. Capture runs without a frame-rate limit (`minimumFrameInterval` 0).
3. Reported changed areas are trusted to be complete, but not to be small.

The risk is the private interface (`CGVirtualDisplay`). Apple does not document it and can change it in any update, and it
rules out the Mac App Store. Keeping a dummy plug or the JetKVM attached makes such a change an inconvenience, not an
outage.

## Results

No frame limit, 60 drawing changes and 15 s of motion per display:

| Display | Pixels | Frames per second | Drawing to our callback, p50 / p95 / worst |
|---|---|---|---|
| Real, 70 Hz | 1920x1200 | 69.9 | 14.9 / 22.3 / 23.6 ms |
| Virtual, 60 Hz | 1920x1080 | 60.0 | 15.6 / 23.9 / 24.4 ms |
| Virtual, 120 Hz | 1920x1080 | 120.1 | 11.2 / 15.2 / 16.1 ms |
| Virtual, HiDPI, 60 Hz | 2560x1440 | 60.0 | 13.3 / 20.2 / 39.4 ms |
| Virtual, HiDPI, 60 Hz | 3840x2160 | 60.0 | 14.7 / 22.7 / 23.7 ms |

With a limit of 60 the same displays gave only 53 to 58 frames per second, and p50 delay rose by 2 to 9 ms.

| HiDPI sizes | Largest |
|---|---|
| Real (JetKVM) | 1024x640 points, drawn at 2048x1280 |
| Virtual | any size tried: 1280x720 points at 2560x1440, 1920x1080 points at 3840x2160 |

## Against the pass criteria

| Criterion | Result |
|---|---|
| No new frames while static for 60 s | one per display, with no changed pixels; met in practice, not to the letter |
| Changed areas cover every changed pixel | met, none missed in more than 6,000 compared frames |
| 60 fps under motion | met on every display without a limit; missed on every display with a limit of 60 |

## Changed areas can be much larger than the change

When a 16x16 square changed, macOS usually reported our whole window: the full screen for a window that covers it, and
exactly the window's size for an ordinary window. Occasionally it reported just the square. So the size depends on how an
app draws, not on the display. Comparing the frames ourselves kept up with 60 fps at 4K and 120 fps at 1080p, so the host
can find the exact area if S4 shows that it helps.

## What this means for the design

- **Read changed areas as dictionaries.** Apple's header promises `NSValue`. Others see the same on macOS 27
  ([bug report](https://github.com/doom-fish/screencapturekit-rs/issues/174)).
- **The process that makes a virtual display must handle app events**, or it never sees the display's modes.
- **Select the HiDPI mode after creating the display.** macOS may start it without HiDPI.
- **A virtual display disappears with the process that made it.** What happens to windows on it was not tested.

## Not tested

- A Mac with no display attached at all. This needs the JetKVM's HDMI cable unplugged.
- A virtual display on the login page, and one that lives through logout and login.
- Changing the virtual display's size while connected.
- Changed areas in real apps.
- CPU and memory use of capture.

## Sources

- Our own test logs.
- Apple's ScreenCaptureKit and CoreGraphics headers and the WWDC22 session "Take ScreenCaptureKit to the next level".
- The names and types of the virtual display methods, listed from the Objective-C runtime on our own Mac.
- Google's WebRTC screen capturer (BSD), read after our code was written, to check how it reads changed areas. The bug
  report above was used for the same check. No code was copied from either.
