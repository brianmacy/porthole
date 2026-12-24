# ADR 0010: Copying between the Macs

- **Status:** built on 2026-12-14, text first, then pictures and files. Pictures and files are tested between two programs on one
  Mac. A file pasted from the MacBook to the Mac mini with Finder works. The other direction failed because of Universal Clipboard,
  and is not tried again yet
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
   Mac mini and the MacBook. So for 15 s after an offer Porthole puts its own back, also while you are in another window. To do
   that it looks only at the kinds of contents, never at the contents. Porthole never offers what Universal Clipboard has
   brought: it may be the other Mac's own, which would then be replaced by a promise of itself.
8. **The log of `rdd` has the size and the direction, never the contents.** The agent's log also has the name, size and SHA-256 hash
   of each copied file. `shasum -a 256` shows the same hash.
9. **It can be switched off** in Porthole's settings, for all hosts. This works at once, also during a session, and stops what is on
   its way.

### Pictures and files

1. **They never hold up keys or the screen.** They have QUIC streams of their own, which send only when nothing else wants to. The side
   that pastes asks for 1 MiB at a time and for more as it uses it, so neither side has to keep more than that in memory or believe
   the other about sizes.
2. **An app that pastes waits for at most 115 s.** macOS gives up after 120 s, and Finder cannot do anything else until then. Larger
   files go on arriving after that, the title of Porthole's window shows how far they are, and then says to paste again, which works
   at once. Porthole itself goes on working while it waits.
3. **Nobody trusts the other side's file names.** The side that pastes unpacks into a new folder that only its user can read. It refuses
   absolute paths, `..`, links that lead out of the copied folder, and anything that would replace a file or write through a link. It
   makes links last. It refuses more files than were offered, and files that would leave less than 1 GiB of the disk free.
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

## Limits

- What you copy on an iPhone or iPad is not passed on.
- For about 2 s after a copy on the other Mac, Universal Clipboard may have replaced it already and Porthole not yet put it back.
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
| A program outside a login session, such as over SSH | an error instead of a crash |
