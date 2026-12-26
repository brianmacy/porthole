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
3. **The viewer's key.** The host lets in a device of an allowed Tailscale user that proves an ML-DSA-65 key and shows a
   [code from the host](#a-code-for-each-device), and shows it the login page or the lock screen. It remembers the device once its
   user has reached a user's desktop, which takes the macOS password. It remembers the user's Tailscale login with it, so the key
   alone is worth nothing to another user.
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
| an allowed user's device or Tailscale login | with a remembered device: the login page or the lock screen, and can end a running session by connecting. With another device: nothing without a code from the host, and the same with it. Until it is remembered, it can end sessions 3 times in 10 minutes (`new_take_overs`) |
| that and the macOS password | the desktop |
| control over another device on the tailnet | can announce itself as a host. The viewer treats it as new and shows its code, so compare it before typing a password |

If somebody logs in or unlocks at the Mac itself while a device watches, that device does not see the desktop and is not remembered,
unless its user pressed Return or clicked in the 30 s before ([ADR 0002](0002-lock-on-connect.md#in-the-product)).

Until a device is let in, the host reads only its hello and what shows that it knows the code, and refuses anything else before it
arrives. Such connections are limited too, to 4 from one address and 64 in all. One more is not refused, but takes the place of the
oldest from its own address, or else of the oldest from the address that has the most. So other devices cannot keep the
owner's out, and a device that is let in never loses its connection that way.

## A code for each device

Since 2026-12-20, at the owner's wish, for the first device too: otherwise whoever connects first would be it. Before, every new device of an allowed user saw the login page, could type there and could
end somebody's session.

- An administrator makes a code on the host, such as `ABCD 2345`, with **Create Code…** under **Settings → This Mac** or with
  `/Library/RemoteDesktop/new-code.sh`, over SSH too. So nobody has to go to a Mac without a screen.
- The new device asks for the code, or gets it itself: it runs `new-code.sh` over SSH in Terminal, where the user types their password
  for the host, and reads the code from what the host says. Porthole does not see the password. Then it gets to the login page or the lock screen, and is remembered after the login as before.
- The code works once, for 15 minutes (`devices.new_code_minutes`). Its file, `devices.new_code`, which only the service and root can
  read, is deleted before the device gets in. The device then has as long again to log in. A new code replaces the one before, and
  a device that the host has forgotten needs another one.
- The device does not send the code, but HMAC-SHA256 of both sides' identities and a secret of the TLS connection, with the code as the
  key. Both sides have just proved their ML-DSA-65 keys in that connection. So the host knows that this device has the code, and what
  it receives is of no use to another device, for another host or in another connection. A signature of its own would add nothing,
  because the handshake has one.
- Until it is used, the code lets in whichever device of an allowed Tailscale user shows it first. It has 40 bits, which nobody
  guesses over the network in 15 minutes. A host that impersonates the right one could try all codes against what it received, so
  compare the [host's code](#decision) first.
- A host asks for a code by closing the connection with a code of its own (`NEEDS_CODE`), so the protocol's version stays the same, and
  newer viewers still connect to older hosts. Viewers up to 0.1.5 cannot enter a code and show that they have to be updated.
- Devices that 0.1.5 or older remembered, which means without a user, are forgotten when the service starts (since 0.1.7),
  and need a code again. Until then they stayed paired and belonged to whoever logged in from them next, so any Tailscale login on
  the list could use such a device without a code. On a Mac without a screen, get a code over SSH before updating its service, or
  from a device that was paired by 0.1.6. Going back to 0.1.5 does not work with the new file.

The host's own code stays the same for all devices. It belongs to the host's key, which paired devices check: with another key for each
pairing, they would all warn of an impersonator.

## Results

| Check | Result |
|---|---|
| The mini appears in the list without any settings | yes |
| The code in the app equals the one on the mini, read over SSH | yes |
| A device is not remembered before the login | yes |
| The second connection asks nothing | yes, the host answered 0.2 s after the window opened |
| A host with another key, a stolen certificate, a classical key | refused, in tests on one Mac |
| A device is remembered after the login | in tests on one Mac; not yet on the mini |
