# S9: post-quantum QUIC over our Tailscale node

Throwaway code that answers one question: can everything we send run over QUIC with a post-quantum key exchange and pinned
keys, through the Tailscale node from S1? Results are in
[ADR 0004](../../docs/adr/0004-post-quantum-quic.md).

It needs the tailscale-rs fork ([ADR 0003](../../docs/adr/0003-tailscale-node-in-the-host.md#our-fork)) and the [S1 spike](../s1-transport)'s host configuration.

```bash
cargo build --release -p s9-quic
```

Make one folder of keys per kind of key. The host needs `host.key`, `host.pem` and `viewer.pem`; the viewer needs
`viewer.key`, `viewer.pem` and `host.pem`:

```bash
s9-quic keygen ml-dsa-65 keys/ml-dsa-65
```

On the host, with copies of the two example files (S1's `config/host.yaml` and [config/host.yaml](config/host.yaml)):

```bash
s9-quic host s1-host.yaml host.yaml
```

On the viewer, with a copy of [config/viewer.yaml](config/viewer.yaml):

```bash
s9-quic viewer viewer.yaml connect
```

| Test | What it does |
|---|---|
| `connect` | Connects many times; fails if any connection is not post-quantum |
| `refused` | Checks that a classical key exchange and an unknown key are refused |
| `rtt` | Sends the same echoes over plain UDP and QUIC at the same moments |
| `loss` | Host-to-viewer datagrams at fixed rates, plain and over QUIC |
| `stream` | Bulk speed in both directions |
