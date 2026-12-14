# ADR 0010: Copying text between the Macs

- **Status:** built on 2026-12-14. Tested between two programs on one Mac, not yet between two Macs
- **Code:** `crates/clipboard`, the same for host and viewer, and `mac-sys::clipboard`

## Decision

1. **Copying sends no text.** The other side only learns that there is some, and promises it to its own apps. The text travels when
   somebody pastes it.
2. **Only while you use it.** The viewer looks at your Mac's clipboard only while its window has the keyboard. Something you copy
   elsewhere stays unknown to the host until you come back to the window. The host gives only the text that is on offer at that
   moment.
3. **Only after you have logged in.** The agent neither reads nor changes the clipboard at the login page or while the screen is
   locked. The message that opens the clipboard exists only in the direction from host to viewer.
4. **No passwords from password managers.** What a program marks as private (`org.nspasteboard.ConcealedType` or `TransientType`)
   is not offered.
5. **Not to your other devices.** Text from the other Mac is marked for this Mac only, so Apple's Universal Clipboard does not pass
   it on.
6. **The log of `rdd` has the size and the direction, never the text.**

## Limits

- Text only. Images and files come in M3.
- At most 4 MiB. More cannot be pasted, and the log says so.
- Once the connection has ended, text that was copied on the other side can no longer be pasted.
- macOS may ask whether Porthole, or `RemoteDesktopAgent` on the host, may paste from other apps. Until somebody answers, the paste
  gives nothing after 5 s. Choosing *Allow* in System Settings, under Privacy & Security, ends the questions.

## Checked

| Case | Result |
|---|---|
| A few characters, from pressing paste until the text is there | 1 to 4 ms between two programs on one Mac |
| 4 MiB | about 90 ms |
| Text marked as private, or longer than 4 MiB | does not arrive |
| Asking for the text before the login, or for text that is no longer on offer | refused |
| A program outside a login session, such as over SSH | an error instead of a crash |
