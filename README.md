# Porthole

Porthole lets you see and use one Mac from another Mac, over your own [Tailscale](https://tailscale.com) network. It is made for a Mac
without a screen, such as a Mac mini in a cupboard, and for keeping that Mac closed: its firewall can block **all** incoming
connections, and you still get to its login page, its desktop and its terminal.

It is free, open source ([Apache 2.0](LICENSE)), and written in Rust for macOS 26 or newer on Apple silicon.

**Status:** an early version, already used every day. There is no download yet, because the first public version is not out.
You can log in at the login page, see and use the screen, and copy and paste text, pictures and files. See [what is not built](#what-is-not-built).

## What it is, and who it is for

Porthole is for you if you have a Tailscale network and a Mac that you want to reach from another Mac, for example one that runs
at home or in an office without a monitor.

- **Closed from the outside.** The other Mac needs no open port. Porthole has a Tailscale node of its own, which calls out to your
  network, and macOS's firewall can stay on *Block all incoming connections*.
- **Two locks.** To get in, you need to be a Tailscale user that the other Mac allows, and you need the macOS password. Neither is enough
  alone.
- **It works at the login page.** The service starts with the Mac, so after a restart you can log in without being at it.
- **A terminal and restarts too.** SSH goes through the same connection, and so does a restart that does not wait for the disk
  password.
- **Encrypted so that a future quantum computer cannot read it,** as far as today's technology allows. See [Security](#security-in-plain-words).

<p align="center"><img src="docs/images/how-it-fits-together.svg" alt="Diagram: your Mac runs Porthole and the Tailscale app. They reach Porthole's own Tailscale node on the other Mac through your private Tailscale network. The other Mac's firewall blocks all incoming connections, and the node's own connection out is the only way in. The node serves the screen to Porthole Host, and SSH to macOS's own sshd." width="480"></p>

## What you need

- **Two Macs** with Apple silicon and macOS 26 or newer: the one you sit at, and the one you want to reach.
- **A Tailscale account.** Both Macs will be on your tailnet. The Mac you sit at needs the
  [Tailscale app](https://tailscale.com/download), version **1.106 or newer**, because the other Mac refuses connections without
  post-quantum encryption. The other Mac does not need the Tailscale app. Porthole brings its own.
- **An administrator** on the other Mac. Changing its settings asks for an administrator's password.
- Nothing else. The other Mac needs no monitor and no dummy plug.

## Installing

1. Download `Porthole-VERSION.dmg` from the [Releases](../../releases) page. Its SHA-256 is next to it, if you want to check it:
   `shasum -a 256 Porthole-VERSION.dmg`.
2. Open it and drag **Porthole** onto **Applications**. Do this on **both** Macs: it is the same app. Do not run it from the disk
   image. Copy it first.
3. Open Porthole. It is signed by its maker and checked by Apple, so macOS lets it start without a warning.

## Setting up the Mac you want to connect to

<p align="center"><img src="docs/images/setting-up.svg" alt="Diagram of seven steps, each marked with the Mac where it happens. Your Mac: install Tailscale. Both Macs: install Porthole. The other Mac: allow connections, join your tailnet, allow Porthole Host in System Settings. Your Mac: connect. Recommended on the other Mac: block all incoming connections in the firewall." width="480"></p>

Do this on the other Mac, the one without a screen. If it has no screen yet, attach one for these minutes, or use Apple's Screen
Sharing from your own Mac. After this you do not need either again.

1. Open Porthole and choose **Porthole → Settings…**, then **This Mac**. (If the window says **Set up your first Mac**, its button
   **Let Others Connect to This Mac…** opens the same place.)
2. Turn on **Allow connections to this Mac**.
3. Under **People who can connect**, type the Tailscale login names of the people who may connect, such as `alice@example.com`,
   separated by commas. They also need the password of a user of this Mac.
4. Two more switches may be there. **Allow Tailscale SSH** lets the same people open a terminal. **Block ordinary restarts** appears only
   when FileVault is on, and is explained [below](#restarting-the-other-mac-over-ssh). Both are on at first on a Mac with FileVault.
5. Click **Apply Settings…**. macOS asks for the password of an administrator. Porthole never sees it.
6. Porthole then says **One more step**. Click **Open System Settings…** and allow **Porthole Host** under **Privacy & Security →
   Screen & System Audio Recording**, and under **Accessibility**. Until you do, nobody sees a picture or can type or click.
7. If the settings say **Not signed in to Tailscale yet**, click **Sign In…** and approve the Mac in your browser. The Mac joins your
   tailnet under its own name with `-porthole` added. When the settings say **Ready**, they show this Mac's **code**. You need it
   for your first connection.

The service now starts with the Mac, without the app and before anybody logs in. It shows the login page, and follows the screen
when another user logs in.

**Recommended:** in System Settings, turn on the firewall and choose its option **Block all incoming connections**. Porthole works the
same. Leave FileVault and automatic macOS updates on, too. Porthole is made for a Mac that has them.

## Connecting

<p align="center"><img src="docs/images/connecting.svg" alt="Diagram: you click the other Mac. Lock 1: the other Mac answers only Tailscale users on its list. The first time you compare a code. You see the login page. Lock 2: you type the macOS password. Then you have the desktop." width="480"></p>

1. On your own Mac, open Porthole. It asks the Tailscale app which of your Macs run Porthole, and lists them. A Mac is **Ready** if
   you have connected before, **New** if not, and **Offline** if Tailscale cannot see it. If the list is empty, it says **Set up your
   first Mac**.
2. Click the Mac. The first time, Porthole asks whether to send **Command-Space and Command-Tab** to the other Mac, see
   [Keys and shortcuts](#keys-and-shortcuts).
3. The first time, Porthole also shows a code under **Is this NAME?** The other Mac shows the same code in **Porthole → Settings… →
   This Mac**. If they match, click **Codes Match**. This proves that you are talking to your Mac and not to another device that only
   says so.
4. A window opens with the other Mac's **login page** or **lock screen**. Type the Mac's macOS password in it. You will then see
   its desktop. Both Macs remember each other now, so you will not compare codes again.

The pencil next to a Mac's name lets you give it a name that only you see. Right-click a Mac and choose **Forget Its Code** if you
have set it up again and want to compare its new code.

## Everyday use

### Keys and shortcuts

While the window has the keyboard, every key goes to the other Mac, shortcuts such as Command-Q included. Command-Space and
Command-Tab go there too if you chose **Send Them**. You can change that later in **Porthole → Settings… → Keyboard & Clipboard**. macOS then
wants you to turn on Porthole under **Privacy & Security → Accessibility** on your own Mac.

To get your keyboard back, click outside the window. To end the session, close its window. Do that before you quit Porthole, because
Command-Q in the window goes to the other Mac.

A YubiKey that types its code works like your keyboard: click into the window and touch it.

### The window

The other Mac's screen has the size of your window, and follows when you resize it. Windows there open without animations, which
only look slow from far away. That is a setting of your account on that Mac, and it goes back when the session ends. If you set it
yourself, Porthole leaves it alone. Porthole does not show the other Mac's wallpaper. A moving one would cost more than everything
else together.

Only one window shows a Mac at a time. Whoever connects last gets it. The other window says **Another Porthole has connected, maybe
on another Mac. Click here to take over.** After five connections in a row that broke within seconds, Porthole stops and says that
the connection keeps breaking, so that it does not disturb the other Mac. Click the window to try again.

### Locking

Whoever connects sees only the lock screen until they have typed the macOS password. Closing the window locks the other Mac at
once. A lost connection locks it after 30 seconds, so a short interruption or a resized window changes nothing.

### Copying and pasting

Copy on one Mac and paste on the other, in both directions, with the usual shortcuts. It works for **text, pictures, and files and
folders** that you copy in Finder.

- **On your Mac:** copy, click into Porthole's window, and paste there. What you copied before you clicked into the window is
  known to the other Mac as soon as you do.
- **On the other Mac:** copy there, and paste on your own Mac.
- **Passwords from a password manager** go to the other Mac like any text, so you can copy a password from your own password manager
  and paste it into a login field there. A password copied on the other Mac does not come back to yours. Porthole does not ask
  first. After a paste, the password stays on the other Mac's clipboard until something else is copied there.
- **Not at the login page or the lock screen.** The other Mac's clipboard is closed until you have logged in, so type the macOS
  password there.
- **Large files take a while.** The app where you paste waits, for at most two minutes, and the title of Porthole's window shows how
  far it is. If it takes longer, the title says when to paste again. Do not close or resize the window until then.
- Files arrive with their names and dates, but without Finder's tags and comments. macOS treats them like a download, so it checks a
  program before it opens for the first time.
- Nothing goes to the other Mac before somebody pastes it there, only what kind of thing you have copied, and only while you are
  connected. What comes from the other Mac is not passed on to your other Apple devices. The limits are 4 MiB of text, 256 MiB for a
  picture, and 1000 files or folders at a time.
- **To switch it off,** turn off **Share the clipboard with the remote Mac** in **Porthole → Settings… → Keyboard & Clipboard**.
- The first time, macOS may ask whether Porthole, or **Porthole Host** on the other Mac, may paste from other apps, or
  read your Desktop, Documents or Downloads folder. Choose **Allow**.
  Until somebody answers, the paste gives nothing.

### Restarting the other Mac over SSH

SSH works from every device on your tailnet whose user is on the list, if **Allow Tailscale SSH** is on. `ssh YOU@HOST` and
`tailscale ssh YOU@HOST` work with the other Mac's Tailscale name, and macOS then asks for your key or password as always. `scp`,
`sftp` and `rsync` work the same way. Nothing listens on a port of the Mac itself.

**To restart the other Mac from anywhere on your tailnet:**

```bash
ssh -t YOU@HOST /Library/RemoteDesktop/restart.sh
```

With FileVault on, an ordinary restart waits for the disk password at the Mac's own keyboard, and nobody can reach it then. This
command skips that once. It asks for your password, and the login page is there again after about a minute.

To keep you from locking yourself out, **Block ordinary restarts** turns off Restart, Shut Down and Sleep at the login page, and
Restart and Shut Down in the Apple menu. It exists only while FileVault is on, and anybody at the Mac can still use the power
button. After a power failure, somebody has to unlock the disk at the Mac.

Automatic updates of macOS can stay on. macOS skips the disk password for them by itself and logs the user in again, and the
service starts with the Mac.

### Updating

Open the new Porthole on the other Mac. Under **Porthole → Settings… → This Mac**, **The service has a different version** appears.
Click **Update Service…**. Your settings stay, and whoever is connected is cut off for a few seconds. Updating the app on your own
Mac needs nothing more.

## Security in plain words

- **Only your tailnet can reach it.** Porthole's node on the other Mac answers only Tailscale users on your list. For everybody
  else the packets are dropped before any cryptography. The firewall can stay shut, and no program of Porthole listens on a port.
- **Two locks.** The Tailscale user on the list, and then the macOS password. A device of an allowed user sees only the login page
  or the lock screen. The other Mac remembers it only after somebody has logged in from it.
- **The code protects you from impersonators.** The first time, you compare the code of the other Mac. After that Porthole accepts
  only that Mac's key, and a different key stops with a warning. Anybody who controls another device on your tailnet can announce
  itself as a Mac that runs Porthole, so compare the code before you type a password.
- **Encrypted against future quantum computers.** The screen, keyboard and mouse use ML-KEM-768 for keys and ML-DSA-65 for proof of
  who is who. Tailscale's own tunnel and SSH use post-quantum key exchange too. Somebody who records the traffic today cannot read
  it later. What is not post-quantum yet is the proof of identity in Tailscale's device keys, SSH's host key and Apple's code
  signing: an attacker would need a quantum computer *during* the attack. [ADR 0009](docs/adr/0009-post-quantum.md) has the details.
  There is no setting that turns this off.
- **Your administrator's password is never seen.** macOS asks for it, and Porthole never sees it. Every change to the service
  needs it.
- **What it does not check.** If your tailnet uses *Tailnet Lock*, the other Mac does not check it, and accepts devices that nobody
  has signed. The login page is still protected by the password.
- **Gaps.** If somebody logs in at the Mac itself while a new device is watching its login page, that device sees the desktop and is
  remembered. Somebody who sits at the Mac can use its power button.

## Troubleshooting

| What you see | What to do |
|---|---|
| **Tailscale isn't connected** | Install the Tailscale app on your Mac and sign in. **Open Tailscale** starts it. |
| **Tailscale has a problem** | The message under it says what. Often the app is not signed in or is not running. |
| **Set up your first Mac** | The list is empty. On the other Mac, allow connections in **Porthole → Settings… → This Mac**, and wait a few seconds. Both Macs must be on the same tailnet. |
| A Mac is **Offline** | It is off, asleep, or has no internet. |
| **NAME doesn't answer** | Check that it is switched on and on Tailscale. Your Tailscale user must be on its list, and your Tailscale app must be 1.106 or newer. |
| **This may not be NAME** | Its code is different from last time. If you set it up again, right-click it, choose **Forget Its Code**, and compare the new code. If not, do not connect, and find out who answers there. |
| **Another Porthole has connected** | Somebody, maybe you on another Mac, took the screen. Click the window to take it back. |
| **The connection to NAME keeps breaking** | Check the network of both Macs, then click the window to try again. |
| You see a black or empty picture, or typing does nothing | **Porthole Host** is not allowed under **Screen & System Audio Recording** and **Accessibility** on the other Mac, see [setting up](#setting-up-the-mac-you-want-to-connect-to). |
| Command-Space still opens Spotlight on your Mac | In **Porthole → Settings… → Keyboard & Clipboard**, turn the switch on, and allow Porthole under **Accessibility** on your Mac. The settings say **macOS does not allow this yet** until you do. |
| The settings say **Status unknown** | Another user of that Mac may have set it up, or the service has another version than the app. Use **Update Service…** if it is there. |
| Pasting a password does nothing | You are at the login page or the lock screen. Type it. Otherwise macOS may be waiting for your answer to its question about pasting. |
| `restart.sh` says *Not restarting* | It tells why: you are not connected over SSH, you are not an administrator, or part of the service is missing or off. |
| A restart waits at the disk password | After a power failure, or an ordinary restart with FileVault on, somebody has to type it at the Mac. Use `restart.sh` the next time. |

The service writes its logs to `/Library/RemoteDesktop/log` on the other Mac (`rdd.log`, `agent.log`, `ssh.log`). They have sizes
and directions and the names of copied files, never what you type or what is in the things that you copy.

## What is not built

- **Video.** Pictures that change a lot, such as videos and dragging windows, work but stutter.
- **Sound.** It stays on the other Mac.
- **More than one screen.** You see one screen, in the size of your window.
- **Dragging files** between the Macs. Copy and paste them instead.
- **Other systems.** Only Macs, only macOS 26 or newer, only Apple silicon.

Where the project is going: [M1 plan](docs/m1-plan.md).

## Uninstalling

1. **Turn it off:** on the other Mac, **Porthole → Settings… → This Mac**, turn off **Allow connections to this Mac**, and click
   **Apply Settings…**. Nothing of the service runs then, and the Mac is not on your tailnet any more. Its keys and settings stay
   for the next time.
2. **Remove everything:** in Terminal on that Mac,
   ```bash
   cd /Applications/Porthole.app/Contents/Resources/host
   sudo ./uninstall.sh
   ```
   This removes the service, its settings, keys and logs. Then remove **Porthole Host** from **Screen & System Audio Recording** and
   **Accessibility** in System Settings, and delete the Mac from the machines of your tailnet in the Tailscale admin page.
3. **Delete the app** from Applications on both Macs. Your own Mac's key and its list of Macs are in
   `~/Library/Application Support/Porthole`. Delete that folder too if you want to forget them.

## For developers

Building, testing, the design and releasing are in [docs/development.md](docs/development.md). The reasons behind the design are
in [docs/adr](docs/adr).

## License

[Apache 2.0](LICENSE). tailscale-rs has its own license.
