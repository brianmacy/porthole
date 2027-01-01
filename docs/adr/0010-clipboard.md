# ADR 0010: Copying between the Macs

- **Status:** built on 2026-12-14, text first, then pictures and files. Pictures and files are tested between two programs on one
  Mac. A file pasted from the MacBook to the Mac mini with Finder works. The other direction failed because of Universal Clipboard.
  Decision 7 was corrected for that on 2026-12-25. Since then text copied on the host was pasted on the other Mac each time in a try with
  two real Macs ([#75](https://github.com/brianmacy/porthole/issues/75)). Pictures and files in that direction are not tried again yet
- **Dragging files:** see [ADR 0013](0013-dragging-files.md)
- **Code:** `crates/clipboard`, the same for host and viewer, and `mac-sys::clipboard`

## Decision

1. **Copying sends nothing but what there is:** text, a picture, or how many files. The other side promises that to its own apps, and
   the contents travel when somebody pastes them.
2. **Only while you use it.** The viewer looks at your Mac's clipboard only while its window has the keyboard. Something you copy
   elsewhere stays unknown to the host until you come back to the window. The host gives only the text that is on offer at that
   moment.
3. **Only after you have logged in.** The agent neither reads nor changes the clipboard at the login page or while the screen is
   locked. The message that opens the clipboard exists only in the direction from host to viewer.
4. **Passwords go to the host, never back.** Copying a password from your own password manager and pasting it on the host is one of
   the most common uses. So the viewer shares what a program has marked as private (`org.nspasteboard.ConcealedType` or
   `TransientType`), and the host marks it as `ConcealedType` too, so that clipboard histories there can skip it. Another program on the host cannot ask for it by posing as the agent, see
   [ADR 0011](0011-one-app-for-both-macs.md). Private text that
   is copied on the host cannot be pasted on your Mac. Porthole does not ask before it passes a password on: copying it, going to
   the window and pasting is deliberate enough, and the app that pastes would hang until the answer.
5. **The mark can come late.** macOS shows other programs the text of about 2 in 100 private copies a moment before its mark. The
   viewer then offers the text once more, with the mark. The host offers it at first, but refuses to give it.
6. **Not to your other devices.** What comes from the other Mac is marked for this Mac only, so Apple's Universal Clipboard does not
   pass it on.
7. **Universal Clipboard does not get in the way.** If both Macs belong to the same Apple Account and are near each other, it brings
   what you copied a second time, 1 to 3 s after Porthole, and replaces what Porthole has offered. For files that failed between the
   Mac mini and the MacBook. So for 15 s after an offer Porthole puts its own back, also while you are in another window. What you
   copy yourself always wins. Porthole never offers what Universal Clipboard has brought: it may be the other Mac's own, which would
   then be replaced by a promise of itself. How that works is described below.
8. **The log of `rdd` has the size and the direction, never the contents.** The agent's log also has the name, size and SHA-256 hash
   of each copied file. `shasum -a 256` shows the same hash.
9. **It can be switched off** in Porthole's settings, for all hosts. This works at once, also during a session, and stops what is on
   its way.

### Pictures and files

1. **They never hold up keys or the screen.** They have QUIC streams of their own, which send only when nothing else wants to. The side
   that pastes asks for a part at a time and for more as it uses it, so neither side has to keep more than 1.3 MB in memory or
   believe the other about sizes. How much it asks for follows how fast the data comes and how soon the other side answers: enough
   to keep the connection busy, and about 30 ms more. What already waits in the network is in front of the next key, whatever its
   priority. Until 0.1.10 it was always 1 MiB.
2. **An app that pastes waits for at most 115 s.** macOS gives up after 120 s, and Finder cannot do anything else until then. Larger
   files go on arriving after that, the title of Porthole's window shows how far they are, and then says to paste again, which works
   at once. Porthole itself goes on working while it waits.
3. **Nobody trusts the other side's file names.** The side that pastes unpacks into a new folder that only its user can read. It refuses
   absolute paths, `..`, links that lead out of the copied folder, and anything that would replace a file or write through a link. It
   makes links last, and makes everything through folders that it has opened with `O_NOFOLLOW_ANY`, so that not even a link can be
   made through another link. It refuses more files than were offered, and files that would leave less than 1 GiB of the disk free.
   The title of the window then says on which Mac there is not enough space, since 2027-01-01. For the host's disk that takes a message of
   its own (version 9 of the messages). A viewer or host from before hears only that the transfer was stopped.
4. **Arrived files are marked as coming from another computer** (`com.apple.quarantine`), so macOS checks a program before it runs for the
   first time.
5. **Files keep** their name, contents, time of the last change, whether they are programs, and whether only their
   owner may read them. Links inside a folder stay links.
   Tags, comments, other extended attributes and access lists do not travel.
6. **Text from a word processor or spreadsheet stays text.** These programs add a picture of it, which would be pasted instead.
7. **Pictures travel as PNG.** macOS converts TIFF without loss.
8. **The folder with arrived files** is gone 10 minutes after something else was copied, or when Porthole or the agent starts the next
   time.
9. **A clipboard history that reads every copy** also transfers the files, as if you had pasted them.

### Universal Clipboard

When Universal Clipboard has something from the other Mac, macOS's clipboard service only knows that there is something. When the
first program asks what kinds of contents it has, the service asks the other Mac, for up to 10 s, and until then it answers no
program at all. An app that pastes meanwhile gets nothing, and Porthole cannot put its own back. Until 2026-12-25 Porthole's viewer
probably was that first program itself.

1. **Porthole never asks for the kinds** of something from Universal Clipboard. It asks the service whether the last thing copied on
   this Mac is still the last one, which is answered at once. If it is, whatever is in front of it came from Universal Clipboard.
   What Universal Clipboard has announced also stays valid below something that you copy after it. So both sides look at the
   clipboard's number every 250 ms during the whole session, and remember which one was Universal Clipboard's.
2. **It looks every 10 ms for 15 s after an offer**, because no notification of a change was found, and never on the main thread. That
   has to be faster than you can switch to another app and paste. Its own is back after 10 to 15 ms (median), and after 19 to 24 ms if
   it looks every 25 ms, as until 0.1.9. An app that looked at the clipboard every 100 ms asked first in 35 of 600 tries, and in 60
   of 600 before.
3. **It uses a private function of macOS**, `CFPasteboardGetIsGenerationLocalOnly`, with two more to reach the clipboard without the
   main thread. They are looked up when Porthole starts, with all names in `mac-sys::clipboard::service`. If one is missing, counts
   differently from AppKit or gives answers that we do not know, Porthole's log says which, and Porthole uses the old way:
   it waits 2 s and then asks for the kinds.
4. **When in doubt, your copy wins.** If the function gives an answer that we do not know, Porthole replaces nothing before the kinds
   say that it came from another device.

| macOS | Way |
|---|---|
| 27.3 | the quick one, checked |
| 26.7.3, on GitHub's runner | not the quick one, as this macOS has no `CFPasteboardGetIsGenerationLocalOnly`. The test `two_macs` and Porthole's log say so |

The old way puts Porthole's own back 2.3 s after the announcement, plus what the other Mac takes to answer, up to 10 s. Until then
pasting gives nothing, or what Universal Clipboard has. Something that you copy within 15 s after an offer is offered to the other
Mac 2 s later. The test `two_macs` runs both ways on every macOS, and `universal_clipboard`, with
macOS's own service and a pretended other device, on macOS 27 and later.

## Limits

- What you copy on an iPhone or iPad is not passed on.
- If another app, such as a clipboard history, asks for the kinds of what Universal Clipboard has brought within the 10 to 15 ms
  before Porthole has put its own back, pasting gives nothing until the other Mac has answered or 10 s are over. Porthole cannot
  prevent that. Its log says when the clipboard did not answer for more than 0.5 s.
- If something from Universal Clipboard and a copy of your own both came before Porthole looked, such as before you connected, it
  cannot tell which is newer, and does not offer your copy. Copy it again.
- At most 1000 files and folders at a time, with 200,000 files in them, and pictures of at most 256 MiB.
- Resizing the window or losing the connection stops what is on its way. Pasting again after that needs copying again.
- Shortening a file while it is copied stops the transfer.
- macOS may ask once whether Porthole, or `Porthole Host`, may read the Desktop, Documents or Downloads folder.
- Not at the login page or the lock screen, because the clipboard opens only after the login. A password has to be typed there.
- A pasted password stays on the host's clipboard until something else is copied, even if the password manager clears yours.
- Since 2026-12-24 Porthole wipes text from its own memory on both Macs as soon as it was sent or pasted, also when that stops
  halfway, because it may be a password. It cannot wipe what macOS keeps of it: the clipboard itself and the buffers of its
  sockets. Neither can it wipe quinn's buffers, in which the text lies for a moment while it is encrypted or decrypted.
- At most 4 MiB of text. More cannot be pasted, and the log says so.
- Once the connection has ended, what was copied on the other side can no longer be pasted.
- macOS may ask whether Porthole, or `Porthole Host` on the host, may paste from other apps. Until somebody answers, the paste
  gives nothing after 5 s. Choosing *Allow* in System Settings, under Privacy & Security, ends the questions.

## Checked

| Case | Result |
|---|---|
| A few characters, from pressing paste until the text is there | 1 to 4 ms between two programs on one Mac |
| 4 MiB | about 90 ms |
| Text marked as private, from the viewer to the host | arrives with its mark |
| Text marked as private, from the host to the viewer | does not arrive |
| Text longer than 4 MiB | does not arrive |
| Asking for the text before the login, or for text that is no longer on offer | refused |
| A picture of 5 MB | about 25 to 45 ms |
| One file of 100 MB | about 0.4 s |
| Three items, among them a folder with 300 files and one file of 100 MB | about 0.4 s, all the same as before |
| Pasting the same files again | at once, without a transfer |
| How long macOS lets an app wait for a promised file | 45 s and 90 s work, after 120 s the app gets nothing |
| 21 kinds of hostile file lists, and 3000 randomly damaged ones | refused, or unpacked inside their folder |
| A sender that stops early, sends too much, or says that something is missing | nothing is pasted, and nothing is left behind |
| The viewer leaves while files are on their way | the agent still gets the message to lock the screen |
| A viewer from before pictures and files | hears only of text |
| Universal Clipboard brings something after an offer, and answers late, never or with an error (pretended, with macOS's own service) | Porthole's own is back within 50 ms of the announcement, 0.5 s at most is allowed, and it never asked for the kinds |
| The same after something that you copied yourself, or that has nothing to do with an offer | stays, and Porthole does not ask |
| Another app asks first, and the other device answers after 2 s | Porthole's windows go on, and its own is back after that |
| Looking every 25 ms | about 1.3 % of one core during these 15 s, 0.5 % in Porthole and 0.8 % in macOS's clipboard service |
| A program outside a login session, such as over SSH | an error instead of a crash |
