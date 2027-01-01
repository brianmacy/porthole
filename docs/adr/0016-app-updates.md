# ADR 0016: The app updates itself

- **Status:** approved by the owner (2026-12-15), built. 0.1.2 updated itself to 0.1.3 the same day, see the end
- **Code:** `crates/viewer/src/updates/`, `crates/viewer/src/admin.rs` (shared with *Update Service…*), `mac-sys::app` (Dock
  badge, menu item), `mac-sys::preferences` (MDM), `updates` in `config/viewer.yaml`

## Decision

Porthole looks for a newer release on GitHub, downloads it, checks it, and replaces itself. It behaves like the Tailscale app for
Macs, which does the same with Sparkle, but it is our own code, built on Apple's tools.

### Checking

- **On by default, and it can be turned off** in Settings → Updates (*Check for updates automatically*).
- It asks GitHub for the latest release of `brianmacy/porthole` when the app starts, if the last check is more than a day ago,
  and once a day while it runs. *Check for Updates…* in the Porthole menu checks at once, also when checking is off.
- GitHub's "latest release" is never a draft or a pre-release. Its tag must be `v` and a version like `1.2.3`, and the version
  must be newer than the running app's. Porthole never goes back to an older version.
- **No token.** While the repository is private, GitHub answers "not found". The automatic check stays quiet about it, and
  *Check for Updates…* says that there are no published releases yet. It works once the repository is public.
- The address, the team, the day between checks and the largest download are in `viewer.yaml`.

### What has to be true of a download

It goes into `~/Library/Caches/Porthole/Updates`, which only the user can open, and is used only if all of these hold:

1. The disk image is `Porthole-VERSION.dmg`, at the release's own address, no larger than the limit, and its SHA-256 is the one that
   GitHub computed when it was uploaded (the `digest` of the file in GitHub's answer). That only catches a broken download: whoever
   could change the image could change GitHub's answer too.
2. The disk image is signed with a **Developer ID Application certificate of team `YRJ3RU94RD`** (`codesign --verify --strict`
   with that requirement), and **Gatekeeper accepts it as notarized** (`spctl --assess`, which has to say *Notarized Developer
   ID*; a Mac with Gatekeeper turned off says something else, and then no update is installed).
3. The app in it, opened read-only and copied out, passes the same two checks for an app, with Porthole's bundle identifier,
   and every program inside it is signed the same way (`--deep`).
4. Its version is the release's version.

The running app has to pass the same requirement too. A copy built on this Mac is not signed by the Developer ID, so it never
updates itself, and Settings says why.

### Showing it

An update that is ready shows in three places, all from one state in the app (nothing, checking, up to date or no
releases with the time of the check, downloading, ready with its version, failed with why), so that the menu bar icon of [ADR 0014](0014-menu-bar-icon.md) can show it as well:

- a badge on the Porthole icon in the Dock,
- **Update to VERSION…** in the Porthole menu, in place of *Check for Updates…*,
- a row at the top of Settings → Updates, with **Update and Relaunch…**.

The Dock badge also shows while the service has another version than the app (below).

When a check finds nothing new, the row says *Porthole is up to date* (or *No published releases yet*) with the time of the check,
*Last checked today at 3:12 PM*, formatted by `NSDateFormatter` in the user's locale and time zone, so that people can see that
checks happen. It adds *Automatic checking is off* when that switch is off. The result outlasts the app: the file `checked` in the
downloads folder, whose time says when the last check ended or began, holds what that check found as YAML (`running`, the version
that checked, and `newest`: `running` or `none`). It is emptied when a check begins, so a check that fails, is cut short or finds a
newer version leaves nothing to show. At start the app shows the kept result only if `running` is the version that runs now: an
updated app has not checked yet. A ready download still comes first.

### Installing

- **The user clicks,** unless *Install updates automatically* is on, which it is not by default. If windows to other Macs are
  open, Porthole asks first, because they close.
- **If the user may write to the folder of the app** (an administrator, with the app in `/Applications`), Porthole copies the new
  app next to the old one, checks the copy again, and swaps the two in one step (`renamex_np` with `RENAME_SWAP`). The old one
  is removed.
- **If not**, macOS asks for an administrator's password, as for *Update Service…* ([ADR 0011](0011-one-app-for-both-macs.md#how-a-change-is-made)).
  The command that runs as root copies the new app into a folder that only root can write, checks it there, and moves it into
  place. Porthole never sees the password.
- Then Porthole starts the new app once it has ended itself, and ends.
- **Automatically** means: only while no window to another Mac is open, and only if no password is needed. Otherwise the update
  waits for the user's click.
- An app that runs from the disk image or from a folder macOS moved it to (`AppTranslocation`) is not replaced. Settings asks the
  user to move Porthole to Applications first.

### The service

The service runs from its own copy in `/Library/RemoteDesktop`, so replacing the app alone does not touch it. On a Mac whose
service is on, **Update and Relaunch updates both, with one password**: first the service, from the checked download, then the app.
If the user does not give the password, or the service can't be updated, the app stays as it is too. The service keeps its
settings. **It never happens by itself:** it needs an administrator's password, and it cuts off whoever is connected for a few
seconds (a viewer connects again by itself). So such a Mac does not install updates automatically. On a Mac without a screen, the
owner clicks it while connected, and is back after a few seconds.

Until 0.1.5 these were two steps, and the second was easy to miss. Settings → This Mac still offers *Update Service…* when the two
versions differ, as after replacing the app by hand, or after the update from 0.1.5 or older, which the old app makes.

### Settings and MDM

| Switch in Settings → Updates | Default | MDM key (Boolean) |
|---|---|---|
| Check for updates automatically | on | `SUEnableAutomaticChecks` |
| Install updates automatically | off | `SUAutomaticallyUpdate` |

The user's choices are in `settings.yaml` with the others. A profile from management software such as Mosyle can force either
one, in the domain `io.github.brianmacy.porthole`, with the same keys that Sparkle and the Tailscale app use, so that
administrators know them. A forced switch is shown dimmed, with a note. These two keys are the only settings that do not come
from YAML, because management software can only send macOS preferences.

## Why

- **Our own code, not Sparkle.** Sparkle would need a signing key of its own, which is one more secret for the owner to keep and
  give the release workflow, a feed file published with each release, an Objective-C framework signed into the app, and glue in
  `mac-sys`. It also shows windows that do not look like the rest of Porthole. The checks that matter, the Developer ID and
  Apple's notarization, are Apple's in both cases. Our code reads the release that the workflow already makes.
- **Apple's tools, not new crates.** `curl`, `codesign`, `spctl`, `hdiutil` and `ditto` come with macOS and are what macOS
  itself trusts. *Update Service…* already works this way. Only three small things are new in `mac-sys`: the Dock badge, the
  menu item and reading forced preferences.
- **Install by click by default.** The owner wants to see that an update is there and decide when it happens. An update that
  needs a password can never happen by itself anyway.
- **The service needs a click.** It cuts off whoever is connected, which on a Mac without a screen is the person updating it.
- **Nothing listens.** Checking and downloading are outgoing HTTPS connections. GitHub sees the Mac's address and that it runs
  Porthole, as for any download.

## Not chosen

- **Sparkle**, for the reasons above.
- **Trusting the SHA-256 alone.** It comes from the same place as the image.
- **Updating the service automatically**, or later when nobody is connected: that needs a program that runs as root and waits,
  and on a Mac without a screen nobody would be disconnected long enough for it to start.
- **A token for the private repository.** It would be a secret in every copy of the app.

## Tests

- Reading a release from a recorded answer of GitHub's API; tags, versions and file names that are refused; no downgrade.
- A disk image and an app that are made and signed on the spot (ad-hoc) are refused by the real `codesign` and `spctl`, and so is
  a copy changed after signing.
- The whole check, with a requirement that the test's own signature meets, so that mounting, copying and comparing versions are
  tried with the real tools.
- The swap of two folders, and the command that runs as root, run as the user in a temporary folder, the way the test of
  *Update Service…* does.
- The two commands as one: the second does not run if the first fails.
- The settings and what Settings shows for each state, with and without a forced MDM value.
- The time of the last check on the page, and the kept result: a check against a release in a `file://` answer is up to date, the
  same result is read back as after a relaunch, another version does not reuse it, and a failed check leaves none. The format of
  the time with fixed locales and time zones.
- **With a real release, while the repository is private:** `package/test-update-feed.sh` copies a published disk image into a folder
  and writes what GitHub would answer, and a `viewer.yaml` whose two addresses are `file://` paths to it. The app reads them with
  `curl` as it reads GitHub, and checks everything as for a real update. Nothing listens anywhere, and no check is relaxed.
  - The ignored test `a_real_release_is_found_checked_and_installed` does that with the disk image of 0.1.1: it finds it, downloads
    it, checks it as a release and installs it in a temporary folder.
  - The whole way needs two releases with this code, since only the release workflow can sign with the Developer ID: install the
    first (0.1.2) in Applications, make a copy of the second (0.1.3) with the script, start 0.1.2 with that `viewer.yaml`, and see it
    update itself and start again as 0.1.3. The owner makes the repository public only after that has worked. **It worked on 2026-12-15,** and the
    repository has been public since.
  - Releases after 0.1.16 take no other settings file, so this way ends there. The ignored test stays.
  - Once it is public, the next release shows the part that differs: GitHub serving the same files.
