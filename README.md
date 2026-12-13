# Porthole

A remote desktop for a Mac without a screen. It is a Tailscale node of its own, so it is reachable only over your tailnet. Pure
Rust, for macOS 26 and newer on Apple silicon. SSH through the same node is planned.

**Status:** you can log in at the login page, and see and use the screen. See the [M1 plan](docs/m1-plan.md) for what is missing.

## Parts

| Program | Runs | Does |
|---|---|---|
| `rdd` | on the host, as a service | is a Tailscale node of its own, hears only users on your list, encrypts with post-quantum QUIC |
| `rd-agent` | on the host, in the login session | creates a virtual display in the size of your window, finds exactly what changed, types and clicks for you |
| `rd-viewer` | on your Mac | shows the host's screen in a window |

| Crate | Holds |
|---|---|
| `proto` | the messages, with size limits |
| `engine` | finding and applying changes |
| `mux` | keys, encryption and sending messages |
| `tailnet` | the Tailscale node and the allowlist. Uses our [patched tailscale-rs](patches/tailscale-rs) in `forks/` |
| `mac-sys` | every macOS call, and the only `unsafe` code |

The reasons behind the design are in [docs/adr](docs/adr).

## Set up

1. `package/build.sh` builds and signs everything into `target/package`. It needs a Developer ID certificate.
2. Make a key on each side and exchange the `.pem` files. The `.key` files never leave their Mac.
   - Host: `rdd keys keys`
   - Viewer: `rd-viewer keys keys`
3. Host: adapt [config/daemon.yaml](config/daemon.yaml) and put it and the keys next to `install.sh`.
4. Host: run `sudo ./install.sh`, also for every update. The service then starts with the Mac, shows the login page and follows
   the screen when another user logs in. Allow `RemoteDesktopAgent` under Screen & System Audio Recording, and under
   Accessibility.
5. Viewer: adapt [config/viewer.yaml](config/viewer.yaml), then run `rd-viewer run viewer.yaml`.

With FileVault on, nothing runs after a restart until somebody unlocks the disk. `sudo fdesetup authrestart` skips that once.

This installer is for testing: the admin who runs it owns the programs, and the agent runs as root at the login page. Whoever can
write files as that admin can therefore also run programs as root.

`sudo ./uninstall.sh` removes everything, including the keys.

## Locking

Whoever connects sees only the lock screen until they have typed the macOS password. Closing the window locks the host at once. A
lost connection locks it after `lock_after_seconds`, so a short interruption or a resized window changes nothing. See
[ADR 0002](docs/adr/0002-lock-on-connect.md).

## Keys and shortcuts

While the viewer's window has the keyboard, every key goes to the host, shortcuts such as Command-Q included. Command-Space,
Command-Tab and other shortcuts of macOS itself go there too if you allow Porthole under Accessibility on your own Mac. Click
outside the window to get your keyboard back, and close it to quit.

The viewer does not see the host's wallpaper, because a moving one costs more than everything else together. `hidden_apps` in
[config/agent.yaml](config/agent.yaml) decides that.

## Checks

```bash
cargo fmt --check -p proto -p engine -p mux -p tailnet -p mac-sys -p daemon -p agent -p viewer
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo deny check licenses bans sources
```

`cargo deny check advisories` reports three, all from tailscale-rs and none of them a risk here. The
[S1 notes](spikes/s1-transport/README.md) explain why.

Fuzzing needs `cargo-fuzz` and a nightly compiler, or `RUSTC_BOOTSTRAP=1`:

```bash
cargo fuzz run messages -- -max_total_time=60
cargo fuzz run update -- -max_total_time=60
```

To find out whether the viewer shows exactly the host's picture, add `rd_agent=debug` and `rd_viewer=debug` to `log` in the
settings. Both then log a fingerprint of every hundredth picture.

## License

[Apache 2.0](LICENSE). The patches in [patches/tailscale-rs](patches/tailscale-rs) are for tailscale-rs, which has its own license.
