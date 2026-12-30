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
   How much 50 ms are is the highest speed of the last 10 s. Until 2026-12-29 a video made that 1.5 to 5 times too high, because bytes that
   were on the way before an update counted for it, and so did answers that came at once after a lost datagram. Now the host counts from the last
   answer before the update was sent, and never more than it sent in that time.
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

### Less work for big changes (2026-12-30)

`cargo bench -p bench --bench update` measures only the host's work, on a MacBook Pro, as the median time of a picture:

| | Before | After |
|---|---|---|
| 5120x2880, a photo in 75 pieces | 205 ms | 81 ms |
| 5120x2880, another window | 15.4 ms | 9.4 ms |
| 2560x1440, a photo in 18 pieces | 24.6 ms | 20.3 ms |
| 2560x1440, another window | 6.4 ms | 3.7 ms |

- **A tile that is known to have changed is not compared any further.** For each piece, everything that was left was compared to its end again, which
  was 127 of the 205 ms.
- **A change of 2 MB or more is compressed in up to four parts on as many cores.** That takes up to 10% more processor time in all, and up to 0.2% more
  bytes for the same pictures. A viewer needs no change for it: zstd reads several frames in a row as one, and the engine of 0.1.12
  ended with the same picture in all cases of the benchmark.
- **Left as it is:** the last copy of the compressed bytes takes 1 ms of the 205, and without it each update would need new memory.

### Real pictures (2026-12-30)

Three pictures that come with macOS, scaled to 2560x1440, and the benchmark's text. The menu of 520x900 pixels and the scrolling are
calculated from them, not captured. The time is the host's work, the last column what the bytes alone take at 50 Mbit/s.

| | Text | A photo (Sonoma) | Two fine gradients (Mac Blue, iMac Orange) |
|---|---|---|---|
| The whole picture | 188 KB | 4.7 MB, 0.75 s | 6.4 and 7.1 MB, 1.0 and 1.1 s |
| A solid menu appears | 60 KB | 120 KB | 142 and 148 KB |
| A menu that lets 30% of a blurred background through | 134 KB, 22 ms | 239 KB, 38 ms | 278 and 354 KB, 45 and 57 ms |
| The menu goes | 17 KB | 619 KB, 99 ms | 0.9 and 1.0 MB, 139 and 168 ms |
| Scrolled by whole pixels | up to 2 KB | 77 to 95 KB | 147 to 176 KB |
| Scrolled by half a pixel more | 249 KB, 40 ms | 5.0 MB, 0.8 s | 5.7 and 7.3 MB, 0.9 and 1.2 s |

- **Pictures compress to a third or a half of their pixels, text to about 1%.** A picture that fills the screen takes a second at 50 Mbit/s, exactly. It
  comes in pieces, and if more changes come meanwhile, a video.
- **Translucent menus cost about twice as much as solid ones,** which is still little.
- **Scrolling by half a pixel hides how far it went,** as every pixel is a mix of two. All of it is sent again then: 40 ms for text, which is fine. The
  next step by whole pixels is found again, even if the picture stays between two pixels.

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

## Video: the design (2026-12-26, built)

**Before,** a video of 1280x720 at 30 Hz over 50 Mbit/s, 20 ms there and back and 0.2% loss, reached its display after 205 ms (p50) and
368 ms (p95), exact and in pieces. **Goal:** under 80 and 150 ms, and keys no slower than before. What came of it is
[below](#what-came-of-it).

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

The video has to say which YCbCr matrix it uses (`YCbCrMatrix`, BT.709). Without it the encoder takes BT.709 and the decoder
BT.601: gray stays right, but pure red (255, 0, 0) comes back as (234, 0, 2). With it, colors come back within 1.

1. **When** (changed 2026-12-28). Exact pixels stay the rule, and what counts is what the viewer shows. Up to 0.1.12 a video began when exact
   pixels would have taken more than the whole connection, and ended below half of it. So a dragged window stayed exact at 13 to 40 pictures a
   second on fast connections, where making and unpacking each picture is what takes long, and on slow ones the video came and went.
   - **It moves:** the rectangle around the largest group of tiles that changed at least 5 times in the last 300 ms, at least 256x256.
   - **It begins** when the viewer has shown complete exact pictures for less than 75% of the changes there, for 150 ms. The viewer confirms
     once for each picture that it presents, and only confirmations of an update with nothing left over count. More than 60 changes a second
     count as 60. Those of the last 50 ms and of the way there and back don't count yet, so distance alone starts no video. Once behind, 90%
     are needed to count as keeping up. The encoder is made on another thread as soon as exact pixels are behind, and they go on until it is there.
   - **It ends** when nothing in it has changed for 250 ms, or nothing large has moved for as long, even if a text cursor blinks there. How well
     exact pixels would do doesn't matter then, so it can't come and go during a drag. Within 3 s after that the next one needs no 150 ms.
   - **It grows** as soon as something moves out of it: the area around both, and a quarter more in the direction of the movement. An encoder has
     one size, so that takes a new one. The old video goes on until it is ready, and what lies outside is exact until then. The first picture
     of the new one is complete, holds everything that the old one had, and is from the newest capture. So there is no gap, and nothing older
     comes back. That picture has no more room than others and may be softer for a moment (not measured).
   - **On a slow connection it takes the whole screen as soon as it grows** (added 2026-12-29), so it begins anew once at most
     during a drag. Until then it did so one to three times in the first 0.6 s at 50 Mbit/s, and each time the exact pixels around it take up
     the connection. Slow means that the video would get less than the limit in point 2 for the whole screen: below 123 Mbit/s for 2560x1600.
     The price: all of the screen may be softer during the drag, not only the window.
   - **It shrinks** after 1 s in which less than a quarter of it was needed. The rest then becomes exact in pieces, from the newest picture.
     On a slow connection what still moves also has to stay in its place, or a small window would make it shrink and grow again and again.
     Below about 200 pixels a second that can still happen.

   The rules are functions of times and areas in `engine`, tested without an encoder. They take 34 µs for each captured picture of 2560x1600 on an
   M1 Max. What they do for a real drag is [below](#a-dragged-window).
2. **Bit rate:** 80% of the connection's speed, which **the viewer measures and says with each confirmation** (built, version 8 of the
   messages): the size of a picture by the time from its first byte to its last, the middle one of the last five. The speed that `Flow`
   measures won't do. It counts the way there and back as time to send, so 30 small pictures a second would get 20% of the connection at a
   delay of 20 ms, and nothing at 27 (calculated). Measured in the benchmark with 20 ms, 0.2% loss and pictures of about 240 KB: 48 to
   50 Mbit/s where the link has 50, and 9.8 where it has 10, within a second of the change. Back at 50 it says 30 after 1 s and 37 after 2,
   because QUIC itself speeds up that slowly.
   **Pictures that waited count together** (added 2026-12-29): when a datagram is lost, its picture is held up, and those behind it are then
   read at once, in as little as 0.1 ms. Three such in five made the connection seem far faster than it is. So whatever comes faster than
   usual right after a picture that was slower counts together with that one, until both together are as fast as usual.
   The area is copied once, into a buffer of the encoder. VideoToolbox would copy it anyway, for twice the processor time, and might
   read the captured picture after macOS has it back.
   **At most 0.4 bits per pixel at 60 pictures a second** (added 2026-12-28), so 98 Mbit/s for 2560x1600, whatever the connection could take.
   More hardly improves the picture: with a dragged window of that size, brightness was 49 dB from the original at 49 Mbit/s, 53 at 98, and
   54 at 393. If macOS refuses a speed, the video keeps the one it has. If the encoder fails, everything is exact for 2 s, then for twice as long
   each time, up to 5 minutes, and then the agent tries again. If it does not answer at all, there is no more video until the agent starts again.
3. **Only the newest picture waits,** and it is encoded only when it may go. One picture is often larger than `Flow`'s window, and waiting
   for its confirmation left out every second one. That window also remembers for 10 s what the connection could do before, so after a
   change from 50 to 10 Mbit/s the video was over a second late. So a video has a limit of its own: the host reckons from the speed that
   the viewer says when each picture has left, and sends the next one right after. Each confirmation corrects that. If one is over 50 ms
   late, the host waits for it.
   The encoder pads its output to keep its speed. After a pause of 59 s that was a picture of 59 MB, and after longer ones it did not
   answer. So it is told of steps of 1/120 to 1/60 s only, and the padding ("filler data", units of kind 38) is not sent.
   Until 2026-12-29 the longest step was 1/24 s. A picture that came late was then larger, took longer to send, and made the next one late too.
   **Not built: making the next picture while the last one still leaves** (tried 2026-12-29). The connection is idle for the 14 ms that a picture
   takes to make. Starting up to 20 ms early gave 57 pictures a second instead of 49 to 50 at 400 Mbit/s and 120 steps, but took 14 to 15 % of a
   processor core more, and p95 was no better. At 50 Mbit/s there was hardly any gain. When the connection fell from 50 to 10 Mbit/s, the delay in
   the next second was 347 ms (p50) instead of 153 (one run each): all that is on the way has to wait then, and one more picture makes it longer.
4. **On the way:** a new message with sequence number, area and the HEVC data. Same lane and numbers as updates, so order, confirmation and
   `Flow` stay as they are, and the daemon passes it on unopened. It needs version 8 of the messages. Only a viewer that knows video says how
   fast pictures arrive, and without that the agent sends none, so with a peer that speaks 7 everything stays exact.
5. **No stream for each picture.** Leaving out a late one breaks all that follow until the next complete picture, which is as big as an
   ordinary one or bigger and has to be asked for first. Waiting for a lost packet takes about one trip there and back. With loss, video
   in one stream still has a better median than exact pixels, see the table below, so it isn't worth it now.
6. **Viewer:** every picture is decoded, and copied once from the decoder's surface into the window's texture. If decoding fails, the viewer
   says so, and the host stays with exact pixels for the rest of the session. The area is checked before
   decoding, and the message is fuzzed.
7. **Exact again.** Video never touches the exact picture that both sides keep, so it can go on serving as the source of a scroll. The host
   leaves the area's tiles out of its updates, and when the video ends it sends all of them exactly, in the usual pieces, whether they have
   changed or not.
8. **No hardware encoder,** as in some virtual machines: exact pixels, as today. There is no H.264.

**Expected** at 50 Mbit/s and 20 ms: compare 1, encode 5, send 167 KB 27, way 10, decode 3, between the processes 1, together **about 47 ms**,
before the display's turn. Sending is the largest part, and a lower rate shortens it.

**The price:** colored text inside a video area is blurred until it stands still, since HEVC as we use it halves the resolution of color.

An encoder that hangs should hold up neither keys nor the pointer, and the lock at the end of a session by 0.2 s at most. That follows from
the code; no test makes a real encoder hang.

### What came of it

The benchmark on an M1 Max, 50 Mbit/s, 20 ms there and back, 0.2% loss, p50 / p95. "Exact" is the same program with video turned off, one
run. Video is the range of four runs:

| | Exact | Video |
|---|---|---|
| Video, its first second | 278 / 510 ms | 97 to 110 / 350 to 468 ms |
| **Video, later** | **250 / 393 ms** | **80 to 84 / 116 to 132 ms** |
| A new mouse pointer during a video | 20 / 37 ms | 24 to 27 / 37 to 39 ms |
| A key, nothing else | 13.2 / 15.0 ms | 13.2 to 13.4 / about 15 ms |

So p95 meets the goal and the median just misses it. The first second is slow, since it starts with exact pieces until the video is there.

A video after its first second, by loss and by the time there and back, one run each, p50 / p99:

| Loss | Time | Exact | Video |
|---|---|---|---|
| 0% | 20 ms | 213 / 414 ms | 73 / 102 ms |
| 0% | 50 ms | 210 / 373 ms | 88 / 114 ms |
| 0% | 100 ms | 258 / 447 ms | 109 / 130 ms |
| 0.1% | 20 ms | 223 / 402 ms | 75 / 130 ms |
| 0.1% | 50 ms | 245 / 481 ms | 96 / 166 ms |
| 0.1% | 100 ms | 310 / 555 ms | 234 / **644** ms |
| 1% | 20 ms | 284 / 555 ms | 84 / 155 ms |
| 1% | 50 ms | 310 / 578 ms | 181 / 533 ms |
| 1% | 100 ms | 600 / 1130 ms | 403 / 989 ms |

The median is better everywhere, so the host has no rule that turns video off when packets are lost. Far away and with loss, a video
still stalls for up to a second, as exact pixels do.

### A dragged window

Measured on 2026-12-29 with `cargo bench -p bench -- drag`: macOS drags a window of 1600x1000 over a detailed background on a virtual display
of 2560x1600, at 1500 pixels a second, with 60 or 120 steps a second, for 10 s each, on an M1 Max.

- **0.1.10** has no video. One run.
- **0.1.12** is as published, with one more line in its log. One run.
- **New rules** has the rules above for when a video begins and ends, which no release has yet. The median of three runs, as for the next two. The order of these three changed.
- **Speed** also counts the speed of the connection as in point 6 of the decisions.
- **Speed + steps** also has the shorter steps of point 3 above.
- **Whole screen** also counts pictures that waited together as one, and takes the whole screen on a slow connection. One run, on 2026-12-30.

| Connection, steps a second | Program | Pictures shown a second | Delay, p50 / p95 / worst | From one picture to the next, p95 | Processor, % of a core |
|---|---|---|---|---|---|
| This Mac, 60 | 0.1.10 | 36 | 40 / 56 / 77 ms | 32 ms | 150 |
| | 0.1.12 | 32 | 42 / 57 / 86 ms | 33 ms | 144 |
| | New rules | 52 | 29 / 47 / 75 ms | 37 ms | 61 |
| | Speed | 51 | 30 / 46 / 65 ms | 35 ms | 61 |
| | Speed + steps | 52 | 29 / 45 / 73 ms | 36 ms | 58 |
| | **Whole screen** | **52** | 28 / 45 / 63 ms | 38 ms | 57 |
| This Mac, 120 | 0.1.10 | 66 | 34 / 42 / 57 ms | 17 ms | 279 |
| | 0.1.12 | 32 | 42 / 56 / 155 ms | 32 ms | 146 |
| | New rules | 55 | 31 / 47 / 75 ms | 28 ms | 63 |
| | Speed | 54 | 30 / 47 / 82 ms | 27 ms | 62 |
| | Speed + steps | 56 | 28 / 45 / 97 ms | 27 ms | 59 |
| | **Whole screen** | **58** | 29 / 44 / 81 ms | 25 ms | 58 |
| 400 Mbit/s, 4 ms, 60 | 0.1.10 | 32 | 70 / 91 / 145 ms | 52 ms | 196 |
| | 0.1.12 | 19 | 66 / 93 / 143 ms | 54 ms | 120 |
| | New rules | 43 | 40 / 61 / 86 ms | 36 ms | 75 |
| | Speed | 43 | 40 / 61 / 88 ms | 37 ms | 74 |
| | Speed + steps | 46 | 36 / 59 / 93 ms | 37 ms | 67 |
| | **Whole screen** | **47** | 36 / 57 / 93 ms | 36 ms | 65 |
| 400 Mbit/s, 4 ms, 120 | 0.1.10 | 50 | 80 / 93 / 113 ms | 22 ms | 319 |
| | 0.1.12 | 42 | 55 / 71 / 123 ms | 30 ms | 232 |
| | New rules | 44 | 41 / 62 / 100 ms | 34 ms | 75 |
| | Speed | 44 | 39 / 61 / 94 ms | 34 ms | 75 |
| | Speed + steps | 49 | 36 / 56 / 94 ms | 30 ms | 69 |
| | **Whole screen** | **49** | 36 / 57 / 102 ms | 31 ms | 69 |
| 50 Mbit/s, 20 ms, 0.2% loss, 60 | 0.1.10 | 1 | 1593 / 3360 / 3710 ms | 3311 ms | 25 |
| | 0.1.12 | 5 | 279 / 713 / 910 ms | 648 ms | 40 |
| | New rules | 17 | 105 / 269 / 469 ms | 103 ms | 41 |
| | Speed | 18 | 100 / 195 / 425 ms | 98 ms | 45 |
| | Speed + steps | 26 | 71 / 178 / 380 ms | 78 ms | 39 |
| | **Whole screen** | **26** | 70 / 180 / 427 ms | 79 ms | 38 |
| 50 Mbit/s, 20 ms, 0.2% loss, 120 | 0.1.10 | 1 | 1162 / 2874 / 3374 ms | 3169 ms | 24 |
| | 0.1.12 | 5 | 351 / 574 / 757 ms | 394 ms | 42 |
| | New rules | 18 | 97 / 224 / 403 ms | 98 ms | 40 |
| | Speed | 17 | 99 / 176 / 265 ms | 103 ms | 40 |
| | Speed + steps | 28 | 66 / 176 / 296 ms | 69 ms | 38 |
| | **Whole screen** | **30** | 62 / 127 / 225 ms | 69 ms | 37 |

- **The goal at 50 Mbit/s is met only with 120 steps, in one run:** at least 30 pictures a second and p95 under 150 ms. With 60 steps we have
  26 and 180 ms.
- After all 72 drags of the table the viewer's picture was the same as the host's, byte for byte.
- **The price:** on this Mac with 120 steps, exact pictures alone show 66 a second and the video 58, for about a fifth of the processor time.
  With shorter steps a picture has less room when they come slower than 60 a second, so it may be softer during the drag (not measured).
- **When it is exact after a drag:** mostly 0.35 to 0.45 s, or 0.6 to 0.85 s at 50 Mbit/s. In the 54 drags of New rules, Speed and Speed + steps the last
  picture came later than 1.5 s in 10: 1 of 18 with New rules, 5 with Speed (two of them after 3.6 and 4.8 s), and 4 with Speed + steps. Most
  took about 1.6 s. The cause is not known, nor whether the difference between the programs is chance.
- **When the connection falls from 50 to 10 Mbit/s** (`-- slower-drag`, the median of three runs), the delay in the next second is
  560 / 860 ms (p50 / p95) with New rules, 493 / 816 with Speed, and 264 / 536 with Speed + steps. In one of the three runs of Speed the viewer
  measured far too high a speed right after the change, so the video was set to its limit of 98 Mbit/s for 4.8 s, and pictures came up to
  4 s late. An earlier run of New rules was set to 98 Mbit/s for 4.6 s in the same way. The viewer of 0.1.12
  counts the speed in the same way.
- **Why, and what was done** (2026-12-29): pictures that waited behind a lost datagram were counted one by one, see "Bit rate" above. Simulated
  over real QUIC with the same change of speed and 0.2% loss, but without screen and encoder, 16 connections each: before, the viewer said
  up to 132 Mbit/s after the change, and now at most 48, which is the speed before it. The latest picture came 1180 ms late, now 694. The middle
  p95 of the 7 s after the change went only from 276 to 231 ms, as the viewer still needs about a second to notice. The simulation
  never showed the 4.8 s of the real drag.
- **The real drag again, on 2026-12-30** (`-- slower-drags`): 10 changes from 50 to 10 Mbit/s, one run each of 0.1.12 as published and Whole
  screen. The middle of the ten p50 and p95 in the next second is 1235 / 1567 ms with 0.1.12 and 136 / 272 ms with Whole screen, and the latest
  picture came 2944 and 553 ms late. After that second it is 960 / 1629 and 66 / 100 ms, with 1.5 and 28 pictures a second. The rate never went
  over 60 Mbit/s after a change with either. The 4.8 s came in 1 of 3 changes before, so ten without it make it likely, not certain, that it is gone.
- **How a drag begins** (`-- drag-begins`): 8 drags of 2.5 s at 50 Mbit/s with 20 ms and 0.2% loss, after a pause. Two runs of each, both shown.
  "Without it" has the new counting, but not the whole screen.

  | Program | First second: pictures, p95 | Then: pictures a second, p95 | Begins anew, per drag |
  |---|---|---|---|
  | 0.1.12 | 3.0 and 3.6, 576 and 736 ms | 4.5 and 4.4, 675 and 737 ms | not logged |
  | Without it | 10.5 and 9.8, 298 and 331 ms | 23.5 and 22.1, 193 and 208 ms | 2 to 3 times |
  | **Whole screen** | 10.8 and 11.4, 281 and 324 ms | 28.6 and 28.8, 143 and 106 ms | once |

  So the whole screen helps after the first second and hardly within it. All pictures at rest were exact. Other work ran on the Mac at times.
- **A new host and an older viewer** (2026-12-30, `-- --drawn slower-drags`): the same 10 changes from 50 to 10 Mbit/s, one run each, with a
  window that the benchmark draws itself. The older viewer has the engine of 0.1.12, which is all that differs.

  | Host and viewer | Next second, middle p50 / p95 | Latest picture in it | After it, middle p50 / p95 |
  |---|---|---|---|
  | Both 0.1.12 | 1250 / 1853 ms | 3155 ms | 1228 / 1824 ms |
  | New host, viewer 0.1.12 | 250 / 409 ms | 1549 ms | 67 / 110 ms |
  | Both new | 111 / 313 ms | 567 ms | 69 / 104 ms |

  With the older viewer the bit rate was at its limit of 98 Mbit/s for 1.8 s once in the ten, as its viewer counts the speed in the old way. That
  was the picture that came 1549 ms late. All pictures at rest were exact.
- **After these measurements** the rule for when the viewer has fallen behind was corrected, as it also made an encoder when changes only came
  more slowly. Compared with `-- --drawn`: in the first second of a drag 9.9 to 10.9 pictures/s arrive (three runs) instead of 11.0 to 12.1 (five
  runs), with a p95 of 308 to 380 ms instead of 320 to 387 ms. Afterwards, and after a drop to 10 Mbit/s, no difference stood out from the noise.
- **Tried and left out:** the host taking an answer for late from when its picture was sent, not from the last answer. Against a viewer that
  says too much, it helped neither in a test (1.5 s late instead of 1.6) nor in the simulation. An older viewer can still say too much for a
  while; the limit of the bit rate holds for it as well.
- **Limits of these figures:** macOS itself delivered 58 to 60 pictures a second at 60 steps, and 90 to 119 at 120. The processor time is that
  of the host and the viewer together, without the encoder's hardware. It is one Mac with drawn windows, and the slower connections are simulated.

## Not tested

- **Captured real apps.** Real pictures are measured [above](#real-pictures-2026-12-30), but not what apps really draw. To be looked at with a released version.
- **Typing and scrolling next to a real capture.** While a window is dragged, capturing and comparing run together and are in the table
  [above](#a-dragged-window). For typing and scrolling at 120 changes a second, 8% and 23% of a core at 1440p are calculated, not measured.

## Sources

- Our own test logs.
- Apple's VideoToolbox headers.
- General knowledge: sending moved areas and tiles is described in public protocols such as RFC 6143 (CopyRect).
- Our own code for tiles and finding scrolls. zstd and lz4_flex (MIT) are used as libraries. zstd is
  offered under BSD or GPLv2; we use it under BSD.
