# Developing Porthole

This is for people who build, test or release Porthole. If you only want to use it, read the [README](../README.md) and the [user guide](user-guide.md).

The reasons behind the design are in [docs/adr](adr). The early plans, [M0](https://github.com/brianmacy/porthole/blob/f468c856ecd1692e4e0ecada6eabe1af2cf10399/docs/m0-plan.md) and [M1](https://github.com/brianmacy/porthole/blob/f468c856ecd1692e4e0ecada6eabe1af2cf10399/docs/m1-plan.md), and the spikes that tested the design are in the git history.
What comes next for connections from away is in the [connectivity plan](connectivity-plan.md).

## Parts

| Program | Runs | Does |
|---|---|---|
| `rdd` | on the host, as a service | is a Tailscale node of its own, hears only users on your list, encrypts with post-quantum QUIC |
| `rd-agent` | on the host, in the login session | creates a virtual display in the size of your window, finds exactly what changed, types and clicks for you |
| `rd-ssh` | on the host, as root, once for each SSH connection | connects macOS's own `sshd` to `rdd` |
| `rd-viewer` | on your Mac, as `Porthole.app` | lists your Macs that run Porthole, and shows each one's screen in a window |

`Porthole.app` holds everything for both sides. On a Mac that others may connect to, its settings install the other programs, see
[ADR 0011](adr/0011-one-app-for-both-macs.md). `rd-agent` is `Porthole Host.app` inside it.

| Crate | Holds |
|---|---|
| `proto` | the messages, with size limits |
| `engine` | finding and applying changes |
| `mux` | keys, encryption and sending messages |
| `clipboard` | copying text, pictures and files on one Mac and pasting them on the other, and [dragging files](adr/0013-dragging-files.md). See [ADR 0010](adr/0010-clipboard.md) |
| `host` | who may connect to a Mac and how its service is doing, for the service and the app's settings |
| `tailnet` | the Tailscale node and the allowlist. Uses our [fork of tailscale-rs](https://github.com/brianmacy/tailscale-rs) |
| `mac-sys` | every macOS call, and the only `unsafe` code |
| `bench` | a whole session in one program, to measure it. See [Measuring](#measuring) |

## Building

`package/build.sh [IDENTITY]` builds and signs `Porthole.app` in `target/package`. `IDENTITY` is a signing identity, by default
`Developer ID Application`. For trying the app on your own Mac, `package/build.sh -` signs without one. It also checks that `rdd`
holds the post-quantum handshake of Tailscale's tunnel and not the classical one (`package/check-post-quantum.sh`), and that the
agent has the marker that lets it type at the login page. With an identity, the agent's designated requirement also names the oldest
version that may use its permissions, `oldest` in `config/daemon.yaml`, and `package/check-agent-requirement.sh` checks that an older
version number does not meet it.

The same app is for both sides. Copy it to each Mac.

The build fetches a fixed version of [our fork of tailscale-rs](adr/0003-tailscale-node-in-the-host.md#our-fork), such as
`0.8.0+brianmacy.8`.

### The version

`version` in `[workspace.package]` of the top `Cargo.toml` is the only place that has the version. `package/version.sh` prints it.
`package/build.sh` writes it into the two apps (`CFBundleShortVersionString` and `CFBundleVersion`), which is what
*About Porthole* shows, and the release uses it for the file name. The `Info.plist` files in `package/` have no version of their own.
To release a new version, change it in `Cargo.toml` (and `Cargo.lock`), and nowhere else.
Every build without `SECURE_TIMESTAMP=1` is a test build. It adds the number of commits, such as `0.1.5.216` in *About Porthole* and
*test build 216* under **Settings → Updates**, so that it can be told apart from the release.

## The service without the app's window

Over SSH, or for testing: adapt [config/choices.yaml](../config/choices.yaml), go to `Porthole.app/Contents/Resources/host`, and
run `sudo ./install.sh CHOICES.yaml`. For an update, leave the file out. `sudo ./stop.sh` turns the service off, and
`sudo ./uninstall.sh` also removes its keys and its user. See [ADR 0011](adr/0011-one-app-for-both-macs.md).

The programs belong to root. `sudo ./install.sh --mine` gives them to you instead, for testing without passwords. The agent runs as
root at the login page, so whoever can write files as you can then also run programs as root. The folder and `agent.yaml` belong to
root even then: except in a development build (`cargo build` without `--release`), the agent refuses settings that anybody else
could change, see [ADR 0011](adr/0011-one-app-for-both-macs.md#the-agents-settings).

`restart.sh` (installed in `/Library/RemoteDesktop`) is described in [ADR 0008](adr/0008-ssh-and-restarts.md). `new-code.sh`
beside it makes a code for a new device, see [ADR 0007](adr/0007-finding-and-pairing.md#a-code-for-each-device).

## Settings that the user guide only describes

| What | Where |
|---|---|
| Which apps' pictures are not sent, such as the wallpaper, which costs more than everything else together | `hidden_apps` in [config/agent.yaml](../config/agent.yaml) |
| How long a lost connection waits before the Mac locks (30 s) | `lock_after_seconds` in [config/daemon.yaml](../config/daemon.yaml), see [ADR 0002](adr/0002-lock-on-connect.md) |
| Windows opening without animations while somebody is connected. These are the user's account settings `NSAutomaticWindowAnimationsEnabled` for all apps, and `DisableAllAnimations` for the Finder, which zooms windows out of icons on its own. They go back when the session ends. A value that the user has set is left alone | `mac-sys/src/animations.rs` |
| How long a code for a new device works (15 min) | `devices.new_code_minutes` in [config/daemon.yaml](../config/daemon.yaml), see [ADR 0007](adr/0007-finding-and-pairing.md#a-code-for-each-device) |
| A Tailscale auth key instead of signing in, and the port | `tailnet` in [config/daemon.yaml](../config/daemon.yaml) |

The host checks Tailnet Lock if your tailnet uses it, and leaves out devices that nobody has signed. It keeps the chain of signing
updates it has checked in `tailnet.tailnet_lock_dir`, by default `state/tailnet-lock`, so that a restart goes on trusting only those
keys.

## Checks

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo deny check advisories licenses bans sources
cargo audit
cargo vet --locked          # every crate from outside is audited, or an exemption
package/check-fork-tag.sh   # Cargo.toml pins the newest tag of our tailscale-rs fork
zizmor --persona=pedantic .github/workflows
```

`cargo vet` keeps its files in `supply-chain/`. It imports the audits of Mozilla, Google, the Bytecode Alliance, Zcash, ISRG and
Embark, which cover part of the crates; the rest are exemptions in `supply-chain/config.toml`, as they were when vetting began. A
new crate, or a new version, fails the check until it is audited (`cargo vet certify`) or added as an exemption by hand, with a
reason, after looking at it. `cargo vet` without `--locked` fetches the imported audits again, and `cargo vet prune` then drops
exemptions that they have come to cover. The crates of our tailscale-rs fork come from git, so no imported audit covers them:
their exemptions name the tag and its commit (`0.8.0+brianmacy.N@git:COMMIT`), and moving to a newer tag changes those too.

`cargo deny` looks at the dependencies of every feature, since the releases are built with some that are off by default. It also
refuses a second version of `quinn-udp`: `private-udp` turns on a feature of the one that quinn uses, and a newer one of our own would
take the feature with it, while quinn sent without. So Dependabot leaves it alone, and it moves together with quinn.

`cargo deny` and `cargo audit` have one exception, which comes from tailscale-rs and is no risk here: RUSTSEC-2026-0620 (only the AVX-512
code of curve25519-dalek is wrong, and Apple silicon has none). It is in `deny.toml` and `.cargo/audit.toml`. `cargo audit` also
warns about a crate named `clipboard`. That is the unmaintained crate of that name on crates.io, and not ours, which has the same
name. It does not fail the check.

Fuzzing needs `cargo-fuzz` and a nightly compiler. With a stable one, set `RUSTC_BOOTSTRAP=1` and add `-s none`:

```bash
cargo fuzz run messages -- -max_total_time=60
cargo fuzz run update -- -max_total_time=60
```

`package/pictures.sh FOLDER` takes pictures of the app's windows and questions in their different states, light and dark, for reviewing
the design. The windows open and close on your screen for about half a minute. `readme.png` and `settings-this-mac.png` of them, in a
drawn window frame, are the pictures in the README.

To find out whether the viewer shows exactly the host's picture, add `rd_agent=debug` and `rd_viewer=debug` to `log` (the viewer has it as `filter` below `log`) in the
settings of the agent, and in a copy of [config/viewer.yaml](../config/viewer.yaml) whose path you give to a development build of `rd-viewer`: a release takes only its own settings. Both then log a fingerprint of every hundredth picture.

### Measuring

```bash
cargo bench -p bench                  # everything, best with nothing else running
cargo bench -p bench -- busy lossy    # only some parts: here, busy, away, lossy, texts, files, losses, slower
cargo bench -p bench --bench update   # only finding and compressing what has changed, for several kinds of changes
cargo test -p bench --test limits     # what a session may cost, also in CI
```

Both run the agent's pipeline, the daemon, QUIC over this Mac's own network, and the viewer up to Metal in one program, as in the
product. A screen that draws itself takes the place of macOS's capture, and no window opens. The benchmark prints the time from a key
press to the changed pixel and from a changed screen to its display, processor time, kernel calls and memory for each, and the same
through a made-up network from away: 50 Mbit/s, 20 ms there and back, one of 500 datagrams lost, and keys also with one of 50 lost.
`texts` measures how long 4 MB of text take through that network, `files` keys while a file is on its way, and how fast files are,
`losses` pictures with different losses and delays, and `slower` a connection whose speed changes. `busy` measures while two other programs for each core take all the processor time they get.

The parts whose name has `drag` in it let macOS drag a real window over a virtual display and capture it: `drag` on three connections, `drag-begins`
the first second and what follows, and `slower-drag` and `slower-drags` a connection that slows down halfway. Nothing appears on your screen, but
it has to be on and unlocked all the time. With `--drawn` the benchmark draws the same window itself, and the screen may be off. What came out is in [ADR 0006](adr/0006-what-to-send.md#a-dragged-window).

Times differ between Macs, so CI doesn't check them. `limits` checks what doesn't depend on the Mac: how many kernel calls and how much
memory a key, a scroll step, a switched window and a file take. Its limits of memory are so close that one more copy of each
update fails it. Raise a limit only on purpose.

The daemon serves the benchmark without a tailnet, and lets its viewer in by itself. That code is behind the feature `serve-here`, which
only `bench` turns on. Cargo then turns it on for everything it builds together with `bench`, so a release is built with
`--exclude bench`. A daemon that has the feature refuses to run, and `package/check-serve-here.sh` finds it, as it does the pretended clipboard that only tests use (the feature `pretend` of `mac-sys`); `build.sh` and CI run that.

### Private calls of macOS

Releases on GitHub and Homebrew are built with `viewer/private-udp` and `daemon/private-udp`. The viewer's quinn then sends and receives
several datagrams with one call of the kernel, and the host's Tailscale node sends them so, through `sendmsg_x` and `recvmsg_x`, which are
private on macOS. With `0.8.0+brianmacy.37` that brings the node 1.8 to 2.5 times the throughput of `0.8.0+brianmacy.36`, and 36 to 44 % less delay
under load, measured by the fork between two nodes on one Mac, not over a real network. Apple's App Store refuses such apps, so both features are off by default, and a build for the App Store must stay
without them. `package/check-private-calls.sh` checks that; `build.sh` and CI run it.

### Taillight

The viewer asks the Tailscale apps that `tailnet.ask` in [config/viewer.yaml](../config/viewer.yaml) names, in that order, and
uses the first one that is connected: Tailscale's own app through its command, and Taillight, a Tailscale app on tailscale-rs,
through its library (`taillight-client`). The second needs the `taillight` feature, which is off by default. The library comes from
[Taillight's repository](https://github.com/brianmacy/taillight) at a tag (`client-0.1.0`), which `deny.toml` allows as a source.

```bash
cargo test -p viewer --features taillight
FEATURES=viewer/taillight,viewer/private-udp,daemon/private-udp package/build.sh   # as a release
```

The library asks Taillight's extension over XPC, on its Mach service, which answers only programs signed by its team
(`tailnet.taillight.team`). An update of Taillight's extension without a restart loses that service (Taillight's ADR 0009), so when
it is missing the library runs Taillight's command line, `status --json`, after checking that the command is signed by the same
team. Either way it fails at once if Taillight is missing or stopped, and the viewer then asks the next app. The viewer needs no
entitlement for it, since it is not sandboxed. The tests run Taillight's side in the test process, over XPC, with the messages of
Taillight's extension.

### Tests that need more than a Mac

| Test | Needs | In CI |
|---|---|---|
| `cargo test -p viewer -- --ignored --nocapture` (`tailnet::tests::lists_the_tailnet`) | the Tailscale app on this Mac, signed in | not run: a runner has no tailnet |
| Porthole built with `FEATURES=viewer/taillight package/build.sh`, opened | Taillight on this Mac, connected, and Tailscale's own app stopped or missing: the list shows the Macs | not run: a runner has no tailnet |
| `PORTHOLE_DMG=Porthole-VERSION.dmg cargo test -p viewer -- --ignored a_real_release` | a published disk image of Porthole, downloaded. It finds it through `package/test-update-feed.sh`, checks it as a release and installs it in a temporary folder | not run: it would download the release on every run |
| `crashes_in_a_task`, `crashes_in_the_network_stack` and `runs_until_launchd_ends_it` in `daemon` | nothing; they end the whole program, so other tests start them | run by those tests |
| `crashes_while_somebody_visits` in `tailnet` | nothing; it needs a process of its own, so another test starts it | run by that test |
| `crates/clipboard/tests/two_macs.rs` | a login session of a Mac, because it uses macOS's clipboards (named ones that no other program knows) | run, and passes on GitHub's macOS 26 runner, which has a login session. Without one it would fail, not be skipped |
| `crates/clipboard/tests/universal_clipboard.rs` | a login session too. It runs macOS's own clipboard service inside the test, with Apple's functions for that, and does not touch your clipboard | does nothing there, and prints `NOT TESTED: checked on macOS 27 only`: those functions may differ on GitHub's macOS 26 runner. There `two_macs.rs` checks how Porthole gets along with Universal Clipboard, in the old way only, as macOS 26.7.3 has no `CFPasteboardGetIsGenerationLocalOnly`. If a newer macOS lacks those functions, the test passes and prints `NOT TESTED` too. If it lacks what Porthole's quick way needs, the test checks the old way only, and prints `THE QUICK WAY IS NOT TESTED` with the reason |

Nothing else needs a logged-in user, the clipboard or Tailscale. No test is skipped silently: those that are ignored are marked
with their reason in the code, and the table above is the list.

## Checks on GitHub

`.github/workflows/check.yml` runs for every pull request and every push to `main`. It has no secrets, and it can only read the
repository. Its jobs:

| Job | Where | Does |
|---|---|---|
| `Rules (format, licenses, advisories, audits, scripts)` | Linux | `cargo fmt`, `cargo deny` (licenses, with no GPL, AGPL or LGPL, bans, sources and advisories), `cargo audit`, `cargo vet --locked`, shellcheck on `package/*.sh`, actionlint on the workflows, and `package/check-fork-tag.sh`, which fails once a newer `0.8.0+brianmacy.N` tag of our tailscale-rs fork is out than `Cargo.toml` pins |
| `Workflows (zizmor)` | Linux | zizmor's pedantic audits of the workflows: injection, permissions, credentials, unpinned actions and more |
| `Build and test (macOS)` | macOS 26 | `cargo clippy -D warnings`, `cargo test`, then builds `rdd` and checks that it has only the post-quantum handshake |
| `Check` | Linux | succeeds only if all jobs above did. **Branch protection should ask for this one name** |

Third-party actions are pinned to a full commit hash, with the version in a comment. To update one, look up the hash of the new
release and change both.

## Releasing

Only the owner of the repository does this. Nothing here is public until somebody publishes the draft by hand.

1. In a pull request, raise `version` in `Cargo.toml` and `Cargo.lock`. Merge it.
2. Tag the merged commit, as `v` and the version, such as `v0.1.0`, and push the tag. The workflow refuses a tag that does not
   match `Cargo.toml` or is not on `main`.
3. `.github/workflows/release.yml` builds, signs, notarizes and checks, and makes a **draft** release with
   `Porthole-VERSION.dmg` and `Porthole-VERSION.dmg.sha256`. It can also be started by hand under Actions → Release → Run workflow.
   Choose the tag there, not a branch.
4. Download the disk image from the draft, open it on a Mac that has never seen Porthole, and start the app. Then publish the draft.

If a run fails, fix the cause and run it again for the same tag. A draft is replaced, a published release is not touched.

Why a disk image and not a package: [ADR 0012](adr/0012-dmg-release.md).

### The disk image's window

When the image opens, Finder shows one fixed window: the app on the left, an arrow, and a link to Applications on the right, on a
picture with *Drag Porthole to Applications* across the top. There is no toolbar and no sidebar.

- [package/disk-image.json](../package/disk-image.json) lays it out: the size of the picture and of the window (32 points taller,
  for its title bar), where the icons are, how big, and the heading. It does not hide the app's `.app`: that would set a Finder
  flag on the app, and `codesign --verify --strict` refuses an app with one. Finder hides it anyway.
- `cargo run -p mac-sys --example disk-image-background -- package/disk-image.json FOLDER` draws the picture from that, once for
  ordinary screens and once, as `background@2x.png`, for Retina ones. The drawing is in `crates/mac-sys/src/porthole.rs`, next to
  the icon's. The picture is the same in light and dark mode. Finder on macOS 26 writes the icons' names on it in black in both,
  and the colour behind them could be read with white names too.
- [dmgbuild](https://github.com/dmgbuild/dmgbuild) (MIT) makes the image. It writes Finder's settings for the window itself, so it
  needs no Finder and works on a build server. [package/dmgbuild-requirements.txt](../package/dmgbuild-requirements.txt) pins it
  and its two helpers by version and hash. The release workflow installs them before the certificate is there.

`package/make-dmg.sh` does all of this. To make an image on your Mac, give it dmgbuild in a throwaway environment:

```bash
python3 -m venv /tmp/dmgbuild
/tmp/dmgbuild/bin/pip install --require-hashes --only-binary :all: -r package/dmgbuild-requirements.txt
DMGBUILD=/tmp/dmgbuild/bin/dmgbuild package/make-dmg.sh target/package/Porthole.app target/Porthole.dmg -
```

The `-` signs it ad hoc. Open the image to see the window.

### Secrets to make once

The workflow reads five secrets, from an **environment** called `release`. Nothing else may have them, and the check workflow gets none.

1. In the repository: Settings → Environments → New environment, called `release`.
2. In it, under *Deployment branches and tags*, choose *Selected branches and tags* and add the tag rule `v*`. A branch cannot then
   use the secrets. You may also add *Required reviewers* (yourself), so that each release waits for a click.
3. In it, under *Environment secrets*, add these. Paste each value into GitHub only. Do not put it into a file in the repository, a
   chat or an issue.

| Secret | What goes into it | How to make it |
|---|---|---|
| `DEVELOPER_ID_APPLICATION_P12` | the certificate and its private key, as text | At developer.apple.com → Certificates, Identifiers & Profiles → Certificates → **+** → *Developer ID Application* (the Account Holder of the Apple Developer Program does this). Make the signing request with Keychain Access → Certificate Assistant → *Request a Certificate From a Certificate Authority*, saved to disk, and upload it. Download the certificate and double-click it. In Keychain Access, under *My Certificates*, right-click it, *Export…* as `.p12`, and choose a password. Then run `base64 -i Certificate.p12 \| pbcopy` and paste what is on the clipboard. Delete the `.p12` afterwards, or keep it in your password manager |
| `DEVELOPER_ID_APPLICATION_P12_PASSWORD` | the password that you chose when exporting | the same step |
| `NOTARY_API_KEY_P8` | the whole text of the key file, with its `BEGIN` and `END` lines | At appstoreconnect.apple.com → Users and Access → Integrations → App Store Connect API → *Team Keys* → **+**, named for example `Porthole notary`, with the *Developer* role. Download `AuthKey_XXXXXXXXXX.p8` (Apple lets you do this only once) and paste its text |
| `NOTARY_API_KEY_ID` | the key's ID, ten letters and digits | shown in the same list, next to the key |
| `NOTARY_API_ISSUER_ID` | your team's issuer ID, a UUID | shown above that list |

Only a Developer ID **Application** certificate is needed, because the download is a disk image.
The job makes a keychain of its own with a random password, puts the certificate there, and deletes the certificate's file at once and
the keychain at its end, also after a failure. Only `package/notarize.sh` gets Apple's key, in a file that is gone when it ends. The job builds
the programs before the certificate is there, and `package/build.sh` builds nothing then (`BUILT=1`), so that no dependency's build script
can see it. It uses no cache.

To check what you made without the workflow: `security find-identity -v -p codesigning` on the Mac that has the certificate should list one
*Developer ID Application*, and `xcrun notarytool history --key AuthKey_XXXXXXXXXX.p8 --key-id ID --issuer ISSUER` should
answer (it prints no secret).

### What it costs

GitHub counts a minute on a macOS runner ten times over for a private repository, against a minute on Linux. The private plan's included
minutes are used up that way. In a public repository, standard runners cost nothing.

| Run | When | macOS minutes, about |
|---|---|---|
| Check | every push to a pull request, and to `main` | about 1 minute with a warm cache and about 3 when it is cold, so about 10 to 30 minutes of the plan. The rules job runs on Linux and counts once |
| Release | once for each version | an estimate, not measured: 20 to 40 minutes, most of it compiling without a cache and waiting for Apple's notary twice, so 200 to 400 minutes of the plan |

To keep it low, the check workflow cancels a run that a newer push makes obsolete, caches what Cargo built, and does everything
that does not need macOS on Linux. Push a pull request's commits together, not one by one.
