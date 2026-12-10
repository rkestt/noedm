# Architecture — NoedM

- Status: Phase 0 draft, not yet validated by implementation
- Scope: Heroic Companion Mode (MVP); Standalone Mode is deferred ([DECISIONS.md](DECISIONS.md), ADR-002)
- Requirements: [PRODUCT.md](../PRODUCT.md). Evidence and open questions: [RESEARCH.md](RESEARCH.md). Phasing: [ROADMAP.md](ROADMAP.md).

This document describes how NoedM meets PRODUCT.md §11 with the engine as it actually behaves (Legendary 0.21.1 as shipped by Heroic 2.22.4). Unverified statements are marked, and tracked in RESEARCH.md.

## 1. Goals and constraints

EDM is a Tauri 2 desktop application whose Rust backend owns one Legendary child process and makes it observable, controllable and rate-limited without touching Epic protocols. In the MVP it is a companion to an existing Heroic installation: it detects Heroic's bundled `legendary`, reuses Heroic's Legendary configuration directory, reads installed state from Legendary's JSON files, and drives install/update/verify through that binary. Bandwidth limiting, pause/resume and exact network accounting live in the Rust core because the engine provides none of them.

Hard constraints inherited from PRODUCT.md:

| Constraint | Source | Consequence |
|---|---|---|
| No mandatory root | §3, FR-05 | No `tc`, cgroup `net_cls`, eBPF or privileged helper |
| Not an HTTP downloader | FR-05 | Traffic is shaped in a byte-forwarding proxy, not re-implemented |
| One engine, one protocol | §6, §14 | Legendary performs every Epic request; EDM does not speak Epic APIs |
| No fabricated metrics | FR-04 | Every metric carries provenance and an explicit unavailable state |
| Engine state is not ours | §17 | EDM never writes `installed.json`, `user.json` or the resume file |
| No shell interpolation | §13 | Children are spawned from argv arrays only |
| Local-first, no telemetry | §3 | SQLite on disk; network egress only through the engine |
| GPL compatibility | §13, ADR-008 | GPL-3.0-or-later; no Heroic code copied |

## 2. Components

```text
┌───────────────────────────────────────────────────────────────┐
│ Svelte 5 UI (webview)                                         │
│ Downloads · Library · History · Settings · Diagnostics        │
└───────────────┬───────────────────────────────────────────────┘
                │ Tauri commands (invoke)      Tauri events (emit)
┌───────────────▼───────────────────────────────────────────────┐
│ Rust core (src-tauri/src)                                     │
│  commands/ · downloads/ (queue, state machine, supervisor)     │
│  metrics/ · proxy/ (CONNECT + token bucket)                    │
│  integrations/ (Heroic detection) · persistence/ (SQLite)      │
│  configuration/ · engine/ (Engine trait, LegendaryCli)         │
└───────────────┬───────────────────────────────────────────────┘
                │ argv array, env, stdio pipes, signals
┌───────────────▼───────────────────────────────────────────────┐
│ Legendary 0.21.1 child process (own session / process group)   │
│  N download worker processes + 1 FileWorker                    │
│  shared-memory segment pool · resume file · installed.json.lock│
└───────┬──────────────────────────────────────────┬────────────┘
        │ HTTPS through 127.0.0.1 proxy (optional) │ file IO
┌───────▼──────────────┐                 ┌─────────▼───────────┐
│ Epic CDN             │                 │ Local disk           │
└──────────────────────┘                 │ install dir · tmp/   │
                                         └──────────────────────┘
```

The UI renders; the core decides. The UI never infers progress or invents states (PRODUCT.md §10), never spawns processes, and never constructs CLI arguments.

## 3. Process model

Spawning rules, all enforced in `downloads/supervisor.rs`:

1. `Command::new(engine_path)` with an argv array; no shell, no concatenation, no globbing.
2. Environment inherited, then overridden: `LEGENDARY_CONFIG_PATH`. When the limiter is active, `HTTPS_PROXY`, `HTTP_PROXY`, `https_proxy`, `http_proxy`, `ALL_PROXY` and `all_proxy` all point at the relay as `http://edm:<token>@127.0.0.1:<port>`, and `NO_PROXY`/`no_proxy` are cleared so no child request can bypass it. Uppercase `HTTP_PROXY` is overwritten too: leaving it untouched would let a plain-HTTP request skip the relay. Proxy variables inherited from the environment are saved first and used as the relay's own upstream (chaining). `HOME`/`XDG_*` stay inherited.
3. `stdin` is the null device. `-y` answers confirmations; `-A <seconds>` is `--api-timeout`, not a prompt switch. An unexpected prompt reads EOF and fails the job instead of hanging.
4. `stdout` and `stderr` piped. stderr is read line by line on a blocking thread (progress is written there); stdout is drained and kept only for `--json` commands.
5. `pre_exec`: `setsid()` and `prctl(PR_SET_PDEATHSIG, SIGINT)`. The spawn runs on a dedicated long-lived thread, because the signal fires when the *spawning thread* dies; after `prctl` the child re-checks `getppid()` and exits at once if the expected parent is already gone.
6. Before parsing any output, the pgid and the child's `/proc/<pid>/stat` start time are persisted in the job row (pid-reuse guard).

Orphan prevention: `PR_SET_PDEATHSIG` is not inherited by the worker processes Legendary forks, so it protects only the direct child, and it is tied to the spawning thread rather than the process. The primary mechanism is explicit cleanup — terminate the whole group on app exit, including from a panic hook — plus a startup reconciliation pass: a recorded pgid still alive with a matching start time is an orphan group, is reported in Diagnostics, and is terminated (`SIGCONT` first, in case it is frozen, then `SIGTERM`, grace, `SIGKILL`). Closing the stderr pipe raises EPIPE inside Legendary and is not treated as a shutdown path.

Termination ladders, always sent to `-pgid`:

```text
cancel      SIGCONT (if PAUSED or PAUSING) -> SIGINT -> 5 s -> SIGTERM -> 2 s -> SIGKILL
app quit    SIGCONT (if PAUSED or PAUSING) -> SIGINT -> 5 s -> SIGTERM -> 2 s -> SIGKILL
orphan      SIGCONT -> SIGTERM -> 2 s -> SIGKILL             (startup; group may still be stopped)
```

Quitting EDM interrupts the job: it is resumable, not cancelled, and the close confirmation says so. SIGINT is the only cooperative signal — Legendary raises `KeyboardInterrupt` and flushes its resume file; SIGTERM has no handler in the engine and is only a fallback. A job that is `PAUSED` or `PAUSING` receives `SIGCONT` first, because some or all of its members are stopped and `SIGINT` would otherwise stay pending. A job that was `PAUSED` at quit stays `PAUSED` in the database; at next start it is shown as "paused, process gone" and resumes by re-running (`resume_restart`). After exit the supervisor confirms that no group member survives and stores `(exit_code, exit_signal)`, classified from recorded fixtures; numeric exit codes are not assumed.

## 4. Engine abstraction

PRODUCT.md §11 lists 14 operations. They split into one engine trait plus EDM-side control, because pause, resume and rate limiting have no engine API.

```rust
pub struct Capabilities {
    pub flags: FlagSet,                    // probed from `install --help`, cached per binary hash
    pub progress: ProgressSource,          // StderrLines | None
    pub pause: PauseMechanism,             // SignalStop (engine has no pause API)
    pub rate_limit: RateLimitMechanism,    // Proxy (engine has no limiter)
}

pub trait Engine: Send + Sync {
    fn detect(&self) -> Result<Option<EngineInfo>, EngineError>;   // path, version, config_dir
    fn authenticate(&self) -> Result<AuthStatus, EngineError>;
    fn list_games(&self) -> Result<Vec<Game>, EngineError>;         // owned library, --json
    fn list_installed(&self) -> Result<Vec<InstalledGame>, EngineError>;
    fn check_updates(&self) -> Result<Vec<UpdateInfo>, EngineError>; // `info <app> --json`
    fn plan(&self, req: &InstallRequest) -> Result<CommandSpec, EngineError>; // argv, no spawn
    fn build(&self, req: &VerifyRequest) -> Result<CommandSpec, EngineError>;
}

pub trait JobControl: Send + Sync {          // implemented by core, not the engine
    fn start(&self, job: JobId) -> Result<(), JobError>;
    fn pause(&self, job: JobId) -> Result<(), JobError>;            // SIGSTOP to the group
    fn resume(&self, job: JobId) -> Result<(), JobError>;           // SIGCONT
    fn cancel(&self, job: JobId) -> Result<(), JobError>;           // SIGINT -> SIGTERM -> SIGKILL
    fn set_bandwidth_limit(&self, limit: Option<u64>) -> Result<(), JobError>;
    fn status(&self, job: JobId) -> Result<JobSnapshot, JobError>;
}
```

`LegendaryCli` notes:

- `detect` runs `<binary> --version` and parses it permissively with one regex. The result is cached against `(path, mtime, size, sha256)` together with probed flags. An unrecognized version is marked "unverified": a compatibility warning appears and the stderr parser stays off unless the user opts in.
- Capability probing scans `install --help` and `update --help` for the verified flags: `--max-workers`, `--max-shared-memory`, `--dl-timeout`, `--skip-sdl`, `--install-tag`, `--preferred-cdn`, `--no-https`, `--base-path`, `--platform`, `--disable-patching`, `--ignore-free-space`, `--bind`, `-y`, `-A/--api-timeout <sec>`. A flag that is not found is not exposed in Settings.
- `check_updates` runs `legendary info <app> --platform Windows --json`, compares the returned version with the installed one from `installed.json`, and caches the result per app with an explicit refresh. Any failure yields `unknown`, never "up to date".
- `authenticate` reports whether a Heroic-provided session exists; Companion Mode never starts a login flow. `plan` is pure: it returns `CommandSpec { argv, env, cwd }` and performs no IO, so argv construction is unit-testable without spawning.
- `Game` and `InstalledGame` carry `artwork`, read from the Epic catalog snapshot already on disk at `<config>/assets.json`. The MVP fetches no artwork over the network; a missing asset renders a placeholder.
- All parsing sits behind `engine/output/` with fixtures in `tests/fixtures/legendary/`.

## 5. Job state machine

All job states from PRODUCT.md §10 except `IDLE`, which is modelled as the absence of an active job rather than a job state. Each job has one state; the backend is the only writer and the frontend renders what it receives.

| Event | From | To | Emitted by |
|---|---|---|---|
| `job_enqueued` | — | `QUEUED` | Queue manager |
| `job_started` | `QUEUED` | `PREPARING` | Queue manager (slot acquired) |
| `preflight_ok` | `PREPARING` | `ANALYZING` | Supervisor (argv valid, lock and disk probes passed, child alive) |
| `download_started` | `ANALYZING` | `DOWNLOADING` | Metrics (first parsed progress line) |
| `download_complete` | `DOWNLOADING` | `PATCHING` | Metrics (patch marker; fixture-gated, reserved) |
| `patch_complete` | `PATCHING` | `VERIFYING` | Metrics (verify marker; fixture-gated, reserved) |
| `job_succeeded` | `PREPARING`…`VERIFYING`, `PAUSING` | `COMPLETED` | Supervisor (exit 0; parsed final verdict recorded when available) |
| `pause_requested` | `PREPARING`…`VERIFYING` | `PAUSING` | State machine (command accepted) |
| `pause_confirmed` | `PAUSING` | `PAUSED` | Supervisor (SIGSTOP delivered; 2 s stability loop rescanning members until all are `T`; `state_before_pause` persisted) |
| `resume_confirmed` | `PAUSED` | `state_before_pause` | Supervisor (SIGCONT delivered, traffic resumes) |
| `resume_restart` | `PAUSED` | `QUEUED` | Queue manager (recorded process gone; same argv re-run) |
| `cancel_requested` | `PREPARING`…`VERIFYING`, `PAUSING`, `PAUSED` | unchanged | State machine (sets `cancel_pending`; state does not change) |
| `cancel_confirmed` | `PREPARING`…`VERIFYING`, `PAUSING`, `PAUSED` | `CANCELLED` | Supervisor (ladder complete, group gone) |
| `job_cancelled` | `QUEUED` | `CANCELLED` | Queue manager (job removed from the queue) |
| `child_failed_permanent` | `PREPARING`…`VERIFYING`, `PAUSING` | `FAILED` | Supervisor (non-zero exit, unexpected kill, permanent class) |
| `transient_failed` | `PREPARING`…`VERIFYING`, `PAUSING` | `RECOVERING` | Supervisor (transient class, attempts remain) |
| `startup_gap` | `PREPARING`…`VERIFYING`, `PAUSING` | `RECOVERING` | Persistence (recorded process gone) |
| `recovery_resumed` | `RECOVERING` | `QUEUED` | Queue manager (resume file present, attempt scheduled) |
| `retry_exhausted` | `RECOVERING` | `FAILED` | Queue manager (attempt limit reached) |

Rules:

- Illegal transitions are rejected and logged with the event name; the job keeps its state.
- `RECOVERING` is entered only by reconciliation of a job whose process is gone, or by retry scheduling, never by the UI. `PAUSED` never becomes `RECOVERING`: a paused row found without a live process is resumed by re-running it (`resume_restart`). Terminal states are final; a retry increments `attempt` on the same row.
- `PAUSING` exists because SIGSTOP is asynchronous: the job is not `PAUSED` until every group member is stopped. `pause_confirmed` runs a 2 s stability loop — SIGSTOP the group, rescan members, repeat until all are `T`. On timeout the job reverts to its persisted `state_before_pause` and reports `PauseFailed`; it never stays in `PAUSING`.
- PRODUCT.md §10 has no cancelling state. `cancel_requested` records intent and sets `cancel_pending` without changing the state, so it is accepted from `PREPARING`…`VERIFYING`, `PAUSING` and `PAUSED`; `cancel_confirmed` is what moves the job to `CANCELLED` once the ladder has run and the group is gone. A `QUEUED` job has no process, so removal is a direct `job_cancelled`.
- `PATCHING` and `VERIFYING` are reserved: emitted only when a recorded fixture proves the corresponding marker. In the MVP a job normally goes `DOWNLOADING` -> `COMPLETED` on `job_succeeded`. `COMPLETED` with `verdict = unknown` is a real success (exit 0), never a fabricated verification.
- Permanent classes never retry: auth, disk space, config/lock, permission, invalid argv. Transient classes (network, CDN 5xx, timeout) go through `RECOVERING` while attempts remain; when the limit is already reached, `transient_failed` targets `FAILED` and is recorded as `retry_exhausted` so history stays truthful.
- A `PAUSED` job whose process has disappeared (external kill, or quit while paused) is not a failure and is not moved: it stays `PAUSED`, the UI shows "paused, process gone", and resuming re-runs the command (`resume_restart`).
- Phase changes require evidence. If the engine stops emitting recognizable lines the job stays where it is and progress becomes unavailable; it never advances on a timer.
- Application quit leaves an active job non-terminal with `interrupt_reason = app_quit`: at next start the process is gone, so it follows `startup_gap` -> `RECOVERING` -> `QUEUED` and resumes from the resume file. A job that was `PAUSED` at quit keeps `PAUSED` and follows `resume_restart`, which is why `startup_gap` excludes it. Quit is never recorded as `CANCELLED`.

## 6. Metrics pipeline

Three sources merged at a 1 s tick:

| Source | Provides | Provenance | Limits |
|---|---|---|---|
| stderr parser | percent, downloaded/written MiB, cache usage, active tasks, ETA, engine speeds | `engine_reported` | Log-line formats; version-gated; breaks if wording changes |
| Proxy counters | exact tunneled bytes in/out per job | `measured` | Blind to traffic that bypasses the proxy |
| `/proc` scan (by pgrp) | tree `read_bytes`/`write_bytes`, member count | `approximate` | Membership scan per tick; bytes of workers exiting between ticks are lost |

Verified stderr shapes: `= Progress: NN.NN% (n/total)`, ` - Downloaded: X MiB, Written: Y MiB`, ` - Cache usage: X MiB, active tasks: N`, ` + Download - X MiB/s (raw) / Y MiB/s (decompressed)`, ` + Disk - X MiB/s (write) / Y MiB/s (read)`, `ETA: HH:MM:SS`. The parser is version-gated and fixture-tested; a fixture that stops parsing is a test failure, not a warning.

Field policy:

- Network speed and bytes: proxy counters when attached, otherwise engine-reported. The two are never averaged.
- Disk rate: `/proc` tree IO, labelled approximate. Progress accounting uses the engine's `Written:` value, which counts application bytes.
- `active tasks: N` from stderr keeps that label and is never shown as a worker count. Worker count is the number of processes in the job's pgid minus the group leader, from a `/proc/*/stat` field-5 (`pgrp`) scan, refreshed each tick; unavailable when the scan fails.
- `/proc` aggregation caches the member list per tick and rescans immediately when membership changes. A worker that exits between two ticks takes its unread bytes with it, hence `approximate`.
- Peak is the maximum 1 s proxy sample; average is `bytes_total / active_elapsed`, with paused time excluded. Unavailable is a value: `Option<f64>` plus a reason (`no_proxy`, `parse_failed`, `proc_unreadable`, `engine_silent`), shown in the UI and Diagnostics.
- Units: settings accept MB/s (decimal, 1e6 B/s) and KB/s; Legendary reports MiB. The UI always prints its unit, and Mbps is never shown without an explicit "bits" label (FR-05).

Flow: reader threads push lines and byte deltas into a channel; the 1 s aggregator updates a ring buffer (300 samples, 5 minutes) and the job summary; a 500 ms coalescing emitter sends `download://metrics`, so the UI updates at 2 Hz regardless of sampling. History stores aggregates only.

## 7. Bandwidth limiter

Topology: the core listens on `127.0.0.1:0`, reads the bound port, and injects it into the child environment as `http://edm:<token>@127.0.0.1:<port>` through `HTTPS_PROXY`, `HTTP_PROXY`, `https_proxy`, `http_proxy`, `ALL_PROXY` and `all_proxy`; all point at the same relay. `<token>` is random per run from the OS CSPRNG, never persisted, and checked against `Proxy-Authorization`, so another local process cannot borrow the relay. No root, no iptables, no TLS interception: the proxy answers `CONNECT host:port` and splices bytes in both directions.

```text
capacity C  = rate * 0.25 s                     (burst ≈ 250 ms)
refill      = one thread, every 20 ms: tokens += rate * dt, capped at C
request(n)  = n = min(deficit, 16 KiB, max(C, 1)); granted only if tokens >= n
wait        = deficit / rate, clamped to [1 ms, 50 ms], then re-check
```

The `max(C, 1)` clamp makes progress unconditional: a request can never exceed the capacity, tokens reach 1 for any `rate > 0`, and the 20 ms refill thread bounds the wait. Tested at 1 MB/s and at 64 KiB/s, where `C` is 16 KiB.

- One bucket per job, shared by every tunnel, so worker count cannot multiply the limit (FR-05, §16).
- Upstream chaining: inherited `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` values are saved and the relay CONNECTs through them, including any credentials in the URL. A corporate proxy therefore still sees the CDN host and byte counts, and EDM still enforces the bucket. Because `NO_PROXY` is cleared for the child, a user who must keep their own proxy bypass rules untouched disables the limiter with `bandwidth.bypass_limiter` and loses exact byte accounting.
- Live updates: `rate` is an `AtomicU64` in bytes/s. `set_bandwidth_limit` swaps it, recomputes `C`, and clamps tokens down if `C` shrank. Consumers re-read `rate` after each wait; the 50 ms wait cap bounds how long a raise takes to apply.
- Fairness: a tunnel asks for at most 16 KiB per grant and holds no second grant until those bytes are written; waiters park on one condition variable woken in FIFO order by the refiller. 16 KiB reads keep syscall overhead low while shaping smoothly at 1 MB/s. Fairness is best-effort FIFO; rotation time is approximately `workers × 16 KiB / rate`, so 16 workers at 1 MB/s rotate in about 250 ms. Measured in Phase 1 at 1 MB/s with 16 workers; unmeasured until then.
- Unlimited: the bucket is skipped on a fast path (copy with counters, no sleeps). `proxy.disabled = true` removes the proxy entirely; accounting then falls back to engine-reported bytes. Default keeps the proxy attached so counters stay exact, and its overhead is measured (ADR-003).
- Counters cover tunneled bytes only, per direction and per job. Local disk IO and patch processing are not throttled; they fall only because fewer bytes arrive. Plain-HTTP absolute-form requests are not proxied in the MVP (501): CDN traffic is HTTPS, so `--no-https` is not exposed while a limit is active. Open: confirm no CDN path issues plain HTTP.

## 8. Queue and persistence

SQLite (WAL, `busy_timeout`) in the app data directory. Legendary's files are never written.

```sql
CREATE TABLE jobs (
  id TEXT PRIMARY KEY,                 -- uuid v7
  app_name TEXT NOT NULL,              -- epic app name, e.g. Fortnite
  display_name TEXT,
  operation TEXT NOT NULL,             -- install | update | verify | repair
  state TEXT NOT NULL                 -- §5
        CHECK (state IN ('QUEUED','PREPARING','ANALYZING','DOWNLOADING','PATCHING',
                         'VERIFYING','PAUSING','PAUSED','COMPLETED','FAILED',
                         'CANCELLED','RECOVERING')),
  state_before_pause TEXT,             -- restored on resume
  attempt INTEGER NOT NULL DEFAULT 0,
  priority INTEGER NOT NULL DEFAULT 0,
  engine_path TEXT NOT NULL,
  config_dir TEXT NOT NULL,
  install_dir TEXT,
  argv_json TEXT NOT NULL,             -- exactly what was executed
  pgid INTEGER,                        -- session/pgid of the child
  child_start_ticks INTEGER,           -- /proc/<pid>/stat field 22, pid-reuse guard
  limit_bytes_per_s INTEGER,           -- NULL = unlimited
  created_at INTEGER NOT NULL, started_at INTEGER, finished_at INTEGER,  -- unix ms
  exit_code INTEGER, exit_signal INTEGER, error_class TEXT,
  interrupt_reason TEXT                -- app_quit | crash | null
);
-- one active (slot-owning) job, enforced by the database (FR-03);
-- QUEUED rows are many, so they are excluded from the predicate
CREATE UNIQUE INDEX jobs_single_active ON jobs((1))
  WHERE state IN ('PREPARING','ANALYZING','DOWNLOADING','PATCHING',
                  'VERIFYING','PAUSING','PAUSED');

CREATE TABLE job_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
  at INTEGER NOT NULL,                 -- unix ms
  kind TEXT NOT NULL,                  -- transition | log | error | metric_summary
  payload TEXT                         -- JSON, secrets redacted
);
CREATE INDEX job_events_job ON job_events(job_id, at);

CREATE TABLE history (                 -- denormalized; survives job pruning
  job_id TEXT PRIMARY KEY, app_name TEXT NOT NULL, operation TEXT NOT NULL,
  started_at INTEGER NOT NULL, finished_at INTEGER,
  bytes_total INTEGER, avg_bytes_per_s INTEGER, peak_bytes_per_s INTEGER,
  final_state TEXT NOT NULL, error_class TEXT
);

CREATE TABLE settings (
  key TEXT PRIMARY KEY,                -- download.*, bandwidth.*, ui.*
  value TEXT NOT NULL,                 -- JSON
  updated_at INTEGER NOT NULL
);
```

- Migrations are forward-only, versioned with `PRAGMA user_version`, applied at startup in a transaction. A database newer than the binary refuses to start rather than corrupt.
- Crash recovery: on startup every non-terminal job is reconciled. A live pgid with a matching start time is an orphan group and is terminated; a dead or reused pgid moves an active job to `RECOVERING`, where the queue chooses between re-running the same command (resume file present) and `FAILED`. A `PAUSING` row is treated as an active job (`startup_gap`), since a stop was in flight; a `PAUSED` row is never moved and resumes by re-running (`resume_restart`).
- State changes and their events are written in one transaction, so `job_events` always explains a job's state. One active job (FR-03): the queue has a single slot required by `job_started`, and the partial unique index above enforces it even if the code is wrong; parallel jobs need a new ADR and a concurrency test.
- Single instance: `tauri-plugin-single-instance` (with a Unix-socket fallback) rejects a second process. On Wayland/mango a running window cannot be raised from outside — the compositor offers no activation request EDM can rely on — so the second launch exits with a message instead of pretending to focus the first. The file/SQLite lock protects the queue slot; it cannot and does not focus a window.
- All timestamps are integer Unix milliseconds. `history` and `job_events` are internal persistence in Phase 2; the History UI (FR-08) ships in Phase 5.
- Retention: history is user-deletable; per-job logs are capped (last N events plus all transitions).

## 9. Heroic detection

Detection is a scored search, never a hardcoded path. Precedence: EDM manual override, then Heroic's `settings.altLegendaryBin`, then native candidates. Flatpak is reported as unsupported, not searched.

| Target | Candidate (verified unless marked) | Notes |
|---|---|---|
| Legendary, native | `/usr/lib/heroic-games-launcher/app.asar.unpacked/build/bin/x64/linux/legendary` | Verified; Heroic 2.22.4 bundles Legendary 0.21.1 |
| Legendary, native alt | `/opt/Heroic/resources/app.asar.unpacked/build/bin/x64/linux/legendary` | Unverified layout; probe only |
| Config, native | `~/.config/heroic/legendaryConfig/legendary` (honours `XDG_CONFIG_HOME`) | Verified; the `LEGENDARY_CONFIG_PATH` of the reference command |
| User override | EDM settings `engine.binaryPath` / `engine.configDir` | Always wins; validated like any candidate |

A candidate is accepted only if it is a regular executable file, not world-writable, `--version` parses, and the config directory contains Legendary's expected state files and is writable. Rejected candidates appear in Diagnostics with the reason and are never used. The accepted `(path, version, config_dir)` triple is shown in Settings before the first job and stored with every job.

Heroic Flatpak is unsupported in the MVP. The host cannot validate an engine inside the sandbox, and Flatpak remaps `HOME`/`XDG_*`, so the engine's install paths and config would diverge from what EDM sees. Detection reports it as unsupported with that reason and does not offer it as a candidate.

Sharing a config with Heroic is the main hazard: Legendary holds `installed.json.lock` for the whole operation, and EDM's single-instance rule plus foreign-process check (ADR-010) prevent a second EDM job. Heroic cannot be locked out, so a detected Heroic window warns and blocks mutating jobs until the user confirms.

## 10. Security

- No shell: argv arrays only; advanced user arguments are parsed into a token list, never concatenated. No sudo, polkit or setuid helper: a missing capability is documented, never escalated.
- Path validation: engine binary and config dir must be absolute, canonicalized, existing, owned by the user or root, and not world-writable. Install paths are checked for symlink escape. The engine's sha256 is recorded and shown in Diagnostics.
- Redaction: stderr and `job_events` pass a redactor that strips bearer tokens, `Authorization` headers and known Legendary token shapes. Redaction happens at write time, so exported logs cannot leak.
- IPC surface: app commands are declared under `src-tauri/permissions/` and referenced from capabilities, because capability files alone do not gate application commands. `app.security.csp` is set to a strict policy; no filesystem, shell or HTTP plugin in the MVP. The frontend never receives tokens, cookies or paths it did not request.
- Proxy: loopback only, `CONNECT` only, per-run `edm:<token>` credentials, refuses malformed targets and non-CONNECT methods, closes idle tunnels. It must never be reachable from the LAN.

## 11. Error handling and recovery

| Situation | Detection | Response |
|---|---|---|
| Engine missing or invalid | detection probe fails | `EngineUnavailable`; Library read-only; Settings points at the fix |
| Foreign engine running | `/proc` scan for `legendary` with the same config path | Refuse to start; explain in the UI |
| Lock contention | `flock(LOCK_EX\|LOCK_NB)` probe on `installed.json.lock` returns `EWOULDBLOCK` | `ConfigLocked`; no retry storm |
| Insufficient disk | engine free-space check (or EDM preflight) fails | `DiskSpace`; no retry; user action |
| Network interruption | non-zero exit with connection errors in the tail | Bounded retry (below) |
| Pause too long | resume re-run fails at the network layer | Re-run; saved chunks are reused, expired connections are not (ADR-006) |
| App crash | startup reconciliation finds a live or dead pgid | Kill orphans; job to `RECOVERING`, then re-run |
| Corrupt manifest/config | engine error output | `EngineConfig`; Diagnostics only, no auto-repair |

Retry policy, at EDM level and never inside Legendary: the MVP ships a bounded retry of 3 attempts — four executions at most — with 15 s, 60 s and 180 s backoff plus jitter, only for transient classes (network, CDN 5xx, timeout). A transient failure routes through `RECOVERING` (§5); permanent classes (auth, disk space, config/lock, permission, invalid argv) go straight to `FAILED` and are never retried. Phase 3 refines classification and adds stall detection. A retry re-executes the identical argv and relies on `<config>/tmp/<app>.resume`; the resume file is per-file, so a partially transferred file restarts from zero and the UI says so.

Preflight before every mutating job checks: verified engine, writable config and install dirs, free space, no other EDM job, no foreign engine on the same config. The lock check opens `<config>/installed.json.lock` and attempts `flock(LOCK_EX | LOCK_NB)`, releasing immediately on success; `EWOULDBLOCK` means a live engine holds it (`ConfigLocked`). The file's existence proves nothing: it is permanent.

## 12. Module layout

Follows PRODUCT.md §12 with two earned additions: `proxy/` (ADR-003) and `engine/output/` (ADR-005).

```text
src-tauri/src/
├── main.rs  lib.rs  error.rs     bootstrap, single-instance guard, error taxonomy
├── engine/        trait, legendary.rs (detect/plan/list/version gate),
│                  argv.rs (pure, unit-tested), capabilities.rs, output/ (parsers)
├── downloads/     queue.rs (slot, ordering), state.rs (transitions),
│                  supervisor.rs (spawn, signals, reaping, pgid bookkeeping)
├── metrics/       aggregator (1 s tick, provenance), stderr.rs, proc_io.rs, ring.rs
├── proxy/         listener (CONNECT parsing), tunnel (copy, 16 KiB), bucket
├── integrations/  heroic.rs (detection, rejection reasons), flatpak.rs
├── persistence/   db.rs (WAL, pragmas), migrations.rs, recovery.rs
├── configuration/ settings.rs (typed over the settings table), features.rs
└── commands/      one module per command group, DTOs only

src/
├── routes/        Downloads, Library, History, Settings
├── components/    UI primitives, charts, status badges
├── stores/        job state mirror, metrics series, settings
├── services/      typed invoke wrappers, event listeners
└── types/         DTOs mirrored from Rust
```

App command permissions live in `src-tauri/permissions/` and are referenced by the capability files there. No `engines/` vendoring in the MVP (ADR-002); that directory stays empty until Standalone Mode.

## 13. Non-goals

Inherited from PRODUCT.md §14 and binding here: no Wine/Proton management, no compatibility configuration, no game launching as a primary feature, no achievements, friends, social features or overlays, no storefront replication or purchasing, no anti-cheat or DRM modification, no new Epic protocol implementation, no cloud accounts, no subscriptions. Corollaries: EDM does not implement HTTP downloads, does not patch Legendary in the MVP, does not run a privileged network shaper, does not manage game processes after an update, and does not become a general-purpose launcher.
