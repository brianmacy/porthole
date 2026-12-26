# ADR 0013: Dragging files between the Macs

- **Status:** built on 2026-12-14. The transfer is tested between two programs on one Mac. Dragging itself is not yet tested with Finder
  on two Macs
- **Code:** `crates/agent/src/hands.rs`, `mac-sys::drag`, `mac-sys::window`, and the transfer of `crates/clipboard`

## Decision

Files can be dragged from your Mac into any window that the host shows, and from the host's windows to your Mac. Both use the transfer
for pasted files, with the same limits, the same checks of names, and the same logs. See [ADR 0010](0010-clipboard.md).

### Into the host

1. **The host drags them for real.** Porthole's window only passes on what comes over it. The agent puts an invisible window of 16 points
   under the host's mouse, clicks it, and this window begins a drag as any app would. After that the mouse moves as always. So a
   folder opens when you hover over it, and the Dock, the sidebar, Mail and browsers all take files, without Porthole knowing them.
2. **Only names at first.** Apps look at files that hover over them, so they have to exist. The agent makes an empty one for each in
   a new folder that only the user can read. The contents go into these same files, because the app already knows them.
3. **The drop waits for the contents.** The contents travel only once you let go. Until they are there, the agent keeps the host's mouse
   button pressed and the mouse where it is, and the title of Porthole's window shows how far it is. Escape stops it. Otherwise
   Finder would copy empty files. Since 2026-12-26 other keys work meanwhile, and what the user lets go of is let go. Clicks and
   scrolling could only hit the wrong place, so they do nothing, and Porthole beeps for a click. If the screen goes to another user
   before the files are there, nothing is dropped.
4. **Meanwhile nothing hovers.** After 0.3 s the agent puts its invisible window between the mouse and the app until the files are
   there. A folder would otherwise open, and the files would end up in whatever is under the mouse then.
5. **Letting go of nothing is safe.** If you leave the window, stop, or the connection ends, the agent lets go over its own window, which
   takes nothing.
6. **The originals stay.** It is always a copy, never a move.

### Out of the host

1. **The agent sees that files are dragged** because macOS has one clipboard for that, whose number changes. It looks only while you hold
   the left button, and passes on only the names.
2. **Porthole goes on with the drag** when the mouse is more than 24 points outside the contents. It promises the files to macOS, and
   the host lets go over nothing. They travel when an app asks for them, which is after the drop.

## Why not

- **A window with the host's files**, as a small Finder in Porthole: every app on the host already takes a drop.
- **Copying before the drop:** files that only pass over the window would travel as well.
- **Asking Finder for its folder and writing there:** it needs a permission to control Finder, and works only with Finder.

## Limits

- Only while the clipboard is open: after the login, not while the screen is locked, and not if sharing is switched off in the settings.
- Only files and folders. Text and pictures out of a window can be copied instead.
- Out of the host, an app has to take promised files, as Finder, Mail and browsers do. Terminal does not.
- While dropped files travel to the host, its mouse waits, and nothing else can be dropped there.
- What has left the window during a drag out of the host cannot come back into it. Let go and start again.
- Photos and Mail on the host promise files instead of having them. Those cannot be dragged out.
- Both Macs need this version. An older viewer works as before, without dragging.

## Checked

| Case | Result |
|---|---|
| A file of 3 MB and a folder, in both directions | all the same as before |
| The file before and after its contents have arrived | is the same one, also the folder |
| Something else arrives than was announced, or the same twice | refused |
| Names with `/`, `..`, nothing, or more than 255 bytes, and more than 1000 of them | refused |
| Dropping something from an earlier drag, or after the screen was locked | nothing arrives |
| The invisible window is on top after | 17 to 28 ms, and gone after about 10 ms |
