# ADR 0002: Lock on connect without leaking the desktop

- **Status:** accepted (2026-12-13), with the lock time limit raised from 1 s to 2 s. How to lock was decided anew on 2026-12-25
- **Spike:** S8, code in [spikes/s7-login](https://github.com/brianmacy/porthole/tree/f468c856ecd1692e4e0ecada6eabe1af2cf10399/spikes/s7-login) (`lock-test`), removed since
- **Test Mac:** Mac mini M1, macOS 26.6.2, display is a JetKVM

## Decision

1. Lock with `SACLockScreenImmediate`, a private function that is looked up while running. Only if it is missing, or the screen is
   not locked within 2 s, press Control-Command-Q with `CGEventPost`, up to three times. Until 2026-12-25 the shortcut was the only
   way, to need no private API. But whether it works depends on what else macOS takes for held, and locking must not depend on a
   simulated key. The function needs no key. It took 27 and 31 ms, where the shortcut took about 0.8 s. It hides the desktop no
   sooner on the whole display, which doesn't matter: the capture in point 3 is what keeps the desktop from the viewer.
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
- Earlier, the private `SACLockScreenImmediate` locked in 31 ms but leaked for 302 ms on the whole display, as the shortcut does.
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

## In the product

Built on 2026-12-13, and it worked the first time on the mini: locked after 59 ms, and the first picture of the lock screen alone
249 ms after the request.

- The daemon remembers that the user has logged in. It forgets this 30 s after losing the viewer (`lock_after_seconds`), or at
  once when the user closes the window. A resized window or short interruption therefore does not lock.
- The agent locks by itself when the time is up, even if the daemon is gone.
- **It remembers which macOS user that was** (since 2026-12-21). A session starts without the lock screen only if that user is
  the one on the screen, and every session that starts at the login page forgets it: whoever logs in next counts only if the
  password typed here is theirs. Before, it remembered only that somebody had logged in. A device that came back to the login page
  within the 30 s, after a logout or a switch of users, then got the desktop of whoever logged in at the Mac itself.
- **Only the agent's clock counts** (since 2026-12-20). If the screen is locked already when a viewer comes back, the agent starts at
  the lock screen, whatever the daemon remembers.
- **An unlock counts only if the viewer's user typed the password** (since 2026-12-21). While the desktop is hidden, the agent
  turns the viewer's keys into text with the Mac's keyboard layout (`UCKeyTranslate`), up to the last Return, Enter or click. When
  macOS says that the screen is unlocked, the agent checks what was ended in the 30 s before against its user's password with Open
  Directory. At the login page the agent sends each such line to the daemon, which checks the last one against the user who has
  logged in. The text is wiped as soon as it is checked or replaced, and is never logged. Since 2026-12-21 that holds for every copy
  of it in Porthole's own memory: the text of each key, the line, which has room for the longest password from the start so that it
  is never moved, the message to the daemon and what the daemon reads, also when reading it stops halfway because the connection
  broke (since 2026-12-23). Open Directory gets its own copy as an `NSString`, which
  Porthole cannot wipe, and neither can it wipe what macOS keeps of the keys. If the check fails, because somebody
  unlocked or logged in at the Mac itself, with Touch ID, or after another password typed here, the session ends without showing the
  desktop, the device is not remembered, and the next session starts at the lock screen. A failed check counts as a failed password
  attempt in macOS.
- **A password edited in the field is not checked** (since 0.1.7). The agent does not follow the arrow keys, Home, End, Forward
  Delete, Option- or Command-Delete inside the line, or shortcuts with Command or Control such as Command-A or Command-V. Once the
  line has been edited that way, the agent knows only that it does not know what is in the field. At the lock screen it then ends
  the session without checking anything, so it does not count as a failed attempt in macOS, and the viewer says that the password
  was edited and has to be typed without them. At the login page the line is not sent to the daemon, and the next session starts at
  the lock screen. Following those edits was the other choice: it would mean copying how macOS moves in a password field, for
  every layout and shortcut, and a mistake there would count as a failed attempt or worse. Before, the edited line was checked as
  if typed straight, which failed, counted a failed attempt and ended the session without saying why.
- **The typed line is kept no longer than it counts** (since 0.1.7). At the login page the agent forgets each line as soon as it
  has sent it, and the daemon drops the last one 30 s after it came, when it can no longer count, instead of keeping it until the
  session ends. Both copies are wiped when they go.
  Before, an unlock counted if the viewer's user had only pressed Return in the 30 s before, so somebody at the Mac could unlock it
  for them.
- **Another Return after the password doesn't count** (since 0.1.9). An empty line no longer takes the place of what was ended just
  before it, here and at the login page. Before, somebody who pressed Return again while the Mac was still unlocking was told that
  the password did not come from them. An accent that was begun but not finished also no longer changes the next line.
- **Keys carry only what the viewer's user holds** (since 0.1.9). macOS marks some keys by itself: the arrows with Fn and the keypad
  bit, the keypad with that bit, F1 to F20, Home and their like with Fn. The agent now takes those marks from the key's number. Before,
  it took them from macOS's guess for a new event, which also has every modifier that macOS takes for held, so a Fn that macOS
  wrongly took for held stayed in every key after that, and Control-Command-Q did not lock. Before each lock and at the end of each
  session, the agent also releases every modifier that macOS takes for held, and if the Mac still does not lock, the log and the
  viewer name them. It was seen once, on the mini without a keyboard: macOS kept taking the flags of a posted arrow key for held, for
  as long as the agent went on. On a Mac with a keyboard or mouse in use, real input most likely corrects that, so a test has to be
  made on one without. There the state was right again after somebody had used a real keyboard and mouse. Not tested yet: whether
  the agent's release alone also corrects it.
- **Failed locks are tried again more and more slowly** (since 0.1.9): the waits grow from 1 s to 30 s, both when the agent locks by
  itself and when the viewer connects again after the host has said why it shows nothing. The agent never stops trying.
- macOS has to say twice in a row that the screen is unlocked, also before a session starts without the lock screen (since
  2026-12-23). An answer without the usual fields, or with a lock state that is not a number, counts as locked for
  what is shown. What the viewer's user types then reaches nothing: that needs a clear answer. Until 2027-01-01 it reached
  nothing for the rest of the session. Since then it reaches the lock screen again once macOS says clearly that the screen is still
  locked, but not if it says that it was unlocked meanwhile. What was typed until then is lost, so a password may have to be typed
  again.
- **Nothing reaches a desktop that somebody else has unlocked** (since 2026-12-21). While the desktop is hidden, the agent looks
  just before each key, click or move whether the screen is still locked. Once it is not, it drops everything,
  after letting go of whatever the viewer's user still held, even if the screen is locked again. It lets everything through again
  only once the check above has passed and the desktop is shown. Before,
  input kept reaching the Mac until the agent had noticed the unlock and checked the password, so somebody who unlocked at the Mac
  itself got the viewer's keys and clicks on their desktop for a moment. Keys typed between Return and the desktop appearing are
  dropped too: nobody can see where they would go. Since 2026-12-23 nothing reaches the Mac at all once the screen has gone to
  another user, as when somebody logs in at the Mac itself while the viewer's user is at the login page: before, that took up to
  200 ms. While the viewer's user holds a key or button, the agent looks every 50 ms, so that it lets go at once and not only at
  the next input.
- **The agents' log is the daemon's** (since 2026-12-23). The agents of all users send their log to the daemon on a socket of its
  own, after the same check of their signature as for the agent's socket, and the daemon adds each line to `agent.log` with the
  number of the user it comes from. Only the daemon can write the file. Before, the agents added to it themselves, so any user of
  the Mac could add lines that looked like the agent's. The daemon checks the signatures of agents that connect at the same time
  side by side, so that programs connecting again and again do not hold up the real agent.
- **Root's desktop is locked like any other** (since 2026-12-26). macOS lets root log in at the screen if an administrator has turned
  that on. The login page's agent runs as root too, and the agent took every session of root for the login page, which has nothing
  to hide. So whoever connected saw root's desktop without a password. Now launchd says which of the two it is
  (`launchctl managername`): only `Aqua` is a desktop. The daemon still sees only root, so it never remembers that login: each
  connection starts at root's lock screen, and a device is not remembered after it. Not tried on a Mac with root logged in, nor at a
  real login page.
- The lock screen switches the display off after 30 s, and then nothing can be captured. The agent wakes the display and keeps it
  on during a session. It stayed on for 71 s in the first test, where it had gone off after 30 s before.
- Closing the window is told to the host on the connection itself. Until 2026-12-14 that message got lost, so the host
  would have locked only after 30 s. Now it arrives at once. Tried on the mini only from the lock screen so far. Since 2026-12-24 it
  also passes everything that the viewer still has waiting in the daemon, of which nothing is done any more.
- On 2026-12-15, `SACLockScreenImmediate`, called by a signed test app that had no permissions at all, locked the mini in 27 ms.
  A session still needs Accessibility: without it, typing does not reach the password field, so a lock alone lets nobody back in.
  Only somebody at the Mac itself can allow it.
- Known gap: if the connection is lost in the second or two between logging in at the login page and the first picture of the
  desktop, nothing locks that desktop until the next viewer connects or macOS does it.

## Consequences

- Someone who connects sees nothing for about 0.9 s, 1.3 s at worst, while the Mac locks.
- Three earlier runs failed before the first full round. One started while macOS was still fading in the desktop after
  login. The other two could not unlock because of the held keys.

## Not tested

- Another app holding the keyboard, or a full-screen app.
- Whether the loginwindow filter works at the login page with nobody logged in.
- Why locking usually takes about 0.8 s here but took about 0.1 s in the first round and in earlier single tests.

## Sources

- Our own test logs and Apple's ScreenCaptureKit and CoreGraphics headers.
- `CGSSessionScreenIsLocked` and `SACLockScreenImmediate` are undocumented and known from general knowledge. No third-party
  source code was read.
