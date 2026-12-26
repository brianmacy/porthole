# ADR 0006: Exact changed pixels first, video only for what is too big

- **Status:** accepted (2026-12-13), together with the [M1 plan](https://github.com/brianmacy/porthole/blob/f468c856ecd1692e4e0ecada6eabe1af2cf10399/docs/m1-plan.md)
- **Spike:** S4, code in [spikes/s4-encode](https://github.com/brianmacy/porthole/tree/f468c856ecd1692e4e0ecada6eabe1af2cf10399/spikes/s4-encode), removed since
- **Test setup:** Mac mini M1, macOS 26.6.2, started over SSH. The program draws its own pictures: an editor with
  colored source code, in HiDPI, changed the way a developer changes it.

## Decision

1. **The normal path sends exactly what changed, without loss.** The host compares frames in 32x32 tiles, compresses the
   changed ones with zstd level 1, and sends them. This covers typing, the text cursor, menus and switching windows.
2. **Scrolling is sent as "this area moved" plus the new strip.** The host finds the distance by itself, from
   pairs of rows, since every single row is there twice where an app does not support HiDPI (added 2026-12-26).
3. **Video (HEVC) is only for changes that are too big for the connection,** such as playing a video, dragging a large
   window, or switching windows on a slow WAN. The exact pixels follow once the picture settles.
4. **When we use video, we use normal rate control tuned for speed, not Apple's low-latency mode,** which is slower.
   Since 2026-12-26 that means a constant bit rate, see the design below.
5. **The exact path moves from M2 to M1 and comes before video.** It is both faster and simpler.
6. **A big change travels in pieces** (added 2026-12-14). Each takes the connection about 50 ms, and the viewer shows it as
   soon as it arrives. In the first real sessions 4.1 MB went out as one change, and the window stood still for 5.8 s.
   The price is that a big change appears from top to bottom instead of all at once. How many tiles fit is estimated from the last
   piece. If a piece still becomes more than twice too large, as when a photo replaces text, it is made again with fewer tiles.
7. **The mouse pointer is not part of the picture** (added 2026-12-14). The viewer draws it, so it follows the hand at once. The
   host sends its shape whenever that changes, such as at the edge of a window, but not before the user has logged in. Asking
   macOS whether it has changed takes 1 µs, so the host does that every 20 ms. Reading the shape (about 1 ms) uses
   `NSCursor.currentSystemCursor`, which Apple wants to remove one day. Then the pointer would stay an arrow.
8. **macOS says where to look** (added 2026-12-23). ScreenCaptureKit names the areas that have changed in each picture, so only their
   tiles are compared. The areas of skipped pictures and the tiles still to be sent are added up. What macOS leaves out would stay
   wrong at the viewer, so once a second, and once more after the last change, the whole picture is compared as before. If that
   finds a change that macOS did not name, the agent logs where, and what macOS had named near it, and compares whole
   pictures until 5 s after the last such time. The log also says whether macOS named the place later. Until 0.1.10 it compared whole
   pictures for the rest of the session, which a real headless host reached within a minute.

## Results

2560x1440, time on the host per change and bytes sent, p50 / p95:

| Change | Exact, time | Exact, size | Video, time | Video, size | Video, quality |
|---|---|---|---|---|---|
| Typing a letter | **0.7 / 0.8 ms** | **0.7 / 1.5 KB** | 9.1 / 9.4 ms | 0.6 / 31.2 KB | 42 dB |
| Text cursor blinks | **0.7 / 0.8 ms** | **0.5 / 0.5 KB** | 9.4 / 10.9 ms | 9.6 / 46.7 KB | 35 dB |
| Scrolling text | **1.9 / 2.1 ms** | 5.7 / 12.2 KB | 9.2 / 9.6 ms | 5.4 / 12.6 KB | 37 dB |
| Menu opens or closes | **1.7 / 2.2 ms** | 25 / 67 KB | 9.3 / 11.5 ms | 54 / 131 KB | 42 dB |
| Switching windows | **3.4 / 3.5 ms** | 136 / 138 KB | 9.7 / 10.3 ms | 161 / 201 KB | 37 dB |
| Dragging a window | 2.9 / 3.2 ms | 107 / 115 KB | 9.2 / 9.6 ms | **1.6 / 8.6 KB** | 34 dB |

- Exact time is comparing, looking for scrolling, and zstd. The p95 values are sums of the separate steps. Video is the faster of the two modes at 50 Mbit/s. Quality is PSNR inside the changed area; exact has no loss.
- Video also takes 4 to 9 ms to decode on an M1. We did not measure how fast the viewer unpacks exact pixels.
- At 3840x2160 the exact path takes 1.5 ms for typing and 3.6 ms for scrolling.
- lz4 took as long as zstd for twice the bytes, so zstd wins. A palette format of our own is an option for later.

At 5 Mbit/s a typed letter takes 1 ms to send and a scroll step 9 ms. Switching windows takes 220 ms, which is where
video helps: it showed a rough picture in 80 ms.

**Video encoding, scrolling text at 60 fps and 50 Mbit/s, p50 / p95:**

| Size | HEVC, tuned for speed | HEVC, low-latency mode | H.264, tuned for speed | H.264, low-latency mode |
|---|---|---|---|---|
| 1920x1080 | **6.3 / 6.6 ms** | 10.9 / 11.5 ms | 7.7 / 8.0 ms | 10.1 / 10.6 ms |
| 2560x1440 | **9.3 / 9.8 ms** | 15.5 / 16.4 ms | 11.7 / 12.1 ms | 15.1 / 15.8 ms |
| 3840x2160 | **17.6 / 18.2 ms** | 29.4 / 30.7 ms | 23.1 / 23.7 ms | 28.5 / 29.6 ms |

## Against the pass criteria

| Criterion | Result |
|---|---|
| p95 at or under 8 ms at 1440p | **not met**: 9.8 ms. Met at 1080p |
| p95 at or under 16 ms at 4K | **not met**: 18.2 ms |
| No frame over twice its share after the first | met when scrolling at 60 fps and 50 Mbit/s. Not met when most of the picture changes at once, or at 5 Mbit/s |

We accept this, because typing and scrolling no longer wait for the encoder.

## Why not low-latency mode

- It is about 1.7 times slower, and no speed option changed that. "Speed over quality" is not supported in this mode.
- At 5 Mbit/s it dropped 8 of 10 blinks, menus and window switches, and 10 of 50 typed letters. Those are the changes
  that matter most here.
- Its one advantage is carrying on from an older frame that the viewer confirmed. That worked with HEVC and H.264, but
  when scrolling that frame was as big as a complete one (159 against 118 KB).

Normal mode needs `RealTime` off. With it on, single changes took 16 ms instead of 9. It sends a complete frame only
when asked. After a loss without one, the HEVC decoder refuses the next frame, so the viewer notices.

Letting macOS deliver video-format frames instead of BGRA would save about 0.6 ms at 1440p. Comparing needs BGRA.

## Video: the design (2026-12-26, being built)

**Today,** a video of 1280x720 at 30 Hz over 50 Mbit/s, 20 ms there and back and 0.2% loss, reaches its display after 205 ms (p50) and
368 ms (p95), exact and in pieces. **Goal:** under 80 and 150 ms, and keys no slower than today.

**Measured** on an M1 Max with drawn pictures like film, one run each, at 40 Mbit/s unless named. The median, and in brackets p95:

| | |
|---|---|
| Encode 1280x720, `ConstantBitRate` | 5.3 ms (5.8) |
| Decode 1280x720 | 3.1 ms (3.9) |
| Processor time to encode one | 0.7 to 1.7 ms; the exact way costs the host and the viewer 33 ms together |
| Part of the captured picture, without a copy of ours | encoded 0.8 ms sooner than with one, for 0.8 ms more processor time: VideoToolbox copies it itself |
| First encoder of a process, and its first picture | about 100 ms, then 45 ms |

Whether the size of the pictures follows the connection decides more than the time to encode them. From 40 to 8 Mbit/s and back:

| Control | Encode | What it did |
|---|---|---|
| `AverageBitRate` | 3.8 ms | **stayed at 40** for all 60 pictures; every second one was over twice as big as the next |
| the same with `DataRateLimits` | 4.1 ms | followed after 6 pictures, then sent next to nothing for several; used only 70% of the rate |
| the same with `RealTime` | 13.5 ms | followed after 2 |
| **`ConstantBitRate`** | **5.3 ms** | **followed after 2; even sizes; for 10 pictures up to 40% over a rate that rose** |
| a new encoder at each change | 3.8 ms | followed at once, for 40 ms and a complete picture each time |
| our own QP for each picture | 4.0 ms | not supported; it was ignored |
| low-latency mode | 11.1 ms | never used more than 13 Mbit/s |

So point 4 above becomes: `ConstantBitRate`, `RealTime` off, no reordering.

1. **When.** Exact pixels stay the rule, and on a fast network video never starts. If changes were left over for 200 ms, and tiles that
   changed in most pictures of the last 300 ms cause most of them, the rectangle around those becomes the video: one at a time, at least
   256x256, even coordinates. It ends when exact pixels would fit again, or when nothing in it has changed for 250 ms.
   The encoder is made on another thread, and exact pieces go on until its first picture is there.
2. **Bit rate:** 80% of the connection's speed, which **the viewer measures and says with each confirmation** (built, version 8 of the
   messages): the size of a picture by the time from its first byte to its last, the middle one of the last five. The speed that `Flow`
   measures won't do. It counts the way there and back as time to send, so 30 small pictures a second would get 20% of the connection at a
   delay of 20 ms, and nothing at 27 (calculated). Measured in the benchmark with 20 ms, 0.2% loss and pictures of about 240 KB: 48 to
   50 Mbit/s where the link has 50, and 9.8 where it has 10, within a second of the change. Back at 50 it says 30 after 1 s and 37 after 2,
   because QUIC itself speeds up that slowly.
   The area is copied once, into a buffer of the encoder. VideoToolbox would copy it anyway, for twice the processor time, and might
   read the captured picture after macOS has it back.
3. **Only the newest picture waits,** and it is encoded only while `Flow` has room, as today. So nothing queues up.
4. **On the way:** a new message with sequence number, area, whether it is a complete picture, and the HEVC data. Same lane and numbers as
   updates, so order, confirmation and `Flow` stay as they are, and the daemon passes it on unopened. It needs version 8 of the messages. The
   daemon tells the agent whether the viewer knows video; with a peer that speaks 7, everything stays exact.
5. **No stream for each picture yet.** Leaving out a late one breaks all that follow until the next complete picture, which is as big as an
   ordinary one or bigger and has to be asked for first. Waiting for a lost packet takes about one trip there and back. Measured with 1% loss
   and 100 ms before we decide otherwise.
6. **Viewer:** every picture is decoded, and drawn from the decoder's surface without a copy. If decoding fails, the viewer says so, and the
   host stays with exact pixels for the rest of the session. Sizes are checked before decoding, and the message is fuzzed.
7. **Exact again.** The host marks the area's tiles as unknown at the viewer. An unknown tile never counts as equal and is never the source of
   a scroll. When the video ends, they go out exact, in the usual pieces, and the fingerprints have to match.
8. **No hardware encoder,** as in some virtual machines: exact pixels, as today. There is no H.264.

**Expected** at 50 Mbit/s and 20 ms: compare 1, encode 5, send 167 KB 27, way 10, decode 3, between the processes 1, together **about 47 ms**,
before the display's turn. Sending is the largest part, and a lower rate shortens it.

**The price:** colored text inside a video area is blurred until it stands still, since HEVC as we use it halves the resolution of color.

**Steps,** each with its tests: the connection's speed (built); encoder and decoder in `mac-sys` (built); choosing the area and unknown tiles; message, version 8 and
viewer; the benchmark before and after, and limits in CI for copies, memory and calls.

## Not tested

- **Real apps.** The pictures are drawn with Apple's text drawing, but they are ours. Translucent menus, photos,
  shadows, and apps that scroll by parts of a pixel will compress worse or hide the scroll distance. M1 measures this
  first, on captured screens.
- **Moves in two directions,** such as dragging a window. Found the same way, they could be as cheap as scrolling.
- **Running next to screen capture.** At 120 changes a second, the exact path would take about 8% of a core for typing
  and 23% for scrolling at 1440p. This is calculated, not measured.

## Sources

- Our own test logs.
- Apple's VideoToolbox headers.
- General knowledge: sending moved areas and tiles is described in public protocols such as RFC 6143 (CopyRect).
- Our own code for tiles and finding scrolls. zstd and lz4_flex (MIT) are used as libraries. zstd is
  offered under BSD or GPLv2; we use it under BSD.
