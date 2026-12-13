# S4: encoding what a developer sees (throwaway spike)

Question: how fast and how small can the Mac encode typing, scrolling and other everyday changes?
Results: [ADR 0006](../../docs/adr/0006-what-to-send.md). Plan: [docs/m0-plan.md](../../docs/m0-plan.md), section S4.

It draws an editor with source code in memory, changes it step by step, and measures:
- video: time to encode and decode, size, and quality inside the changed area
- exact pixels: time to compare, compress and find scrolling, and the size
- recovery: whether the video continues after lost frames without a complete new one

It needs no login, screen or permission, so it runs over SSH.

## Run it

```bash
cargo run --release -p s4-encode -- s4-encode/config/s4.yaml
```

A full run takes about 9 minutes. On another Mac, copy the program, the configuration and the file named in `text`.
