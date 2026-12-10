# NoedM

NoedM = Not Original Epic Download Manager.

Lightweight desktop download manager for Epic Games titles, built around the Legendary
download engine. Focused on download performance, reliability, observability, and granular
user control rather than launcher features.

Status: v0.1.0 released (2026-12-10) — Linux AppImage and .deb on GitHub Releases.

## Docs

- [PRODUCT.md](PRODUCT.md) — product requirements and scope
- [docs/RESEARCH.md](docs/RESEARCH.md) — ecosystem and engine research
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — architecture and engine abstraction
- [docs/DECISIONS.md](docs/DECISIONS.md) — decision log
- [docs/ROADMAP.md](docs/ROADMAP.md) — phased roadmap

Some documents are planned and may not exist yet.

## Development

The application stack is Tauri 2 + Rust (`src-tauri/`) + Svelte/TypeScript (`src/`).

```bash
pnpm install
pnpm tauri dev        # dev build (loads the Vite dev server)
pnpm check            # svelte-check frontend typecheck
pnpm build            # production frontend bundle
cargo test --lib --tests --manifest-path src-tauri/Cargo.toml
pnpm tauri build      # production binary + bundles (run last: a later
                      # `cargo test` rebuilds target/debug/edm as dev-mode)
```
