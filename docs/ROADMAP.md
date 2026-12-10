# Roadmap — NoedM

Phasing follows [PRODUCT.md](../PRODUCT.md) §15. Status reflects reality, not intent. Architecture: [ARCHITECTURE.md](ARCHITECTURE.md). Decisions: [DECISIONS.md](DECISIONS.md). Evidence: [RESEARCH.md](RESEARCH.md).

## Status

| Phase | Scope | Status |
|---|---|---|
| 0 | Research and validation (engine, worker architecture, limits, licenses) | done |
| 0 | Architecture and decision documents | done |
| 1 | Runnable proof of concept, headless, real engine | code done; real-network checks open |
| 2 | Minimum viable product, graphical | in progress |
| 3 | Reliability and optimization | not started |
| 4 | Standalone operation | not started |
| 5 | Distribution and advanced features | not started |

**Milestone (end of Phase 2): a graphical Fortnite updater that works with the user's existing Heroic installation.** Nothing before it counts as product progress; nothing after it is allowed to compromise it.

## Phase 0 — Research and validation

Status: research done, documents written and committed (2026-12-07).

Deliverables:

- [x] Inspect upstream Legendary, Heroic's fork, Heroic and Rare.
- [x] Confirm the engine: Heroic 2.22.4 ships Legendary 0.21.1; the fork is commit-identical to upstream.
- [x] Confirm there is no rate limiter, no pause API and no JSON progress for install/update.
- [x] Record the stderr progress line shapes and worker architecture (`min(cpu*2, 16)` processes, shared-memory pool, one FileWorker).
- [x] Confirm resume semantics (per-file `<config>/tmp/<app>.resume`) and `installed.json.lock` behaviour.
- [x] Review licenses: Legendary GPL-3.0-or-later, Heroic GPL-3.0-only, Rare GPL-3.0-or-later.
- [x] Establish that no maintained out-of-the-box limiter exists (legendary #132, Heroic #4451/#5542).
- [x] RESEARCH.md written.
- [x] ARCHITECTURE.md, DECISIONS.md, ROADMAP.md reviewed (two oracle passes) and committed.

Exit criteria: every decision in [DECISIONS.md](DECISIONS.md) has a named alternative and a stated cost; every remaining unknown appears in RESEARCH.md as open.

## Phase 1 — Proof of concept

Status: code done (headless `edm-poc` CLI, 106 Rust tests at the Phase 1 commit). Real-network checks remain open: the Fortnite installation was already at 44.00, so a live throttled download with pause/resume and a mid-download limit change has not been exercised yet; the next available update (or a user-approved DLC) is needed. A real no-op `update Fortnite` through EDM completed with exit 0, proxy attached and 10 MB/s limit (2026-12-07).

Deliverables:

1. Cargo workspace with `src-tauri` (lib + `edm-cli` bin) and module skeleton per [ARCHITECTURE.md](ARCHITECTURE.md) §12.
2. `integrations/heroic.rs`: candidate search, validation, rejection reasons, manual override.
3. `engine/legendary.rs`: `--version` detection, capability probe from `install --help`, argv construction for `list-installed --json`, `info <app> --platform Windows --json`, `update <app> -y --skip-sdl`.
4. Minimal SQLite: `jobs` and `job_events` only, enough for orphan detection and measurement (history, settings stay out of the POC).
5. `downloads/supervisor.rs`: spawn in a new session from a long-lived thread, `SIGSTOP`/`SIGCONT`, the `SIGCONT -> SIGINT -> SIGTERM -> SIGKILL` ladder for cancel and quit (`SIGCONT` only when paused), group reaping, exit classification. `flock(LOCK_EX|LOCK_NB)` probe of `installed.json.lock` in preflight.
6. `metrics/`: stderr reader plus fixture-tested parser; `/proc` tree IO; 1 s sampling printed or streamed as JSON lines.
7. `proxy/`: CONNECT listener, bidirectional copy, global token bucket, live rate changes, per-job byte counters.
8. Recovery path: quit interrupts a job (resumable, not cancelled); transient failures route `RECOVERING` -> `QUEUED` for 3 attempts, permanent classes go straight to `FAILED`; orphan group detection at start, resume-file check, re-run of the same command.
9. A fake engine binary for tests that emits scripted stderr and honours argv, so no test touches the network.

Acceptance criteria:

- Detection prints the verified binary path, version `0.21.1` and config dir on the target machine, in under one second, with no hardcoded user path in the code.
- `list-installed --json` shows Fortnite with its installed version; update availability comes from `info <app> --platform Windows --json` compared against `installed.json`, and is shown only when actually determined, otherwise `unknown`.
- An update can be started only with `--allow-update` (feature flag `features.update`); without it the CLI refuses and says why.
- Metrics reach the output at 1 Hz with progress percent and byte counts; fields with no source are printed as `unavailable` with a reason, never as zero. `active tasks` is never labelled as a worker count; workers come from the process-group scan.
- Throttling holds the aggregate at 1, 5, 10 and 25 MB/s, at 64 KiB/s and at unlimited, with 16 workers and with 4 workers, within the tolerance below.
- Pause holds for 60 s with zero network bytes sampled, all group processes in state `T`, and resume continues without re-downloading finished files; cancel from `PAUSED` or `PAUSING` starts with `SIGCONT`, then `SIGINT`. Pause is reported only after the stability loop confirms every member is `T`; a member that will not stop within 2 s returns the job to `state_before_pause` with `PauseFailed`.
- Killing the engine group mid-download, then re-running the same command, recovers the job and completes it; no `legendary` process survives either the kill or the re-run.
- Quitting the CLI during a job sends `SIGINT`, interrupts the job as resumable, and leaves no frozen or orphaned worker. A job paused at quit stays `PAUSED`, and its next start reports "paused, process gone" and resumes by re-running.
- A forced transient failure retries at most 3 times through `RECOVERING`; the fourth failure ends `FAILED` with `retry_exhausted`, and a permanent class (auth, disk, config, permission, argv) never retries.
- Proxy overhead at unlimited is measured and recorded; under 5% at 25 MB/s or ADR-004 is triggered.

Proposed measurement tolerance (to be confirmed by the POC and then frozen in RESEARCH.md): steady state within ±12% of target for 5–25 MB/s, ±20% at 1 MB/s, ±25% at 64 KiB/s where the 1 s sampling granularity dominates, measured over 60 s after a 10 s ramp, on the target machine.

Verification:

```bash
cd src-tauri
cargo build --all-targets
cargo test                                  # parser, argv, state, bucket unit tests
cargo clippy --all-targets -- -D warnings

cargo run --bin edm-cli -- detect --json
cargo run --bin edm-cli -- games list-installed --json
cargo run --bin edm-cli -- games updates --json
cargo run --bin edm-cli -- update Fortnite --allow-update --dry-run
cargo run --bin edm-cli -- update Fortnite --allow-update --limit-mb 10 --metrics-json

# live checks while the previous command runs
pgrep -a legendary
ps -o pid,ppid,pgid,stat,cmd -g "$(pgrep -f 'legendary update' | head -1)"
watch -n1 'cat /proc/net/dev'               # independent cross-check of shaped rate
```

`--limit-mb` takes decimal MB/s (1e6 B/s). The CLI and UI print the unit, and Mbps (bits) is never used for a limit without an explicit label.

## Phase 2 — Minimum viable product

Status: in progress. Implemented: Tauri 2 shell with `tauri-plugin-single-instance`, strict CSP, Downloads/Library/Settings pages, full SQLite schema with migrations and `CHECK` constraints, single-active-job index (slot-owning states; QUEUED excluded), startup reconciliation, persistent queue with one active job, pause/resume/cancel controls, live bandwidth control, provenance-labelled metrics, sparklines, redacted diagnostics, and `--skip-dlcs` by default so updates never pull DLCs unexpectedly. 135 Rust tests, svelte-check clean, runtime verified in the real Tauri window. Open: queue UI runtime check, and the real-download walkthrough in PRODUCT.md §17 (needs an available update or a user-approved DLC).

Deliverables: Tauri 2 shell with `tauri-plugin-single-instance`, declared app permissions and a strict CSP; Downloads, Library and Settings pages (design owned by @designer) — no History page yet; full SQLite schema with migrations, `CHECK` constraints, the single-active-job partial index and reconciliation, with `history` and `job_events` kept as internal persistence only; persistent queue with one active job; pause/resume/cancel controls, including cancel from `PAUSED` and a quit confirmation that states the job is interrupted but resumable; bounded retry (3 attempts, 15/60/180 s, via `RECOVERING`; four executions at most); network and disk charts from real samples; bandwidth control with live adjustment, the `bandwidth.bypass_limiter` escape hatch and persisted preference; engine settings limited to probed flags; diagnostics page with redacted copyable report.

Acceptance criteria: the walkthrough in PRODUCT.md §17 succeeds end to end on the target machine, from a clean start with Heroic already installed, including a real Fortnite update, a limit change mid-download, a pause/resume, a cancel from pause, a quit and restart that resumes the job, and continued use of the updated installation through Heroic afterwards.

Verification: `cargo test`, `cargo clippy`, `pnpm build`, `cargo tauri build --debug`; then the §17 script run manually with screenshots and the job's `job_events` exported from SQLite as evidence. Live UI verification is @tester's, not a static check.

## Phase 3 — Reliability and optimization

Deliverables: retry refinement on top of the MVP's fixed 3-attempt policy (error classification, stall detection, jitter tuning), dynamic limit changes under load, resume after app crash and after quit, resource benchmarks (idle RAM/CPU, startup, throughput), expanded automated tests including a long-running soak, diagnostics export, log rotation.

Acceptance criteria: 24-hour soak with repeated pause/resume and limit changes completes without orphan processes or state divergence; idle targets from PRODUCT.md §13 are measured and either met or documented with the gap.

Verification: `cargo test --release`, soak script under `scripts/`, before/after numbers committed to RESEARCH.md.

## Phase 4 — Standalone operation

Deliverables: engine acquisition and update policy (ADR to be written), Epic authentication flow, owned-game discovery, new installs, import of existing installs, account logout, Heroic Flatpak support if the sandbox can be inspected safely. Heroic remains optional.

Acceptance criteria: a user with no Heroic install can install and update a game; an existing Heroic user can switch modes without duplicate downloads or lost authentication.

Verification: fresh-container install test, plus a mode-switch test against a seeded Heroic config.

## Phase 5 — Distribution and advanced features

Deliverables: AppImage and at least one native package, tray with minimize-to-tray, desktop notifications, download history UI (FR-08, exposing the internal `history` and `job_events`), scheduling (start windows, time-of-day limits), package metadata and licenses.

Acceptance criteria: packaged build runs on the target machine without missing runtime libraries (`appmenu-gtk-module`, `patchelf` resolved at build time), tray behaviour is explicit about interrupting downloads, and scheduling respects the global limiter.

Verification: `cargo tauri build`, run the AppImage on the target, `ldd` check on the packaged binary, package install/remove test.

## Test matrix

All engine interaction in tests uses recorded fixtures or the fake engine binary; no routine test performs a real game download (PRODUCT.md §16).

| Area | Level | Type | Notes |
|---|---|---|---|
| Engine detection | unit + integration | real binary, fake binary, absent binary, non-executable, wrong version | rejection reason asserted, not just failure |
| Argument generation | unit | table-driven | `install`/`update`/`verify` argv for each probed flag combination; no shell metacharacters |
| Configuration discovery | unit | fixtures of Heroic `config.json` and directory layouts | native, override, missing, Flatpak reported unsupported |
| Progress parsing | unit | recorded stderr fixtures | one fixture per captured session; unknown format must fail the test |
| State transitions | unit | exhaustive transition table | illegal transitions rejected; emitters asserted |
| Queue persistence | integration | real SQLite temp dir | reopen, reorder, crash mid-write |
| Rate limiter | unit + integration | synthetic local server | token math, burst, live change, unlimited bypass, progress at 64 KiB/s |
| Limiter acceptance | system | real engine, 1/5/10/25 MB/s, 64 KiB/s + unlimited | tolerance above; workers 4 vs 16 vs default |
| Cancellation | integration | fake engine ignoring SIGINT and SIGTERM; cancel during `PAUSING` | `SIGCONT` when paused or pausing, then `SIGINT` → grace → `SIGTERM` → `SIGKILL`; group gone; `cancel_confirmed` → `CANCELLED` |
| Quit / interrupt | integration | app shutdown during an active job, and during a pause | job interrupted as resumable; paused job gets `SIGCONT`; no frozen or orphaned worker |
| Worker cleanup | integration | fake engine forking children | no survivors after cancel, crash or app exit |
| Error recovery | integration | scripted failures (lock, disk, network, auth, permission, argv) | transient retries to exhaustion via `RECOVERING`; permanent classes never retry; `retry_exhausted` reached |
| Metrics calculation | unit | synthetic samples with known ground truth | average excludes pauses, peak is max 1 s sample, unavailable is not zero |

Fixture policy: files live in `tests/fixtures/legendary/<version>/<scenario>.stderr`, captured verbatim from real runs and sanitized of tokens and user paths before commit. A new Legendary version requires new fixtures before its support claim.

## Open items tracked outside this file

Proxy overhead at high rates, CDN behaviour under a long pause, exact Legendary exit-code semantics, and the 1 MB/s and 64 KiB/s fairness targets are open in [RESEARCH.md](RESEARCH.md). Heroic Flatpak is unsupported in the MVP and is revisited in Phase 4, not left as an open detection question.
