# ADR 0005: A virtual display, mirrored on whatever is attached

- **Status:** accepted (2026-12-13). The owner chose virtual, because most Macs will run with nothing attached. Works
  with nothing attached. The login page still needs a test before M1 relies on it; see the end.
- **Spike:** S3, code in [spikes/s3-capture](https://github.com/brianmacy/porthole/tree/f468c856ecd1692e4e0ecada6eabe1af2cf10399/spikes/s3-capture), removed since
- **Test setup:** Mac mini M1, macOS 26.6.2, user logged in, screen unlocked. The "real" display is the JetKVM, which
  looks like an ordinary 1920x1200 monitor and stands in for a dummy plug. The virtual displays were made by our own
  program with no hardware.

## Decision

1. The host always creates a virtual display and captures that one. It works with nothing attached, and its size fits the
   viewer.
2. Any attached display mirrors it. Whoever looks at a monitor or KVM sees exactly what the remote user sees and does
   (owner's requirement).
3. The virtual display runs at 120 Hz with HiDPI, and capture has no frame-rate limit (`minimumFrameInterval` 0). Delay
   matters most, and 120 Hz makes it shorter.
4. The host finds changes by comparing frames itself. macOS's list of changed areas is only a hint, because it is
   sometimes incomplete and often far too large.
5. If macOS refuses to create the virtual display, the host captures the attached one, if there is one.

**The risk** is the private interface (`CGVirtualDisplay`). Apple does not document it and can change it in any update, and
it rules out the Mac App Store. All use of it stays in one small module, and each new macOS release needs a test before
we support it.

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

With the JetKVM mirroring the virtual display, 30 to 60 drawing changes and 1 to 10 s of motion:

| Virtual display | Mirrored | Frames per second | Drawing to our callback, p50 / p95 / worst |
|---|---|---|---|
| 1920x1080, 60 Hz | yes | 60.0 | 17.6 / 23.1 / 23.9 ms |
| 2560x1440 HiDPI, 60 Hz | no | 60.0 | 16.3 / 23.6 / 24.5 ms |
| 2560x1440 HiDPI, 60 Hz, 2 runs | yes | 60.0 | 18.0 and 19.5 / 27.8 and 27.5 / 27.9 ms |
| 3840x2160 HiDPI, 60 Hz | yes | 60.0 | 16.1 / 24.1 / 24.7 ms |
| **2560x1440 HiDPI, 120 Hz** | no | 120.0 | 10.9 / 14.6 / 15.5 ms |
| **2560x1440 HiDPI, 120 Hz** | yes | 120.2 | 12.1 / 18.6 / 19.2 ms |

The JetKVM's own picture showed the same desktop, with black bars where the shapes differ.

With **nothing attached** (HDMI cable unplugged), 60 drawing changes and 15 s of motion:

| Virtual display | Frames per second | Drawing to our callback, p50 / p95 / worst |
|---|---|---|
| 1920x1080, 60 Hz | 60.0 | 10.9 / 18.7 / 20.0 ms |
| 3840x2160 HiDPI, 60 Hz | 60.0 | 13.6 / 21.3 / 21.5 ms |
| **2560x1440 HiDPI, 120 Hz** | 120.0 | 10.3 / 14.6 / 15.3 ms |

- Unplugging the cable did not lock the unlocked session, and it stayed unlocked for the 8 minutes of the run.
- With no display, macOS still lists one display of its own as a placeholder. It leaves the list while ours exists and
  a new one appears when ours ends.

| HiDPI sizes | Largest |
|---|---|
| Real (JetKVM) | 1024x640 points, drawn at 2048x1280 |
| Virtual | any size tried: 1280x720 points at 2560x1440, 1920x1080 points at 3840x2160 |

## Against the pass criteria

| Criterion | Result |
|---|---|
| No new frames while static for 60 s | at most one per display, with 0 to 44 changed pixels; met in practice, not to the letter. With nothing attached we watched for 30 s |
| Changed areas cover every changed pixel | **not met**: 14 of more than 14,000 compared frames had missed pixels, so we compare frames ourselves |
| 60 fps under motion | met on every display without a limit; missed on every display with a limit of 60 |

## macOS's changed areas are neither complete nor exact

- **Incomplete.** With the desktop visible, 14 frames had up to 1,990 changed pixels outside every reported area: 12
  while mirroring, and 2 at 120 Hz with nothing attached. Most of the places we logged were in the Dock, which is
  translucent. One of the last 2 reached well above it. We did not measure how visible the difference is.
- **Too large.** When a 16x16 square changed, macOS usually reported our whole window. Occasionally it reported just the
  square. So the size depends on how an app draws.

Comparing every frame ourselves kept up with 60 fps at 4K and 120 fps at 1440p. It also gives the exact small areas that
make typing cheap to send.

## What this means for the design

- **The process that makes a virtual display must handle app events**, or it never sees the display's modes.
- **Select the HiDPI mode after creating the display, for good and always for the same first size.** Otherwise macOS starts
  each new display without HiDPI, so with twice as many points for 0.1 to 0.4 s. On 2026-12-14 Siri's window (Command-Space)
  saved a position on such a display. It was off the real screen, and the window then jumped in and out seven times per
  second whenever it was open. After a HiDPI display, macOS switches to other sizes directly. Only the very first display on
  a Mac still starts wrong. `cargo run -p mac-sys --example sizes` checks this.
- **Mirror for this process only** (`kCGConfigureForAppOnly`). The virtual display and the mirroring end with the process,
  so a crash gives an attached monitor its normal picture back.
- **Read changed areas as dictionaries.** Apple's header promises `NSValue`. Others see the same on macOS 27
  ([bug report](https://github.com/doom-fish/screencapturekit-rs/issues/174)).

## Not tested

Needed before M1 relies on this:

- A virtual display on the login page, and the handover from there to the user's session.

Later:

- Changing the size while connected, and plugging in a monitor during a session.
- What happens to open windows when the virtual display ends.
- Memory use of capture. What capturing and comparing take of a processor together is in
  [ADR 0006](0006-what-to-send.md#a-dragged-window).

## Sources

- Our own test logs.
- Apple's ScreenCaptureKit and CoreGraphics headers and the WWDC22 session "Take ScreenCaptureKit to the next level".
- The names and types of the virtual display methods, listed from the Objective-C runtime on our own Mac.
- Google's WebRTC screen capturer (BSD), read after our code was written, to check how it reads changed areas. The bug
  report above was used for the same check. No code was copied from either.
