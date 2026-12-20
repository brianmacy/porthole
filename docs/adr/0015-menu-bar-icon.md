# ADR 0015: The menu bar icon

- **Status:** design approved by the owner (2026-12-15), built the same day. Not yet tried on the owner's Macs, see [Tests](#tests)
- **Code:** `mac-sys::status_item`, `mac-sys::login_item`, `mac-sys::app`, `crates/viewer/src/menu_bar.rs`, `crates/agent/src/menu.rs`,
  `Visits` in `crates/daemon/src/viewer.rs`, and the `Start` message of `crates/proto`

## Decision

Porthole gets an icon in the menu bar on both Macs, as the Tailscale app has one.

### The icon

A ship's porthole: a thick, solid rim with eight rivets cut out of it, and a blue wave and a small sun inside, as on the app's own icon. It is
drawn in code. No image file.

Since 2026-12-20 it has a hint of color, from the owner's design system: the rim is black or white, and the water is blue. macOS does
not recolor such an icon, so it is drawn anew for each menu bar it is in, light or dark. With **Increase Contrast** or **Differentiate
Without Color** it is the same shape in one color, which macOS chooses. On a screen that is not Retina it has no rivets, because they blur.
VoiceOver says the state too.

| The icon shows | When |
|---|---|
| the rim, the wave and the sun | as usual |
| blue water up to high in the glass, and no sun | somebody is connected to this Mac |
| a dot at the top right | an update is ready |
| a closed cover, faint | on a host, the agent cannot reach the service |

### On your Mac: the app

- The icon is there whenever the app runs.
- Its menu has, from the top: how things stand; **Update to VERSION…**, only when there is one; your Macs, with a word at the right end
  for each that is not simply ready, and a click connects; **Restart**, a menu of its own; **Open Porthole**; **Settings…**; **Check for Updates…**; **Quit Porthole**.
- **The Dock icon is there only while a window is open.** With all windows closed, Porthole stays in the menu bar only.
- **Open at Login** is a setting, turned on once at the first start that macOS accepts: it refuses an app that runs from the disk
  image or Downloads. If you turn it off, Porthole leaves it off. Started at login,
  Porthole opens without a window. The setting is on the page **General**, which was called **Keyboard & Clipboard** before.

### On the host: the agent

- `rd-agent` already runs in the session of whoever is logged in. It shows the icon there, not at the login page.
- Its menu has the status (**Ready**, or **Not running** when the agent cannot reach the service), who is connected, as their Tailscale
  login and the name of their Mac, and **Porthole Settings…**, which opens the page This Mac.
- It has no **Disconnect**. The owner did not want one.

### A Mac that is both

One icon only. While the app runs, its menu gets a part **This Mac** with the same status and who is connected, and the agent hides
its icon. That part needs an administrator's account, because only administrators may read the service's status file (see
[ADR 0011](0011-one-app-for-both-macs.md#who-may-see-what)). So the agent hides its icon only if this user can read that file;
everyone else keeps it.

## How it works

- **The service tells the agent who connects,** in a new field of the `Start` message that begins each session: the Tailscale login,
  and the Mac's name as Tailscale knows it. If Tailscale has not said within 3 seconds, the connection is refused. The agent is connected and waiting while nobody is, so "Ready" needs no new message. A
  failed connection means "Not running".
- **The service writes the same into `state/status.yaml`** while a session lasts, for the app on a Mac that is both. That file is
  readable only by the service and administrators already.
- **The agent hides its icon while the app runs** and this user can read `status.yaml`. It learns the first from macOS's list of
  running apps. Nothing new listens anywhere.
- **A menu line is chosen by a key,** such as `host:ID`, which it keeps from the moment it was clicked. A menu that changes meanwhile,
  because a Mac went offline, cannot make the click do something else.
- **An update:** when the app has one ready ([ADR 0016](0016-app-updates.md)), the icon has a dot and the menu starts with
  **Update to VERSION…**, which does the same as that line in the Porthole menu. Only the app's own update shows there, because the
  Dock badge may be hidden with the Dock icon. Without one, **Check for Updates…** stands below **Settings…** and does the same as in
  the Porthole menu: it opens Settings → Updates and checks, and that page says what was found. An update of the service still waits
  under **Settings → This Mac**.
- **Open at Login** uses Apple's `SMAppService`, through the crate `objc2-service-management` from the authors of the other `objc2`
  crates (Zlib, Apache 2.0 or MIT). macOS marks an app that it opened at login, so Porthole knows to show no window then.
- **Porthole Settings…** in the host's menu opens the link `porthole://settings/this-mac`, which the app registers. See
  [Security](#security).
- **An agent and a service of different versions:** an older service sends no visitor, and the agent says "somebody". An older agent
  refuses the new `Start`, but `install.sh` replaces both together, and the agent starts again when its program has changed.

## Security

- **The link `porthole://`** can be opened by any program and any web page. So the app does something only for exactly
  `porthole://settings/this-mac`: it opens the settings on the page This Mac, which still asks for an administrator's password before
  any change. Other paths, a query, a fragment, another spelling: all ignored, and not even written to the log. A test checks these.
- **Who is connected** goes only to the agent of whoever is on the screen, through the socket that already exists, and into
  `status.yaml`, which only the service and administrators can read. Nothing new listens anywhere.
- **The visitor's name** comes from Tailscale and is shown as text. In the message it is cut at 512 bytes.

## Not chosen

- **A separate helper on the host** only for the icon: one more program to install, sign and keep up to date.
- **Only the app on the host:** it is often not running there, and is not started at the login of every user.
- **A thin ring with a wave:** the first drawing. At menu bar size it looked nearly the same as Spotlight's magnifying glass. A square
  hatch and a porthole with a hinge and a clamp were drawn too; the hatch looked busy, and the clamp read as a handle again.
- **Two icons on a Mac that is both:** simpler, but two Porthole icons side by side.
- **A file for the agent with who is connected:** every user of the Mac could read it. The message reaches only the agent of whoever
  is on the screen.

## Tests

| What | Result |
|---|---|
| The menus that the app and the agent build from given Macs and states: lines, order, what each does, the icon | pass |
| `Start` with a visitor, an empty one, and one of 600 `é` that arrives cut between characters | pass |
| `status.yaml` with and without a visitor, and one from before visitors | pass |
| The service tells a real agent socket who connects, says so for the status file, and that nobody is any more at the end | pass |
| Tailscale does not answer who connects: the session starts anyway, with "somebody" | pass |
| Only exactly `porthole://settings/this-mac` is heard; 9 other links are not | pass |
| The icon drawn into a picture: the colors for light and dark bars, one color when asked for, the rim with its rivets cut out (none on an ordinary screen), the wave and the sun, the glass filled only while connected, the dot with a gap only with an update, closed faint | pass |
| By hand on the owner's Mac: the icon, the menu, the Dock icon coming and going, Open at login, the link from the host's menu | not yet |
| On the mini: the host's icon and who is connected | not yet |
