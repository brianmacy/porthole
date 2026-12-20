# Security

## Reporting a weakness

Please do not open a public issue. Use **Security → Report a vulnerability** on this repository's page, which only the maintainer can
read, or email brianmacy@gmail.com. Say which version you use, what somebody could do, and how to see it. This is a hobby project, so an answer can take some days.

## Which versions get fixes

The newest release only.

## What Porthole is meant to withstand

- Somebody on the internet, or in your own network, gets no answer from the other Mac through Porthole. If the firewall blocks all
  incoming connections, their packets do not even reach Porthole.
- A device on your tailnet whose user is not on the list gets no answer.
- A device whose user is on the list sees the login page or the lock screen, and needs a macOS password to get further.
- Somebody who records the traffic cannot read it later, not even with a quantum computer.

What it does not protect against is under [Security](docs/user-guide.md#security) in the user guide.
