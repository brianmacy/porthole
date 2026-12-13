# rdd

A remote desktop for a Mac without a screen, reachable only over your own tailnet. Pure Rust, for macOS 26 and newer on
Apple silicon. `rdd` is a working name.

**Status:** step 1 of the [M1 plan](docs/m1-plan.md), see the screen. There is no keyboard or mouse yet.

## Parts

| Program | Runs | Does |
|---|---|---|
| `rdd` | on the host, as a service | is a Tailscale node of its own, hears only users on your list, encrypts with post-quantum QUIC |
| `rd-agent` | on the host, in the login session | creates a virtual display in the size of your window, finds exactly what changed |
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
3. Host: run `sudo ./install.sh` while the user whose screen you want is logged in. Then allow `RemoteDesktopAgent` under
   Screen & System Audio Recording.
4. Host: adapt [config/daemon.yaml](config/daemon.yaml), then run `rdd run daemon.yaml`. It becomes a real service in step 3.
5. Viewer: adapt [config/viewer.yaml](config/viewer.yaml), then run `rd-viewer run viewer.yaml`.

`sudo ./uninstall.sh` removes the agent.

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
