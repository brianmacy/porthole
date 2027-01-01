# ADR 0011: One app for both Macs

- **Status:** accepted by the owner (2026-12-14), see the results below

## Decision

1. **One download.** `Porthole.app` contains everything. On any Mac it shows your other Macs. On a Mac that others may connect to,
   its settings also install the service, which then runs without the app, at the login page too.
2. **Settings → This Mac** has "Allow Connections", the Tailscale users who may connect, "Allow Tailscale SSH", "Ask the Router
   for a Direct Connection" ([ADR 0017](0017-finding-a-direct-path.md#the-switch)) and "Block Ordinary Restarts". "Allow
   connections" is off until somebody turns it on. Off means that nothing of the service runs, so this Mac is not even a node on
   the tailnet. Its keys and settings stay for the next time.
3. **The user's choices are a file of their own,** `choices.yaml`. Everything technical stays in `daemon.yaml`, which nobody has to
   edit any more.
4. **Every change needs an administrator's password.** macOS asks for it, Porthole never sees it. The app has no helper with
   lasting root rights.
5. **Programs and settings belong to root, and the service has a user of its own,** see [below](#the-services-own-user). It can write
   only its keys, its state and its socket. `install.sh --mine` gives the programs to you instead, for testing without passwords.
6. **A new Mac joins by signing in.** The service gets a link from Tailscale, and the app opens it. An auth key still works.

## How a change is made

The app runs one command as root through macOS's `osascript`, which shows the usual password window. That command

1. copies the app into a folder that only root can write,
2. checks that the copy is signed by whoever signed the running app, with `codesign --verify --strict --deep`, so that the code
   nested in it is checked whole too (since 2026-12-21; before, a nested bundle in a place for code was checked only by which code it
   had to be, not whether that code was still as it was signed),
3. runs `install.sh` or `stop.sh` from the copy, with the new `choices.yaml`.

Without the copy, a program of the same user could change the scripts between the check and the start. `install.sh` replaces the
programs only if this app brings another build. Otherwise it writes the choices and restarts `rdd`, and a viewer is back after a few seconds.

## Who may see what

| File | Readable by | Why |
|---|---|---|
| `choices.yaml` | everyone on the Mac | the settings show it, and the agent of every user needs it |
| `state/status.yaml` | the service and administrators | the settings show it. A sign-in link lets whoever opens it take the node into their tailnet |
| `keys`, `state/node.json` | the service's user | private keys |
| `state/agent.sock` | everyone may connect, but the service answers only the agent of whoever is on the screen. It checks the agent's signature: the same developer as its own, the agent's name, and since 2026-12-27 a version from `oldest` in `daemon.yaml` on. That is never newer than the release before, although an update leaves no older agent: the installer stops the agents, and one that still runs ends by itself, because its program has changed, before it connects again. A build without a Developer ID cannot tell, and warns in its log. An agent that still waits is not replaced by another | the agents of all users |

Only launchd uses `run`, for the SSH socket. An update of macOS removed that folder on 2026-12-14, launchd made a new one that belongs
to root, and the service could not put its own socket there any more. So it does not depend on that folder now.

## The agent's permissions

macOS keeps an app's designated requirement with each permission, and lets every version use it that meets this (Apple's TN3127).
The usual requirement names only the developer and the identifier, which agents from before 0.1.10 have too, and those take their
settings from whoever starts them. So since 2027-01-01 the agent's requirement also asks for a version from `oldest` in `daemon.yaml`
on, as the service does. `package/build.sh` puts it there and checks it.

- It counts for permissions that are given from then on. An older one keeps its old requirement until somebody removes it and gives it
  again, as the [user guide](../user-guide.md#giving-the-two-permissions-again) says.
- An agent older than `oldest` would need the permissions again, so going back that far is not possible without them.
- Not chosen: a new identifier. Every host would lose both permissions with the update, and be out of reach until somebody gives them
  at the Mac itself.

## The agent's settings

Since 2026-12-26 the agent takes its settings only from a file that nobody but root can change, because they say which service gets
the screen. The file and every folder above it must belong to root, be writable by nobody else, by mode or by access control list,
be no symbolic link, and be on a disk whose owners macOS itself trusts. The agent checks the file that it has open, and reads that one.

- Development builds take any file. That is decided when the program is built, and no argument or variable changes it.
  `package/check-agent-settings.sh` checks each build that is packaged.
- `install.sh` gives the folder and `agent.yaml` to root in every update, whatever an older version left. Before it stops anything,
  it checks `/Library` with the new agent, and leaves the old version running if the new one would refuse its settings there.
- Going back to an older version works as before.

## The service's own user

The service talks to the network, so a flaw in it should not open an administrator's files. Until 2026-12-14 it ran as the
administrator who had set it up. Now `install.sh` makes the user `_porthole`, as macOS does for its own services: hidden, without a
password, a shell or a home folder, not an administrator, and with a number from 450 to 499.

- An update from before gives the keys and the state to the new user. They stay the same, so nobody has to pair or sign in again.
- Once the two folders are the service's, root changes nothing in them any more. The service could put another name of one of root's
  files there, and an update would then give it that file.
- The user is made before the old service stops. If macOS refuses it, nothing has changed and the Mac can still be reached.
- Turning the service off keeps the user, because the keys belong to it. `uninstall.sh` removes both.
- `package/test-service-user.sh` makes such a user, checks what it and others can read, and removes it. It needs root, so only CI runs it.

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
| An update that gives the service its own user | not tested on the mini yet |
| Signing in a new node, the permissions of `Porthole Host` | not tested yet |
| Does an update keep permissions that were given before the agent's requirement named a version, and does an agent from before 0.1.10 get none of the new ones? | not tested: only the requirement itself, on copies with other version numbers that were not run |
