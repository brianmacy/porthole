# ADR 0012: The download is a disk image, not an installer package

- **Status:** chosen on 2026-12-14 for the first public version. The owner may overrule it. Built in `.github/workflows/release.yml`,
  tried only with an ad-hoc signature so far: the Developer ID and Apple's notary are not yet connected, see the end

## Decision

1. **One file: `Porthole-VERSION.dmg`.** It holds `Porthole.app` and a link to Applications. People drag the app over.
2. **Signed and notarized twice, so that it opens on a Mac without internet too.** The CI signs the app from the inside out (the
   service, SSH helper and agent first) with a Developer ID Application certificate, the hardened runtime and Apple's timestamp. It
   has Apple notarize the app and staples the ticket. Then it puts that app into the image, signs the image, notarizes that, and
   staples it. Last, it checks the image the way macOS does, and the app inside it.
3. **One version number,** `version` in `[workspace.package]` of `Cargo.toml`. `package/build.sh` writes it into both apps, so that
   *About Porthole* shows it, and the file name and the release tag (`v0.1.0`) have to match it.
4. **A draft.** The workflow attaches the file and its SHA-256 to a draft release. Somebody reads it and publishes it by hand.
5. **An attestation** (since 0.1.7). GitHub's build provenance, signed through Sigstore, says that this workflow built the image and
   its SHA-256 from this commit. `gh attestation verify Porthole-VERSION.dmg --repo brianmacy/porthole` checks it. It adds to
   the signature and notarization, which say who made the app, a check of where and from what it was built.

## Why a disk image

[ADR 0011](0011-one-app-for-both-macs.md) made the app install its own service, and only when somebody turns on *Allow connections
to this Mac*. The earlier plan ([M1 plan](https://github.com/brianmacy/porthole/blob/f468c856ecd1692e4e0ecada6eabe1af2cf10399/docs/m1-plan.md)) wanted a `.pkg` because the host needs a service. That reason is gone.

- **An installer would put the service on every Mac.** Its scripts run as root at installation, before anybody has said who may
  connect. Most Macs only view, and for them *off* has to mean that nothing of the service runs, not even a Tailscale node.
- **There would be two ways to install and update.** The app already compares its build with the installed service and offers
  *Update Service…*. A package would need the same logic once more, and then the two could disagree.
- **Root's work stays where somebody sees it.** The app asks for the administrator's password at the moment of the change and
  checks that the copy it runs as root has its own signature ([ADR 0011](0011-one-app-for-both-macs.md#how-a-change-is-made)).
  A package's scripts would run without that check.
- **One certificate fewer.** A disk image needs the Developer ID Application certificate. A package also needs the Developer ID
  Installer one, which is a second secret and a second date to renew.
- **Removing it is easy:** turn off the connections, then drag the app to the Trash.

## What a disk image does not do

- **No rollout by management software.** A `.pkg` is what such tools install. If somebody needs it, a package can wrap the same
  notarized app later, without changing anything else.
- **Two notarizations** cost a few more minutes on a runner that is billed ten times over while the repository is private, see
  [development.md](../development.md#what-it-costs).
- **People can run the app from the image** without copying it. It works, but they should copy it first. The README tells them to.

## Not chosen

- **A `.pkg`**, for the reasons above.
- **A zip of the app.** It works, but nothing leads people to Applications. An app that runs from Downloads is run from a hidden copy by macOS, which is confusing for an app that installs a service from its own folder.
- **Notarizing only the image.** Apple then knows the app too, but an app without its own ticket needs internet at its first start.

## Not yet verified

The signing, notarizing and stapling steps were written against Apple's tools and tried only as far as possible without a Developer
ID: the app and the image are made and checked with an ad-hoc signature, and the checks refuse it, as they should. Nobody has
yet seen Apple's notary accept a build. The first run of the release workflow on a tag is the real test, and its draft shows
whether it worked before anything is published.
