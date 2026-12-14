# Porthole

A remote desktop for a Mac without a screen. It is a Tailscale node of its own, so it is reachable only over your tailnet. SSH
goes through the same node. Pure Rust, for macOS 26 and newer on Apple silicon.

**Status:** you can log in at the login page, and see and use the screen. See the [M1 plan](docs/m1-plan.md) for what is missing.

## Parts

| Program | Runs | Does |
|---|---|---|
| `rdd` | on the host, as a service | is a Tailscale node of its own, hears only users on your list, encrypts with post-quantum QUIC |
| `rd-agent` | on the host, in the login session | creates a virtual display in the size of your window, finds exactly what changed, types and clicks for you |
| `rd-ssh` | on the host, as root, once for each SSH connection | connects macOS's own `sshd` to `rdd` |
| `rd-viewer` | on your Mac, as `Porthole.app` | lists your Macs that run Porthole, and shows each one's screen in a window |

| Crate | Holds |
|---|---|
| `proto` | the messages, with size limits |
| `engine` | finding and applying changes |
| `mux` | keys, encryption and sending messages |
| `clipboard` | copying text, pictures and files on one Mac and pasting them on the other, and [dragging files](docs/adr/0013-dragging-files.md). See [ADR 0010](docs/adr/0010-clipboard.md) |
| `host` | who may connect to a Mac and how its service is doing, for the service and the app's settings |
| `tailnet` | the Tailscale node and the allowlist. Uses our [fork of tailscale-rs](https://github.com/brianmacy/tailscale-rs) |
| `mac-sys` | every macOS call, and the only `unsafe` code |

The reasons behind the design are in [docs/adr](docs/adr).

## Set up

1. `package/build.sh` builds and signs `Porthole.app` in `target/package`. It needs a Developer ID certificate. The same app is for
   both sides. Copy it to each Mac.
2. Host: open it, choose Porthole → Settings → This Mac, and turn on **Allow connections to this Mac**. Say who can connect, by their
   Tailscale login names, then click **Apply Settings**. macOS asks for an administrator's password. If the Mac is not on your tailnet yet,
   the settings then show a button for signing in.
3. Host: allow `Porthole Host` under Screen & System Audio Recording, and under Accessibility. The service now starts with the Mac,
   without the app. It shows the login page, and follows the screen when another user logs in.
4. On your own Mac: open `Porthole.app`. It finds the host through the Tailscale app. Click the host, compare the code with the one
   in the host's settings, and log in with your macOS password. Both Macs then remember each other. See
   [ADR 0007](docs/adr/0007-finding-and-pairing.md). The pencil next to a host's name gives it a name that only you see. If you
   have set up the host again, right-click it, choose Forget Its Code, and compare the new one.

Only one window shows a host at a time. Whoever connects last gets it, and the other window says so and waits for a click. It also
stops after five connections in a row that broke within seconds, and shows why.

For an update, open the new app on the host, and click **Update Service** in its settings, under This Mac. That keeps the host's settings.

Without the app's window, over SSH: adapt [config/choices.yaml](config/choices.yaml), go to
`Porthole.app/Contents/Resources/host`, and run `sudo ./install.sh CHOICES.yaml`. For an update, leave the file out. `sudo ./stop.sh`
turns the service off, and `sudo ./uninstall.sh` also removes its keys. See [ADR 0011](docs/adr/0011-one-app-for-both-macs.md).

Every device that connects needs Tailscale 1.106 or newer, because the host refuses connections without post-quantum encryption. See
[ADR 0009](docs/adr/0009-post-quantum.md).

The host does not check Tailnet Lock. If your tailnet uses it, the host also accepts devices that nobody has signed.

The build fetches a fixed version of [our fork of tailscale-rs](docs/adr/0003-tailscale-node-in-the-host.md#our-fork), such as
`0.8.0+brianmacy.5`.

The programs belong to root. `sudo ./install.sh --mine` gives them to you instead, for testing without passwords. The agent runs as
root at the login page, so whoever can write files as you can then also run programs as root.

## SSH and restarts

`ssh YOU@HOST` and `tailscale ssh YOU@HOST` work with the host's Tailscale name. If the host's settings allow Tailscale SSH, the Tailscale users on your list get
through to it, and then macOS asks for your key or password as always. Nothing listens on a port of the Mac itself.

`scp FILE YOU@HOST:Desktop/` copies a file the same way, and so do `sftp` and `rsync`. They all go through Tailscale without its command
in front.

**Restart the host from anywhere on your tailnet** like this:

```bash
ssh -t YOU@HOST /Library/RemoteDesktop/restart.sh
```

With FileVault on, an ordinary restart waits for the disk password at the Mac's own keyboard, and nobody can reach it. This one
skips that once, so it asks for your password. The login page is there again within about a minute.

To keep you from locking yourself out, **Block ordinary restarts** in the host's settings turns off Restart, Shut Down and Sleep at
the login page, and Restart and Shut Down in the Apple menu. It exists only while FileVault is on. After a power failure, somebody
still has to unlock the disk at the Mac.

Automatic updates of macOS can stay on. macOS skips the disk password for them by itself, and logs the user in again. The service
starts with the Mac. If a part of it fails, SSH goes on working, and the rest is tried again every ten seconds. See
[ADR 0008](docs/adr/0008-ssh-and-restarts.md).

## Locking

Whoever connects sees only the lock screen until they have typed the macOS password. Closing the window locks the host at once. A
lost connection locks it after `lock_after_seconds`, so a short interruption or a resized window changes nothing. See
[ADR 0002](docs/adr/0002-lock-on-connect.md).

While you are connected, windows on the host open without animations, which only look slow from far away. That is a setting of your
account there (`NSAutomaticWindowAnimationsEnabled`), and it goes back when the session ends. If you have set it yourself,
Porthole leaves it alone.

## Keys and shortcuts

While the viewer's window has the keyboard, every key goes to the host, shortcuts such as Command-Q included. Command-Space,
Command-Tab and other shortcuts of macOS itself go there too if you want that: Porthole asks before your first connection, and Porthole →
Settings changes it later. macOS then wants you to turn on Porthole under Accessibility on your own Mac. Click outside the window
to get your keyboard back, and close it to quit.

The viewer does not see the host's wallpaper, because a moving one costs more than everything else together. `hidden_apps` in
[config/agent.yaml](config/agent.yaml) decides that.

## Checks

```bash
cargo fmt --check -p proto -p engine -p mux -p clipboard -p host -p tailnet -p mac-sys -p daemon -p agent -p viewer -p ssh
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo deny check licenses bans sources
```

`cargo deny check advisories` reports two, both from tailscale-rs and neither a risk here. The
[S1 notes](spikes/s1-transport/README.md) explain why.

Fuzzing needs `cargo-fuzz` and a nightly compiler. With a stable one, set `RUSTC_BOOTSTRAP=1` and add `-s none`:

```bash
cargo fuzz run messages -- -max_total_time=60
cargo fuzz run update -- -max_total_time=60
```

One test asks the Tailscale app on this Mac for hosts: `cargo test -p viewer -- --ignored --nocapture`.

`cargo run -p mac-sys --example looks -- FOLDER` writes pictures of the app's window in its different states, for reviewing the
design.

To find out whether the viewer shows exactly the host's picture, add `rd_agent=debug` and `rd_viewer=debug` to `log` in the
settings of the agent, and in a copy of [config/viewer.yaml](config/viewer.yaml) whose path you give to `rd-viewer`. Both then log a fingerprint of every hundredth picture.

## License

[Apache 2.0](LICENSE). tailscale-rs has its own license.
