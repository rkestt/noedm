# edm — Phase 1 headless PoC

Rust package `edm`: a library plus the `edm-poc` binary. No Tauri dependency yet
(Phase 2 adds it); nothing here touches the UI, the network or a game install.

Module layout mirrors `docs/ARCHITECTURE.md` §12:

- `engine/` — CLI paths, argv, capability probing, output parsers
- `downloads/` — job state machine, process supervisor
- `metrics/` — sampler aggregation, `/proc` I/O counters
- `proxy/` — CONNECT listener, tunnel, token bucket
- `integrations/` — Heroic detection
- `persistence/`, `configuration/`, `commands/` — Phase 2 placeholders

Build: `cargo check --all-targets`. Stub CLI: `cargo run --bin edm-poc -- detect`.
