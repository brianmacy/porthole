# ADR 0007: Hosts announce themselves, and devices pair at the first login

- **Status:** accepted (2026-12-13), built and tried between the MacBook and the mini

## Decision

1. **Finding.** The host's node announces `porthole/VERSION port/PORT` in the app field of its Tailscale host information, which
   every device that may see the node receives. The viewer asks the Tailscale app on its own Mac and lists the
   devices with that announcement: Tailscale's own app through its command (`tailscale status` and `tailscale whois`), or, in
   builds with the `taillight` feature, Taillight through its library. The first one in `tailnet.ask` that is connected is used. No tags or names are needed.
2. **The host's key.** On the first connection the viewer shows an 80-bit code made from the host's key, to compare with the one
   that the host's settings show. After that it accepts only this key for this Tailscale device. Another key ends in a warning,
   not a question.
3. **The viewer's key.** The host lets in any device of an allowed Tailscale user that proves an ML-DSA-65 key, and shows it the
   login page or the lock screen. It remembers the device once its user has reached a user's desktop, which takes the macOS
   password. It remembers the user's Tailscale login with it, so the key alone is worth nothing to another user. Devices
   remembered by 0.1.5 or older get theirs at the next login. `devices.allow_new: false` closes this, and only remembered devices get that far.
4. Both sides make their own keys when they first start. Nothing has to be copied any more.

## Why

- Copying key files was the hardest part of the setup.
- Tags need changes to the tailnet's rules. An announcement works by itself and includes the port.
- The macOS password was needed anyway. Being remembered does not replace it: every device sees only the lock screen until
  the password is typed.

## Who is trusted with what

| Somebody who has | gets |
|---|---|
| no allowed Tailscale user | nothing; their packets are dropped before any cryptography |
| an allowed user's device or Tailscale login | the login page or the lock screen, and can end a running session by connecting; a new device only 3 times in 10 minutes (`new_take_overs`). With `allow_new: false`, nothing without a remembered key |
| that and the macOS password | the desktop |
| control over another device on the tailnet | can announce itself as a host. The viewer treats it as new and shows its code, so compare it before typing a password |

If somebody logs in or unlocks at the Mac itself while a device watches, that device does not see the desktop and is not remembered,
unless its user pressed Return or clicked in the 30 s before ([ADR 0002](0002-lock-on-connect.md#in-the-product)).

`allow_new` stays on after the first device was remembered. Otherwise a second Mac, or a new one after the old one broke, could be
added only with a file on the host.

## Results

| Check | Result |
|---|---|
| The mini appears in the list without any settings | yes |
| The code in the app equals the one on the mini, read over SSH | yes |
| A device is not remembered before the login | yes |
| The second connection asks nothing | yes, the host answered 0.2 s after the window opened |
| A host with another key, a stolen certificate, a classical key | refused, in tests on one Mac |
| A device is remembered after the login | in tests on one Mac; not yet on the mini |
