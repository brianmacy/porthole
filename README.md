<h1><img src="docs/images/porthole.png" alt="Porthole" width="100%"></h1>

Use a Mac that has no screen from the Mac in front of you. You get its login page, its desktop and its terminal, while its firewall
blocks every incoming connection.

Porthole is for people with a [Tailscale](https://tailscale.com) network and a Mac mini in a cupboard. It is free and open source, and
needs macOS 26 on Apple silicon.

**[Install](#install)** &nbsp; **[Set up](#set-up)** &nbsp; **[Use](#use)** &nbsp; **[Fix a problem](#fix-a-problem)** &nbsp;
**[User guide](docs/user-guide.md)**

## How it works

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/how-it-works-dark.svg">
  <img src="docs/images/how-it-works-light.svg" width="560" alt="Your Mac, with Porthole and the Tailscale app, is on your tailnet. The other Mac is behind its firewall, which lets nothing in. Porthole on that Mac connects from the inside out, and brings you its screen and SSH.">
</picture>

To get in, somebody needs **both** a Tailscale login that you have put on the other Mac's list **and** the password of a user of that
Mac. There is no open port and no account with us. If your Macs cannot reach each other directly, Tailscale's relay passes on what it
cannot read.

## Install

You need two Macs with Apple silicon and macOS 26 or newer, a Tailscale account, and an administrator's password for the Mac you
want to reach.

1. On **your Mac**, install the [Tailscale app](https://tailscale.com/download), version 1.106 or newer, and sign in. The other Mac
   does not need it.
2. Download `Porthole-VERSION.dmg` from [Releases](../../releases).
3. On **both Macs**, open it and drag **Porthole** onto **Applications**, as its window shows. It is the same app.

Or, instead of steps 2 and 3, install it with [Homebrew](https://brew.sh) on both Macs:

```sh
brew tap brianmacy/tap
brew trust brianmacy/tap
brew install --cask brianmacy/tap/porthole
```

It is the same notarized build as the release: the tap installs the DMG from [Releases](../../releases), after checking its
attestation. Porthole still updates itself, as below.

## Set up

### On the Mac you want to reach

You need to see its screen once, for about five minutes. Attach a monitor, or use Apple's Screen Sharing.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/this-mac-dark.png">
  <img src="docs/images/this-mac-light.png" width="520" alt="Porthole's settings, page This Mac. Allow Connections to This Mac is on. The status is Ready, and below it are the code of this Mac and a button that creates a code for a new device. Then come the people who can connect, Allow Tailscale SSH, and Ask the Router for a Direct Connection.">
</picture>

1. Open Porthole and click **Let Others Connect to This Mac…**.
2. Turn on **Allow Connections to This Mac**.
3. Under **People Who Can Connect**, type your Tailscale login name, such as `alice@example.com`.
4. Click **Apply Settings…** and type an administrator's password.
5. Click **Open System Settings…** and turn on **Porthole Host** in two places under **Privacy & Security**: **Screen & System Audio
   Recording** and **Accessibility**. Without them you see nothing and cannot type.
6. Back in Porthole, click **Sign In…** and approve this Mac in your browser.
7. Wait for **Ready**. Keep this window open for connecting the first time.

Now close the door behind you: in **System Settings → Network → Firewall → Options**, turn on **Block all incoming connections**. Porthole
goes on working. Once you have connected, you can take the monitor away, and leave FileVault and automatic updates on.

### On your Mac

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/macs-dark.png">
  <img src="docs/images/macs-light.png" width="520" alt="Porthole's window with three Macs: Basement mini is Ready, office-studio is New, and garage-mini is Offline and has a closed porthole.">
</picture>

1. Open Porthole. It finds the other Mac by itself. From now on it opens at login and waits in the menu bar.
2. Connect to it, and compare the code with the one from step 7. If they are the same, click **Codes Match**. You do this only once.
3. The other Mac lets in a new one with a code that works once. If **Allow Tailscale SSH** is on there, click **Get Code**, and type
   your password for that Mac in Terminal. If not, click **Create Code…** there under **Settings → This Mac**, and **Enter a Code…**
   on your Mac.
4. Log in with your password for the other Mac.

Each device that you add later needs a code too. [More about adding a device](docs/user-guide.md#adding-a-device).

## Use

| To | Do this |
|---|---|
| type there | Click into the window. Every key goes to the other Mac, Command-Q included. |
| get your keyboard back | Click outside the window. |
| change the size of its screen | Resize the window. |
| copy text, pictures or files | Copy on one Mac and paste on the other, both ways. |
| move files | Drag them from Finder into the window, onto any folder or app there. Or drag them out of it. |
| enter a password from your password manager | Copy it here and paste it there. Passwords copied *there* never come back. |
| open a terminal | `ssh YOU@HOST`, with the name that Tailscale shows |
| restart it | Choose **Restart…** in its ⋯ menu in Porthole's window, or under **Restart** in the menu bar |
| leave | Close the window. That locks the other Mac at once. |
| connect without the window | Click the porthole in the menu bar, and choose a Mac. |
| see who is connected to a Mac | Look at its menu bar: the porthole's glass fills with water while somebody is. Its menu says who. |

**If FileVault is on, restart it only that way.** After an ordinary restart, the Mac waits for its disk password at its own keyboard,
and nobody can reach it. **Restart…** skips that once. [More about restarts](docs/user-guide.md#restarting).

At the login page, type the password. Pasting works only after you have logged in.

## Fix a problem

| You see | Do this |
|---|---|
| **Set up your first Mac**, and no Mac | Check that the other Mac says **Ready**, and that both are on the same tailnet. |
| **NAME does not answer** | Is it switched on? Is your Tailscale login on its list? Is your Tailscale app 1.106 or newer? |
| a black window, or keys do nothing | Turn on **Porthole Host** in both places of step 5. |
| **This may not be NAME** | Its code has changed. If you have set it up again, choose **Forget Its Code…** in its ⋯ menu and compare the new one. If not, do not connect. |
| that you cannot paste | Log in first. Then look whether macOS is asking for permission, on either Mac. |

The [user guide](docs/user-guide.md#troubleshooting) has the rest.

## Update or remove

**Update:** Porthole looks for new releases by itself once a day. When one is ready, its Dock icon has a badge and the Porthole
menu says **Update to VERSION…**. Update the other Mac first: there, click it and give an administrator's password. That updates
the app and the service, and cuts you off for a few seconds if you are connected. Then update yours. **Settings → Updates** can also install updates
by themselves, and turn the checks off. The [user guide](docs/user-guide.md#updates) has the details.

**Remove:** on the other Mac, turn off **Allow Connections to This Mac** and apply it. The
[user guide](docs/user-guide.md#removing-porthole) says how to delete everything.

## What it cannot do yet

There is no sound, and only one screen. Videos run a little behind and are slightly blurred. Only one person can see
a Mac at a time. Windows on the other Mac open without animations, but the Dock still shows its own when you minimize one.

## Security

Everything is encrypted with methods that are also meant to withstand future quantum computers. What Porthole protects against, and
what not, is in the [user guide](docs/user-guide.md#security). To report a weakness, see [SECURITY.md](SECURITY.md).

## Build it yourself

See [docs/development.md](docs/development.md), and [docs/adr](docs/adr) for the reasons behind the design. The license is
[Apache 2.0](LICENSE).
