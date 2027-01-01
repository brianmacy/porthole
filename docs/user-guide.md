# Porthole user guide

The [README](../README.md) shows how to install Porthole and set it up. This is the rest: how everything behaves, and what to do when
something does not.

- [Finding and naming Macs](#finding-and-naming-macs)
- [The menu bar icon](#the-menu-bar-icon)
- [Keys and shortcuts](#keys-and-shortcuts)
- [The window](#the-window)
- [Locking](#locking)
- [Copying and pasting](#copying-and-pasting)
- [Dragging files](#dragging-files)
- [Terminal and files over SSH](#terminal-and-files-over-ssh)
- [Restarting](#restarting)
- [Security](#security)
- [Troubleshooting](#troubleshooting)
- [Removing Porthole](#removing-porthole)

## Finding and naming Macs

Porthole asks the Tailscale app on your Mac which of your Macs run Porthole. A Mac is **Ready** if you have connected before, **New** if
not, and **Offline** if Tailscale cannot see it. If somebody else owns it, Porthole says so before your first connection.

The ⋯ menu next to a Mac's name has the rest, and so has a right-click. **Rename…** gives it a name that only you see. Choose **Forget
Its Code…** if you have set it up again and want to compare its new code.

In the window, the sun shines in the porthole of a Mac that is ready. A new one has no sun yet, and one that is offline is closed.
A blue badge means that its window is open.

On the other Mac, the service starts with the Mac, before anybody logs in and without the app. It shows the login page, and follows
the screen when another user logs in.

### Adding a device

Each new device has to be let in once with a code from the other Mac, the first one too:

1. Connect from the new device. Its window says that the other Mac does not know it yet.
2. Check your user name on the other Mac, and click **Get Code**. Terminal opens and asks for your password there. This needs
   **Allow Tailscale SSH** on the other Mac, and a user who is an administrator.
3. Porthole takes the code from there and connects. Then log in.

**Without SSH,** open **Porthole → Settings… → This Mac** on the other Mac, click **Create Code…** beside **New Devices**, and type an
administrator's password. You can do that at that Mac or through another device that is already connected. Then click **Enter a
Code…** on the new device.

The code lets in one device, once, and stops working after 15 minutes. A new code ends the one before. This also makes one:

```bash
ssh -t YOU@HOST /Library/RemoteDesktop/new-code.sh
```

Devices that Porthole 0.1.5 or older let in need a code again from Porthole 0.1.7 on.

## The menu bar icon

Porthole has an icon in the menu bar, a porthole with rivets around its rim and a blue wave and the sun inside, on both Macs.

**On your Mac,** its menu says first how things stand, then lists your Macs. Click one to connect. **Restart** has those that you can
restart. Below are **Open Porthole**, **Settings…**, **Check for Updates…** and **Quit Porthole**. Porthole is in the Dock only while one of its windows is open. Close them all and it waits in the
menu bar. It opens at login, without a window, unless you turn off **Open at Login** in **Porthole → Settings… → General** or in
macOS's **General → Login Items**.

**On the Mac you connect to,** the icon is there for whoever is logged in:

| The icon | Means |
|---|---|
| the porthole with a wave | the service runs, and nobody is connected |
| blue water up to high in the glass, and no sun | somebody is connected. The menu says who, and from which Mac |
| a closed cover, faint | the service does not answer |

**Porthole Settings…** in its menu opens the page **This Mac**. While the Porthole app runs on that Mac, its own icon shows the same
under **This Mac**, if you are an administrator, and the other icon goes away.

**Check for Updates…** opens **Settings → Updates** and asks GitHub at once; the page then says what it found. A dot on the icon
means that an update of Porthole is ready. Its menu then starts with **Update to VERSION…** in place of **Check for Updates…**. See
[Updates](#updates).

## Keys and shortcuts

While the window has the keyboard, every key goes to the other Mac, shortcuts such as Command-Q included. Command-Space and
Command-Tab go there too if you chose **Send Shortcuts**. You can change that later in **Porthole → Settings… → General**. macOS then
wants you to turn on Porthole under **Privacy & Security → Accessibility** on your own Mac.

To get your keyboard back, click outside the window. To end the session, close its window. Do that before you quit Porthole, because
Command-Q in the window goes to the other Mac. **Quit Porthole** in the menu bar icon always quits.

A YubiKey that types its code works like your keyboard: click into the window and touch it.

## The window

The other Mac's screen has the size of your window, and follows when you resize it.

If the title says **through Tailscale’s relay**, your Macs have not found a direct way to each other. Everything works and is just as private,
only slower. It often goes away by itself after some seconds, and in some networks, such as a phone's hotspot, it may stay.

Windows that apps and the Finder open there appear without animations, which only look slow from far away. These are two settings of
your account on that Mac, and they go back when the session ends. What you have set yourself, Porthole leaves alone. The Dock still shows its own animation
when you minimize a window or bring it back.

Porthole does not show the other Mac's wallpaper. A moving one would cost more than everything else together.

Only one window shows a Mac at a time. Whoever connects last gets it. The other window says that the Mac is
in use in another window, and **Use It Here** takes it back. After five connections in a row that broke within seconds, Porthole stops and says that
the connection keeps breaking, so that it does not disturb the other Mac. Click **Try Again** there.

## Locking

Whoever connects sees only the lock screen until they have typed the macOS password. Closing the window locks the other Mac at
once. A lost connection locks it after 30 seconds, so a short interruption or a resized window changes nothing.

## Copying and pasting

Copy on one Mac and paste on the other, in both directions, with the usual shortcuts. It works for **text, pictures, and files and
folders** that you copy in Finder.

- **On your Mac:** copy, click into Porthole's window, and paste there. What you copied before you clicked into the window is
  known to the other Mac as soon as you do.
- **On the other Mac:** copy there, and paste on your own Mac. If Apple's Universal Clipboard is on for both Macs, a paste can
  rarely give nothing, when another app such as a clipboard history looks at the clipboard at the wrong moment. Wait 10 seconds and
  paste again. On macOS 26 this happens more often, as Porthole then needs at least 2 seconds to put its own back.
  If you do not need Universal Clipboard, you can switch it off on the other Mac, in Terminal. Apple's own copying from and to that
  Mac then stops. Whether that changes anything else about Handoff is not checked. It worked at once on macOS 27.2.1:

  ```bash
  defaults write com.apple.coreservices.useractivityd ClipboardSharingEnabled -bool false
  ```

  To switch it on again:

  ```bash
  defaults delete com.apple.coreservices.useractivityd ClipboardSharingEnabled
  ```
- **Passwords from a password manager** go to the other Mac like any text, so you can copy a password from your own password manager
  and paste it into a login field there. A password copied on the other Mac does not come back to yours. Porthole does not ask
  first, but the other Mac can have it only while you work in its window: once you have switched to another window for a few
  seconds, it gets nothing until you come back. After a paste, the password stays on the other Mac's clipboard until something
  else is copied there.
- **Not at the login page or the lock screen.** The other Mac's clipboard is closed until you have logged in, so type the macOS
  password there.
- **Large files take a while.** The app where you paste waits, for at most two minutes, and the title of Porthole's window shows how
  far it is. If it takes longer, the title says when to paste again. Do not close or resize the window until then.
- **Files need room.** Porthole leaves at least 1 GiB of the disk free. If files do not fit on the Mac where you paste them,
  nothing is pasted, and the title says for a few seconds on which Mac there is not enough space. For the other Mac's disk, both
  Macs need a version after 0.1.16.
- Files arrive with their names and dates, but without Finder's tags and comments. macOS treats them like a download, so it checks a
  program before it opens for the first time.
- Nothing goes to the other Mac before somebody pastes it there, only what kind of thing you have copied, and only while you are
  connected. What comes from the other Mac is not passed on to your other Apple devices. The limits are 4 MiB of text, 256 MiB for a
  picture, and 1000 files or folders at a time.
- **To switch it off,** turn off **Share the Clipboard** in **Porthole → Settings… → General**.
- The first time, macOS may ask whether Porthole, or **Porthole Host** on the other Mac, may paste from other apps, or read your
  Desktop, Documents or Downloads folder. Choose **Allow**. Until somebody answers, the paste gives nothing.

## Dragging files

Drag files and folders from Finder into Porthole's window, and drop them on whatever takes files there: a Finder window, a folder, the Dock,
an email. Or drag them out of the window, onto your own Mac. It always copies, and the originals stay.

- **Into the window,** the drop waits until the files have arrived. The title shows how far they are. Until then you can type
  there, but the mouse waits: a click only beeps. Escape stops it.
- **Out of the window,** drag until the mouse is clearly outside, then drop. The app has to take promised files, as Finder, Mail and
  browsers do. Terminal does not.
- It works only after you have logged in, and not if sharing the clipboard is switched off.
- Photos, and attachments in Mail, cannot be dragged out. Save them as files first.
- At most 1000 files and folders at a time.

## Terminal and files over SSH

SSH works from every device on your tailnet whose user is on the list, if **Allow Tailscale SSH** is on. `ssh YOU@HOST` and
`tailscale ssh YOU@HOST` work with the other Mac's Tailscale name, and macOS then asks for your key or password as always. `scp`,
`sftp` and `rsync` work the same way. Nothing listens on a port of the Mac itself.

An idle session stays open, and one whose Mac sleeps or has no network goes on afterwards, if that takes less than 15 minutes. These
end it:

- Your Mac is away for longer than 15 minutes.
- Porthole's service on the other Mac restarts, for an update or because of **Apply Settings**.
- You have more than 8 sessions from one device, or there are more than 20 in all. A new one then takes the place of the one that has
  been silent the longest, but only of one that has not answered for 3 minutes. If there is none, the new one is refused.

For work that has to survive all of that, start it in `screen` on the other Mac.

## Restarting

Choose **Restart…** in the Mac's ⋯ menu, or the Mac under **Restart** in the menu bar, and type your user name on that Mac. Terminal opens, and macOS asks there for
your password. Porthole never sees it. This needs **Allow Tailscale SSH** on the other Mac, and you must be an administrator there.

The same from any device on your tailnet:

```bash
ssh -t YOU@HOST /Library/RemoteDesktop/restart.sh
```

With FileVault on, an ordinary restart waits for the disk password at the Mac's own keyboard, and nobody can reach it then. Both
ways above skip that once. The login page is there again after about a minute.

To keep you from locking yourself out, **Block Ordinary Restarts** turns off Restart, Shut Down and Sleep at the login page, and
Restart and Shut Down in the Apple menu. It exists only while FileVault is on, and anybody at the Mac can still use the power
button. After a power failure, somebody has to unlock the disk at the Mac.

Automatic updates of macOS can stay on. macOS skips the disk password for them by itself and logs the user in again, and the
service starts with the Mac.

## Updates

Porthole asks GitHub for a new release when it starts and once a day, and downloads it in the background. It installs only a
release that Porthole's developer has signed and Apple has notarized, and never an older version than the one you have.

When an update is ready, the Porthole icon in the menu bar has a dot, and its menu and the Porthole menu say **Update to VERSION…**. The
icon in the Dock, while it is there, has a badge, and **Settings → Updates** shows it. Click **Update and Relaunch**: windows to other Macs close, and Porthole opens again as the new version. If
your user may not change the Applications folder, macOS asks for an administrator's password first. Porthole never sees it.

On a Mac that others connect to, **Update and Relaunch** updates the service too, so macOS asks for an administrator's password once.
It never happens by itself there, because it cuts off whoever is connected for a few seconds. On a Mac without a screen, click it
while you are connected: the window connects again by itself. macOS keeps the service's permissions as long as the new version is
signed the same way.

Porthole 0.1.7 forgets devices that Porthole 0.1.5 or older remembered. They need a code from that Mac again, so on a Mac without
a screen, make sure you can get one before it updates: over SSH, or from a device that connected with 0.1.6.

If the app and the service have different versions, **Settings → This Mac** shows **Update Service…**. That happens when you replace
the app by hand, and once more when you update from Porthole 0.1.5 or older.

To check yourself, choose **Check for Updates…** in the Porthole menu, or click **Check Now** under **Settings → Updates**. When
nothing is new, the page says **Porthole is up to date** with the time of the check, such as *Last checked today
at 3:12 PM*, in your Mac's language and time zone. It still says so after Porthole opens again, until a new version of Porthole
checks for the first time.

**Settings → Updates** has two switches:

| Switch | At first | What it does |
|---|---|---|
| **Check for Updates Automatically** | on | Off: Porthole asks GitHub only when you choose **Check for Updates…** in the Porthole menu or the menu bar icon. |
| **Install Updates Automatically** | off | On: a ready update is installed without asking, but only while no window to another Mac is open and no password is needed. A Mac that allows connections always needs one. |

GitHub sees your Mac's address when Porthole asks it, as for any download. Nothing listens for connections.

Management software such as Mosyle can set either switch with a configuration profile for the domain
`io.github.brianmacy.porthole`: `SUEnableAutomaticChecks` and `SUAutomaticallyUpdate`, both Boolean, the same keys as the Tailscale
app's. Settings then shows the switch dimmed, with **Set by your organization**.

Only Porthole from its published releases updates itself. A copy that you built yourself, or one that runs from the disk image,
says so under **Settings → Updates**. Move the app to Applications first.

### Giving the two permissions again

This is worth doing once on each Mac that others connect to and that was set up with Porthole 0.1.16 or older. macOS may then still
let a **Porthole Host** from before 0.1.10 see the screen and type, if another program on that Mac starts such an old copy. Permissions
given after the update are only for 0.1.10 and newer. Everything works without this step too.

1. Update Porthole on that Mac, its service too.
2. Sit at that Mac, or use Apple's Screen Sharing. Without the two permissions Porthole shows nothing and types nothing, so you
   cannot finish this through Porthole. On a Mac without a screen, make sure that you have another way in first.
3. In **System Settings → Privacy & Security → Screen & System Audio Recording**, select **Porthole Host** and remove it with **–**.
   Turning it off and on is not enough.
4. Do the same under **Accessibility**.
5. Turn on **Porthole Host** in both places. If it is not listed, add it with **+**: it is in the folder `/Library/RemoteDesktop`,
   which **Command-Shift-G** opens in that window.
6. Connect from another Mac, to see that the picture and typing work.

## Security

- **Only your tailnet can reach it.** Porthole's node on the other Mac answers only Tailscale users on your list. For everybody
  else the packets are dropped before any cryptography. The firewall can stay shut, and no program of Porthole listens on a port.
- **Porthole may ask your router to open one port.** It leads only to Porthole's encrypted connection, which does not answer
  strangers. For the strictest setup, let macOS's firewall block all incoming connections, or turn off **Ask the Router for a Direct
  Connection** in **Settings → This Mac**.
- **Two locks.** The Tailscale user on the list, and then the macOS password. A device of an allowed user sees only the login page
  or the lock screen. The other Mac remembers it only after somebody has logged in from it. A new one does not even get that far until
  you [let it in](#adding-a-device).
- **The code protects you from impersonators.** The first time, you compare the code of the other Mac. After that Porthole accepts
  only that Mac's key, and a different key stops with a warning. Anybody who controls another device on your tailnet can announce
  itself as a Mac that runs Porthole, so compare the code before you type a password.
- **Encrypted against future quantum computers.** The screen, keyboard and mouse use ML-KEM-768 for keys and ML-DSA-65 for proof of
  who is who. Tailscale's own tunnel and SSH use post-quantum key exchange too. Somebody who records the traffic today cannot read
  it later. What is not post-quantum yet is the proof of identity in Tailscale's device keys, SSH's host key and Apple's code
  signing: an attacker would need a quantum computer *during* the attack. [ADR 0009](adr/0009-post-quantum.md) has the details.
  There is no setting that turns this off.
- **Your administrator's password is never seen.** macOS asks for it, and Porthole never sees it. Every change to the service
  needs it.
- **Updates are checked by macOS's own tools.** A download is used only if it is signed with the Developer ID of Porthole's
  developer and Gatekeeper accepts it as notarized by Apple. With Gatekeeper turned off, Porthole installs no update. The SHA-256
  that GitHub publishes only catches a broken download. From 0.1.7 on, each disk image also has a build attestation:
  `gh attestation verify Porthole-VERSION.dmg --repo brianmacy/porthole` shows that GitHub built it from Porthole's source.
- **The service has few rights.** It runs as a user of its own, which nobody can log in as and which cannot read your files.
- **Tailnet Lock is checked.** If your tailnet uses *Tailnet Lock*, the other Mac accepts only devices that are signed, as the
  Tailscale app does. Sign your devices before they connect.
- **Only your own login counts.** The other Mac checks that what you typed at its login page or lock screen is the password of
  the user who logs in, and then forgets it. If somebody logs in or unlocks at the Mac itself while a device is watching, the
  session ends and the device is not remembered, and your keys and clicks never reach their desktop. So type the password
  straight: if you move in it with the arrow keys or use a shortcut such as Command-A or Option-Delete, Porthole does not know
  what is in the field and does not check it. At the lock screen the window then says so, and you connect again and type it.
  What you type there is wiped from Porthole's memory once it is checked, or 30 s after you pressed Return.
- **Other programs cannot pose as Porthole.** The service talks only to its own agent, which it knows by its signature. So no
  other program on that Mac can show you a false login page, or ask for what you have copied.
- **SSH rules that trust this Mac itself.** SSH on the other Mac sees everybody on your list as coming from `::1`. Do not use that
  address, or `127.0.0.1`, in `Match Address` or `from=`.
- **Gaps.** Somebody who sits at the Mac can use its power button.

## Troubleshooting

| What you see | What to do |
|---|---|
| **No Macs to show** | Porthole finds Macs only while the Tailscale app or Taillight is connected on this Mac. Connect one of them, and the list fills by itself. |
| **Porthole can’t find your Macs** | Often the Tailscale app or Taillight is not running. **Copy Details** has the reason. |
| **Set up your first Mac** | The list is empty. On the other Mac, allow connections in **Porthole → Settings… → This Mac**, and wait a few seconds. Both Macs must be on the same tailnet. |
| A Mac is **Offline** | It is off, asleep, or has no internet. |
| **NAME does not answer** | Check that it is switched on and on Tailscale. Your Tailscale user must be on its list, and your Tailscale app must be 1.106 or newer. |
| **This may not be NAME** | Its code is different from last time. If you set it up again, choose **Forget Its Code…** in its ⋯ menu, and compare the new code. If not, do not connect, and find out who answers there. |
| **Logged in to NAME** | Nothing is wrong: you have logged in at the login page, and the window opens the desktop a moment later. |
| **NAME is in use in another window** | Somebody, maybe you on another Mac, took the screen. Click **Use It Here** to take it back. |
| **Somebody unlocked that Mac without the password from here** | Somebody unlocked it at its own screen, or with Touch ID or a watch, while you were looking at the lock screen. Connect again and log in. |
| **The password was edited with the arrow keys or a shortcut** | Porthole follows only what you type, so it did not check the password and does not count it as a failed attempt. Connect again and type the password straight, with Delete for mistakes. |
| **NAME doesn’t know this Mac yet** | It needs a code once. Click **Get a Code…**, see [adding a device](#adding-a-device). |
| **Somebody else uses that Mac, and new devices have interrupted them too often** | Your device is new there and has ended the session of another one three times. Wait ten minutes, or close the other session. |
| **The connection to NAME keeps breaking** | Check the network of both Macs, then click **Try Again**. |
| You see a black or empty picture, or typing does nothing | **Porthole Host** is not allowed under **Screen & System Audio Recording** and **Accessibility** on the other Mac, see [setting up](../README.md#on-the-mac-you-want-to-reach). |
| **On that Mac, Porthole Host is not allowed under …** | The window closes after a few seconds and tries again. On the other Mac, allow **Porthole Host** under the named pages of **System Settings → Privacy & Security**. A newly signed version needs this once more, such as the first release after a test build: if **Porthole Host** is listed and on already, remove it with **–** and add it again. Without **Accessibility** nothing you type reaches that Mac, not even its password, so this needs its own keyboard and screen, or a KVM. Switch on **Porthole Host**, not **Porthole**, which is the app. |
| **macOS did not lock the screen** | Older versions of the service say this instead when **Porthole Host** is not allowed under **Accessibility**. Do the same as above. |
| Command-Space still opens Spotlight on your Mac | In **Porthole → Settings… → General**, turn on **Send macOS Shortcuts**, and allow Porthole under **Accessibility** on your Mac. The settings say **macOS does not allow this yet** until you do. |
| The settings say **No IPv4 address** | Tailscale has given that Mac no address that Porthole can use. If Tailscale's server says why, another line below shows it. Look at the Mac in Tailscale's admin console. Porthole goes on by itself once the address is there. |
| **Settings → This Mac** shows another red line | Tailscale's server says that something is wrong with that Mac. The line has its words, and **Open Page…** opens the page that it names. |
| The settings say **Status unknown** | Only administrators of that Mac can see it, or the service has another version than the app. Use **Update Service…** if it is there. |
| Pasting a password does nothing | You are at the login page or the lock screen. Type it. Otherwise macOS may be waiting for your answer to its question about pasting. |
| **Porthole could not check for updates**, or **could not be updated** | Check that this Mac is online. **No published releases yet** means that GitHub shows none, which it also says while the repository is private. Porthole tries again the next day, or when you click **Check Now**. |
| Terminal says *Not restarting* | It tells why: you are not connected over SSH, you are not an administrator, or part of the service is missing or off. |
| A restart waits at the disk password | After a power failure, or an ordinary restart with FileVault on, somebody has to type it at the Mac. Use **Restart…** the next time. |

The service writes its logs to `/Library/RemoteDesktop/log` on the other Mac (`rdd.log`, `agent.log`, `ssh.log`). Each line of
`agent.log` begins with the number of the macOS user whose session it comes from, and 0 is the login page. They have sizes
and directions and the names of copied files, never what you type or what is in the things that you copy.

The app on your Mac writes its own log to `~/Library/Logs/Porthole/Porthole.log`, which Console shows too, under **Log Reports**. It
has the names of your Macs and what went wrong, but nothing that you type or copy, not even names of files, and no codes or
addresses. It takes at most 2 MB with the one before it, `Porthole.old.log`.

## Removing Porthole

1. **Turn it off:** on the other Mac, **Porthole → Settings… → This Mac**, turn off **Allow Connections to This Mac**, and click
   **Apply Settings…**. Nothing of the service runs then, and the Mac is not on your tailnet any more. Its keys and settings stay
   for the next time.
2. **Remove everything:** in Terminal on that Mac,
   ```bash
   cd /Applications/Porthole.app/Contents/Resources/host
   sudo ./uninstall.sh
   ```
   This removes the service, its user, its settings, keys and logs. Then remove **Porthole Host** from **Screen & System Audio Recording** and
   **Accessibility** in System Settings, and delete the Mac from the machines of your tailnet in the Tailscale admin page.
3. **Delete the app** from Applications on both Macs. Your own Mac's key and its list of Macs are in
   `~/Library/Application Support/Porthole`. Delete that folder too if you want to forget them, and the log in
   `~/Library/Logs/Porthole`.
