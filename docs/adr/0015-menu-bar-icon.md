# ADR 0015: The menu bar icon

- **Status:** design approved by the owner (2026-12-15), not built yet
- **Code:** `mac-sys::status_item`, `mac-sys::login_item`, `crates/viewer/src/menu_bar.rs`, `crates/agent`, and the `Start` message of
  `crates/proto`

## Decision

Porthole gets an icon in the menu bar on both Macs, as the Tailscale app has one.

### The icon

A thick ring with a wave in it, drawn in code as a template image, so macOS makes it black or white like its own icons. No image file.

| The icon shows | When |
|---|---|
| the ring and the wave | as usual |
| the glass filled | somebody is connected to this Mac |
| a dot at the top right | an update is ready |
| a closed cover, faint | on a host, the agent cannot reach the service |

### On your Mac: the app

- The icon is there whenever the app runs.
- Its menu has, from the top: **Update to VERSION…**, only when there is one; your Macs with **Ready**, **New** or **Offline**, and a
  click connects; **Open Porthole**; **Settings…**; **Quit Porthole**.
- **The Dock icon is there only while a window is open.** With all windows closed, Porthole stays in the menu bar only.
- **Open at login** is a setting, turned on once at the first start. If you turn it off, Porthole leaves it off. Started at login,
  Porthole opens without a window.

### On the host: the agent

- `rd-agent` already runs in the session of whoever is logged in. It shows the icon there, not at the login page.
- Its menu has the status (**Ready**, or **Not running** when the agent cannot reach the service), who is connected, as their Tailscale
  login and the name of their Mac, and **Porthole Settings…**, which opens the page This Mac.
- It has no **Disconnect**. The owner did not want one.

### A Mac that is both

One icon only. While the app runs, the agent hides its icon, and the app's menu gets a part **This Mac** with the same status and who is
connected. That part needs an administrator's account, because only administrators may read the service's status file (see
[ADR 0011](0011-one-app-for-both-macs.md#who-may-see-what)).

## How it works

- **The service tells the agent who connects,** in a new field of the `Start` message that begins each session: the Tailscale login,
  and the Mac's name as Tailscale knows it. The agent is connected and waiting while nobody is, so "Ready" needs no new message. A
  failed connection means "Not running".
- **The service writes the same into `state/status.yaml`** while a session lasts, for the app on a Mac that is both. That file is
  readable only by the service and administrators already.
- **The agent hides its icon while the app runs,** which it learns from macOS's list of running apps. Nothing new listens anywhere.
- **The update slot:** the app's menu model has a field for an available update. Whatever checks for updates fills it; this ADR does
  not decide how. Until then the field stays empty and the menu and icon look as without it.
- **Open at login** uses Apple's `SMAppService`, through the crate `objc2-service-management` from the authors of the other `objc2`
  crates. macOS marks an app that it opened at login, so Porthole knows to show no window then.

## Not chosen

- **A separate helper on the host** only for the icon: one more program to install, sign and keep up to date.
- **Only the app on the host:** it is often not running there, and is not started at the login of every user.
- **Two icons on a Mac that is both:** simpler, but two Porthole icons side by side.
- **A file for the agent with who is connected:** every user of the Mac could read it. The message reaches only the agent of whoever
  is on the screen.

## Tests

- The menu that the app and the agent build from given Macs and states: which lines, in which order, and which icon.
- The `Start` message with the new field, through the wire format, and an older agent's or service's message still understood.
- The service passes who connects to a real agent socket, and writes it into its status file, and removes it at the end.
- The icon drawn into a picture: the ring is there, the glass is filled only when somebody is connected, the dot only with an update.
- By hand: the icon, the menu, the Dock icon coming and going, and Open at login, on the owner's Mac.
