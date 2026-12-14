# ADR 0011: One app for both Macs

- **Status:** accepted by the owner (2026-12-14), see the results below

## Decision

1. **One download.** `Porthole.app` contains everything. On any Mac it shows your other Macs. On a Mac that others may connect to,
   its settings also install the service, which then runs without the app, at the login page too.
2. **Settings → This Mac** has "Allow connections", the Tailscale users who may connect, "Allow Tailscale SSH" and "Block ordinary
   restarts". "Allow connections" is off until somebody turns it on. Off means that nothing of the service runs, so this Mac is not
   even a node on the tailnet. Its keys and settings stay for the next time.
3. **The user's choices are a file of their own,** `choices.yaml`. Everything technical stays in `daemon.yaml`, which nobody has to
   edit any more.
4. **Every change needs an administrator's password.** macOS asks for it, Porthole never sees it. The app has no helper with
   lasting root rights.
5. **Programs and settings belong to root.** The service runs as the user who set it up and can write only its keys, its state and
   its socket. `install.sh --mine` gives the programs to that user instead, for testing without passwords.
6. **A new Mac joins by signing in.** The service gets a link from Tailscale, and the app opens it. An auth key still works.

## How a change is made

The app runs one command as root through macOS's `osascript`, which shows the usual password window. That command

1. copies the app into a folder that only root can write,
2. checks that the copy is signed by whoever signed the running app,
3. runs `install.sh` or `stop.sh` from the copy, with the new `choices.yaml`.

Without the copy, a program of the same user could change the scripts between the check and the start. `install.sh` replaces the
programs only if this app brings another build. Otherwise it writes the choices and restarts `rdd`, and a viewer is back after a few seconds.

## Who may see what

| File | Readable by | Why |
|---|---|---|
| `choices.yaml` | everyone on the Mac | the settings show it, and the agent of every user needs it |
| `state/status.yaml` | the service's user | a sign-in link lets whoever opens it take the node into their tailnet |
| `keys`, `state/node.json` | the service's user | private keys |
| `state/agent.sock` | everyone may connect, but the service answers only whoever is on the screen | the agents of all users |

Only launchd uses `run`, for the SSH socket. An update of macOS removed that folder on 2026-12-14, launchd made a new one that belongs
to root, and the service could not put its own socket there any more. So it does not depend on that folder now.

## Locking yourself out

Turning off connections, SSH or a user asks first, because the Mac may have no screen and the one who does it may sit at another
Mac.

## Not chosen

- **`SMAppService`**, Apple's way for apps to register services: it cannot start an agent at the login page, which needs a file in
  `/Library/LaunchAgents`.
- **A permanent helper with root rights** that the app talks to: more convenient, but one more thing to break into.

## Results

| Question | Answer |
|---|---|
| Does the command for root run only what the running app's signer has signed? | yes, tested without root: a changed script and a newly signed copy are both refused |
| Do names with quotes, `$(…)` and spaces reach the installer unchanged? | yes, tested the same way |
| Installing, changing, updating, turning off and on again, removing | works in a dry run with stand-ins for what needs root |
| On the mini: an update with macOS's password window | works, also with somebody connected, who is back after about 10 s |
| Signing in a new node, the permissions of `Porthole Host` | not tested yet |
