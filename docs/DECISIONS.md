# Decisions — NoedM

Architecture Decision Records for NoedM. One decision per record, immutable once accepted; a reversal is a new ADR that supersedes the old one.

Status values: `Accepted`, `Accepted (fallback)`, `Superseded`, `Open`.
Architecture context: [ARCHITECTURE.md](ARCHITECTURE.md). Phasing: [ROADMAP.md](ROADMAP.md). Evidence: [RESEARCH.md](RESEARCH.md).

| ID | Decision | Status |
|---|---|---|
| [ADR-001](#adr-001--engine-integration) | Invoke the system Heroic-bundled Legendary binary as a subprocess | Accepted |
| [ADR-002](#adr-002--engine-bundling-deferred-to-standalone-mode) | Engine bundling deferred; MVP depends on a detected Heroic install | Accepted |
| [ADR-003](#adr-003--bandwidth-limiting-through-a-local-connect-proxy) | Bandwidth limiting through a local CONNECT proxy in the Rust core | Accepted |
| [ADR-004](#adr-004--minimal-legendary-fork-as-fallback) | Minimal Legendary fork only if the proxy misses target or CDNs misbehave | Accepted (fallback) |
| [ADR-005](#adr-005--progress-and-metrics-sources) | Version-gated stderr parser plus proxy counters and `/proc` IO | Accepted |
| [ADR-006](#adr-006--pause-resume-cancel-semantics) | SIGSTOP/SIGCONT pause, SIGINT-first cancel ladder | Accepted |
| [ADR-007](#adr-007--persistence-and-engine-state-ownership) | SQLite for EDM state; Legendary files are read-only snapshots | Accepted |
| [ADR-008](#adr-008--licensing) | EDM is GPL-3.0-or-later; no Heroic code copied | Accepted |
| [ADR-009](#adr-009--application-stack) | Tauri 2 + Rust core + Svelte 5/TypeScript + Tailwind + shadcn-svelte | Accepted |
| [ADR-010](#adr-010--concurrency-control) | Single instance, no foreign engine, one active job | Accepted |

## ADR-001 — Engine integration

**Status:** Accepted

### Context

Heroic 2.22.4 ships Legendary 0.21.1 at `/usr/lib/heroic-games-launcher/app.asar.unpacked/build/bin/x64/linux/legendary`. Heroic's Legendary fork is commit-identical to upstream: there are no fork-specific features to depend on. The reference command in PRODUCT.md §7.1 runs that binary with `LEGENDARY_CONFIG_PATH=$HOME/.config/heroic/legendaryConfig/legendary` and works on the target machine. Legendary is a Python application; EDM's core is Rust.

### Decision

EDM invokes the detected Legendary binary as a child process, passing an argv array and an environment that sets `LEGENDARY_CONFIG_PATH`. EDM does not import Legendary as a Python library, does not embed a Python interpreter, and does not modify the binary. All engine interaction goes through the `Engine` trait ([ARCHITECTURE.md](ARCHITECTURE.md) §4).

### Consequences

- The engine is exactly the one Heroic uses, so authentication, install state and install directories are shared without translation.
- No Python toolchain dependency for EDM; the engine's Python environment is Heroic's concern.
- Control is limited to process-level tools: signals, environment, and the CLI. Pause, rate limiting and progress are therefore EDM-side (ADR-003, ADR-005, ADR-006).
- Engine bugs and CLI output format changes affect EDM; a version gate and fixtures contain the blast radius.
- The binary path is a runtime dependency that must be detected and validated, not assumed.

### Rejected alternatives

- **Import Legendary as a Python library and call its API:** would require embedding Python and would couple EDM to internal, unstable module structure; the library exposes no progress API for install/update anyway.
- **Fork Legendary for the MVP:** highest maintenance and licensing cost, and unnecessary while the CLI suffices (ADR-004 keeps it as a fallback).
- **Reimplement the download protocol in Rust:** violates PRODUCT.md §6/§14 and would need continuous reverse-engineering of Epic's changes.
- **Drive Heroic's IPC:** undocumented, version-fragile, and would make EDM depend on Heroic's launcher internals rather than on the engine.

## ADR-002 — Engine bundling deferred to Standalone Mode

**Status:** Accepted

### Context

Heroic Companion Mode is the first supported mode (PRODUCT.md §7.1) and the MVP acceptance criteria (§17) assume an existing Heroic installation. Shipping a Legendary binary inside EDM raises questions that are not needed to validate the product: which build, how it is authenticated, where its config lives, and how updates to it are verified. EDM also has no signing or distribution pipeline yet.

### Decision

The MVP does not bundle an engine. It depends on a detected Heroic installation (Heroic Companion Mode) and on the user's existing Legendary configuration. Bundling or independently managing a Legendary build is deferred to Standalone Mode (Phase 4).

### Consequences

- MVP scope stays testable: one engine, one config, one authentication already working.
- Users without Heroic cannot use EDM yet; this is stated in the UI, not hidden.
- Detection and validation (ARCHITECTURE.md §9) become load-bearing and must fail loudly and specifically.
- Standalone Mode will need its own ADR covering engine provenance, updates, authentication and config migration.

### Rejected alternatives

- **Bundle Legendary from day one:** adds distribution, update and licensing work before the download experience is proven.
- **Download Legendary at first run:** auto-fetching and executing a binary is a supply-chain risk and needs signature verification EDM does not have.
- **Require a system-wide Legendary (`pipx`/distro package):** excludes the actual target users, who have Heroic.

## ADR-003 — Bandwidth limiting through a local CONNECT proxy

**Status:** Accepted

### Context

Legendary 0.21.1 has no rate limiter and no API to add one at runtime. Workers are `min(cpu*2, 16)` separate processes sharing a pool of shared-memory segments, with one FileWorker; in-process shaping (trickle and similar `LD_PRELOAD` approaches) cannot follow state across forked workers. `tc`, cgroup `net_cls` and eBPF shaping need root and act interface-wide, which conflicts with PRODUCT.md §3 and FR-05. No maintained off-the-shelf implementation exists: legendary issue #132 is open since 2020, Heroic issues #4451 and #5542 are open, and reducing workers is explicitly not acceptable as a limit (FR-05). Requests sessions honour `HTTPS_PROXY` by default (`trust_env`). PRODUCT.md FR-05 also states that EDM must not become a separate HTTP downloader merely to add a limiter.

### Decision

The Rust core runs a local HTTP `CONNECT` proxy on `127.0.0.1` with an ephemeral port. The port is injected into the child environment as `HTTPS_PROXY`, `HTTP_PROXY`, `https_proxy`, `http_proxy`, `ALL_PROXY` and `all_proxy` — uppercase `HTTP_PROXY` included, so a plain-HTTP request cannot bypass the relay — in a URL that carries per-run random credentials (`http://edm:<token>@127.0.0.1:<port>`), so other local processes cannot use the relay. `NO_PROXY` and its lowercase variant are cleared for the child while the limiter is active. Any proxy variables inherited from the environment are saved and used as the relay's upstream (chaining), so EDM works behind a corporate proxy. All tunnels share one global token bucket. The rate is live-adjustable through atomic state, changed from the UI without restarting the job. No root, no TLS interception, no certificate injection: the proxy forwards bytes and counts them.

### Consequences

- The limit is global by construction: one bucket for all worker connections, so worker count cannot multiply it.
- Works with any number of forked workers, because the constraint is on the socket traffic, not on process memory.
- Requires measuring proxy overhead against the PRODUCT.md §13 target of at least 95% of baseline throughput (target under 5% at 25 MB/s). This is the main risk of the ADR and the trigger for ADR-004.
- The proxy must correctly implement `CONNECT` (including target parsing, error responses and half-close), must count bytes per job, must not buffer whole bodies, and must bind loopback only.
- Disk IO and patch processing are untouched; they are only indirectly reduced by fewer arriving bytes.
- Traffic that bypasses the proxy loses exact network accounting and falls back to engine-reported bytes. The settings escape hatch `bandwidth.bypass_limiter` exists for users whose corporate proxy rules must not be overridden; it sacrifices both the limit and exact counting for that job.
- Behind a corporate proxy, the chain adds a second hop and the outer proxy sees CDN hostnames and byte counts. Proxy credentials are read from the inherited URL and never logged.
- Plain-HTTP absolute-form proxying is out of MVP scope; Epic CDN traffic is HTTPS.

### Rejected alternatives

- **`tc` + IFB:** needs root, shapes the whole interface (affects other apps), and cannot attribute traffic to one job.
- **The same via cgroup `net_cls`/`net_prio`:** still needs privilege to configure, and Linux cgroup network shaping is branchy and poorly supported on desktop systems.
- **eBPF/socket filter shaping:** privileged attach, kernel-version sensitivity, high complexity for a desktop app.
- **`trickle` / `LD_PRELOAD` shim:** per-process accounting; Legendary's workers are forked processes and each would get its own limit, so the aggregate multiplies with worker count.
- **Reduce `--max-workers` to slow the download:** not equivalent to a bandwidth limit, explicitly forbidden by FR-05, and non-linear in practice.
- **Fork Legendary and add a shared bucket in-engine:** deferred, not rejected forever (ADR-004).

## ADR-004 — Minimal Legendary fork as fallback

**Status:** Accepted (fallback, not implemented)

### Context

ADR-003 puts the limiter outside the engine. That is the lowest-risk design, but it has two failure modes: proxy overhead above the 5% target at high rates, and CDNs that behave badly with a tunnelling proxy (unusual TLS behaviour, connection reuse patterns, or traffic that ignores `HTTPS_PROXY`). Legendary is an actively used Python codebase with a small worker layer and a per-process shared-memory pool, so a minimal patch is technically feasible.

### Decision

Only if the proxy either exceeds the overhead target or proves incompatible with the CDN in practice, EDM maintains a minimal Legendary fork that adds (a) a global token bucket shared across worker processes and (b) a control socket for live rate changes. The fork stays a patch set on upstream, rebased per release, never a divergent product. Triggering this ADR requires the measurements from Phase 1 to be recorded in RESEARCH.md first.

### Consequences

- GPL-3.0-or-later obligations apply to the fork and to distribution of the modified engine: source availability, notices, and a written offer where required.
- EDM gains a build and release burden: Python packaging, patched wheel or vendored source, version tracking against upstream.
- In-engine shaping would remove proxy overhead and allow phase-aware limiting (no shaping during patch application).
- Heroic compatibility must be preserved: the fork would share Heroic's config and install state, so behaviour must remain identical outside the limiter.

### Rejected alternatives

- **Fork first, measure later:** pays the full maintenance and licensing cost before the cheap design is disproven.
- **Fork and diverge into a full download manager:** contradicts PRODUCT.md §6 and §18 rule 6 (minimize modifications to upstream).
- **Ask upstream for a limiter and wait:** no committed timeline (issue #132 open since 2020); EDM cannot ship on that dependency.

## ADR-005 — Progress and metrics sources

**Status:** Accepted

### Context

Legendary has no JSON progress for `install`/`update`. Progress is log lines on stderr, emitted about once per second, with verified shapes: `= Progress: NN.NN% (n/total)`, ` - Downloaded: X MiB, Written: Y MiB`, ` - Cache usage: X MiB, active tasks: N`, ` + Download - X MiB/s (raw) / Y MiB/s (decompressed)`, ` + Disk - X MiB/s (write) / Y MiB/s (read)`, `ETA: HH:MM:SS`. The proxy (ADR-003) observes exact network bytes. The process tree observes disk IO through `/proc`.

### Decision

Three sources, each with declared provenance:

1. A version-gated stderr parser, with one recorded fixture per captured engine session. Unknown versions are marked unverified and parsing is not silently enabled.
2. Proxy byte counters for exact network bytes and network rate, authoritative when the proxy is attached.
3. `/proc/<pgid>` process-tree IO (`read_bytes`/`write_bytes`) for disk activity, labelled approximate.

Metrics are never fabricated. A missing value is emitted as unavailable with a reason. Engine-reported speeds and proxy-measured speeds are never mixed or averaged.

### Consequences

- Progress parsing is the most fragile part of the system and is treated as such: fixtures, version gate, and a parser failure that is visible in Diagnostics instead of a silent stall.
- Proxy counters become the primary network metric, which ties metric quality to ADR-003 being active.
- `/proc` IO is block-layer, so page-cache hits under-report; the UI says "approximate" rather than presenting a precise-looking wrong number.
- Disk write progress uses the engine's `Written:` value, since it counts application-level bytes, while disk *rate* uses `/proc`.
- The stderr field `active tasks: N` is surfaced as "active tasks", never as a worker count; workers are counted from process-group membership and marked unavailable when that scan fails.
- New Legendary versions require a fixture capture and a parser review before EDM claims support.

### Rejected alternatives

- **Scrape speeds from stderr only:** the engine lines are rounded MiB/s and mix raw and decompressed values; they cannot support peak/average claims or limiter verification.
- **Estimate network from progress deltas:** at 1 s granularity and with CDN bursts this produces fabricated-looking numbers.
- **Patch Legendary now to emit JSON events:** sensible later, but deferred with ADR-004; the fork exists only if it earns its cost.
- **Read `installed.json` mtimes as progress:** gives no byte-level data.

## ADR-006 — Pause, resume, cancel semantics

**Status:** Accepted

### Context

Legendary has no pause API. Only `SIGINT` raises `KeyboardInterrupt` and runs cooperative cleanup; there is no `SIGTERM` handler at all, so `SIGTERM` also kills without cleanup. Termination must therefore be explicit and `SIGINT`-first. Heroic implements pause as SIGTERM plus `pkill`, and its own source calls that hacky and dangerous; resume re-runs the install. Legendary's resume support is per-file: state lives in `<config>/tmp/<app>.resume`, and files interrupted mid-transfer restart from zero. `installed.json.lock` is held for the whole operation.

### Decision

- **Pause:** `SIGSTOP` to the whole process group (negative pgid), so the main process and all worker processes stop together. The state before pausing is persisted; the job is `PAUSED` only after a 2 s stability loop (SIGSTOP, rescan members, repeat) confirms every member is stopped. On timeout it reverts to `state_before_pause` and reports `PauseFailed`.
- **Resume:** `SIGCONT` to the same group and restore the persisted `state_before_pause`. No restart, no re-download of in-flight data.
- **Cancel:** `SIGCONT` first if the job is `PAUSED` or `PAUSING` (part of the group may already be stopped, and `SIGINT` would stay pending), then `SIGINT`, 5 s grace, `SIGTERM`, 2 s grace, `SIGKILL` — all to the group. `SIGINT` is the only signal that triggers cooperative cleanup and a resume-file flush; `SIGTERM` and `SIGKILL` are fallbacks. Verify the group is gone before reporting `CANCELLED`.
- **Application quit:** the same ladder as cancel, but the outcome is an interrupted, resumable job (`interrupt_reason = app_quit`), not a cancellation. A paused job gets `SIGCONT` before termination so no worker stays frozen after reparenting.
- **Restart after cancellation, crash, quit, or unrecoverable pause:** re-run the same install/update argv and rely on the resume file.

### Consequences

- Pause is cheap and lossless in the short term: no data is discarded and no connection is torn down by EDM.
- A long pause can let CDN connections expire while saved chunks remain on disk. Resume then fails at the network layer and the job must re-run; the UI documents this and Diagnostics shows the failure class instead of pretending the pause was free. Open: measure the practical timeout per CDN in Phase 1.
- SIGSTOP on the group freezes workers mid-write but not local filesystem writes already in flight; no torn files are expected because the FileWorker's write is a single call per chunk, but this is verified by the interruption-recovery test, not assumed.
- Cancel and pause differ in user intent and in state (`CANCELLED` vs `PAUSED`), which is exactly the distinction FR-02 requires.
- Orphan groups from a crashed EDM are handled by reconciliation, not by hoping a signal propagated: startup sends `SIGCONT` (a paused group is still stopped), `SIGTERM`, then `SIGKILL` (ARCHITECTURE.md §3).
- Quit is not cancel: closing the app interrupts a job that can be resumed, and the close confirmation states that. No job is silently destroyed, and no `PAUSED` job is left frozen and reparented. A job paused at quit stays `PAUSED` with no process and is resumed by re-running (`resume_restart`), not promoted to `RECOVERING`.

### Rejected alternatives

- **Heroic's SIGTERM-as-pause:** destroys the process without cleanup, forces a resume re-run, and loses in-flight data; Heroic itself labels it dangerous. SIGINT is used instead, and only for termination, never for pause.
- **Pause by suspending only the main process:** workers keep downloading; the limit and progress become incoherent.
- **Pause by dropping the proxy (connection reset):** turns a pause into a network error and can trigger engine-level retry logic.
- **SIGKILL for cancel:** leaves no chance for the engine to flush its resume state.

## ADR-007 — Persistence and engine state ownership

**Status:** Accepted

### Context

EDM needs a persistent queue, job events and history (FR-03, FR-08) that survive crashes. Legendary owns `installed.json`, `user.json`, the resume file and `installed.json.lock`, and Heroic reads the same files. Two writers to engine state would corrupt installs or lose authentication.

### Decision

SQLite stores all EDM state: jobs, job_events, history, settings. Legendary's files are treated as read-only snapshots, re-read when needed and never written by EDM. Mutations of engine state happen only through Legendary itself, which holds its own `installed.json.lock` for the operation. EDM touches that lock only as a transient non-blocking probe (`flock(LOCK_EX|LOCK_NB)`, released immediately) and never holds it during a job. Concurrent mutations are prevented by refusing a second job and refusing to start while a foreign engine runs on the same config (ADR-010).

### Consequences

- Clear ownership: EDM can be deleted without damaging the Heroic/Legendary installation.
- EDM's view of installed games can be stale between reads; the UI shows a refresh action and reads after each completed job.
- Crash recovery is EDM's problem for its own tables (reconciliation) and Legendary's problem for its own files (resume file), with no shared transaction.
- Schema migrations are forward-only; a newer database version causes a refusal to start rather than silent corruption. A `CHECK` on `state` and a partial unique index enforce valid states and the single active job in the database, not only in Rust.
- `history` and `job_events` are internal persistence until Phase 5, when the History UI exposes them.
- History is denormalized so it survives pruning of job rows.

### Rejected alternatives

- **Write `installed.json` from EDM:** races with Legendary and Heroic, and the format is engine-owned.
- **JSON files for the queue:** no transactions, no partial-write safety, no query for history.
- **Reuse Legendary's config file for settings:** mixes user settings with engine state and breaks under engine upgrades.
- **Hold `installed.json.lock` for a job's duration:** duplicates engine semantics EDM does not fully know, and a stale lock becomes EDM's bug. A released probe is as much as EDM needs.

## ADR-008 — Licensing

**Status:** Accepted

### Context

Legendary is GPL-3.0-or-later, Heroic is GPL-3.0-only, Rare is GPL-3.0-or-later. EDM links no engine code (ADR-001), but it may read Heroic's configuration layout and may later fork Legendary (ADR-004). PRODUCT.md §6 requires license review before copying or modifying third-party code.

### Decision

EDM is licensed GPL-3.0-or-later. No Heroic source code is copied into EDM: Heroic is GPL-3.0-only, and incorporating its code would make EDM GPL-3.0-only, removing the "or later" option and constraining future combination. Any Legendary-derived code (only under ADR-004) stays GPL-3.0-or-later with upstream notices preserved. Third-party Rust and JavaScript dependencies must be license-compatible; the dependency audit is part of the release checklist.

### Consequences

- EDM can be distributed under GPL-3.0-or-later and can combine with Legendary-derived code.
- Heroic's implementation remains a reference to study, not a source to copy; behaviour is reimplemented from observation and documented formats.
- Distributing EDM requires source availability and notices; AppImage and native packages must carry the license and third-party notices.
- If a GPL-3.0-only dependency ever becomes necessary, it is a new ADR with an explicit scope decision.

### Rejected alternatives

- **GPL-3.0-only to match Heroic:** forecloses future compatibility and gains nothing.
- **Permissive license for EDM:** incompatible with linking or shipping GPL engine code (ADR-004) and with the project's stated open-source intent.
- **Copy Heroic's pause/limiter code:** the code is GPL-3.0-only and its pause is explicitly described as hacky; the license cost buys nothing.

## ADR-009 — Application stack

**Status:** Accepted

### Context

PRODUCT.md §5 proposes Tauri 2, Rust, Svelte + TypeScript, Tailwind, shadcn-svelte and SQLite, and allows alternatives with measurable advantages. The target machine has Rust 1.98.1, Node 26.13.1, pnpm 10.28.0, webkit2gtk-4.1 and Wayland (mango). Missing: `tauri-cli`, `appmenu-gtk-module`, `patchelf`.

### Decision

Tauri 2 with a Rust core, Svelte 5 + TypeScript, Tailwind CSS and shadcn-svelte, one application window. Tray integration, notifications and close-to-tray behaviour are deferred to Phase 5. SQLite via `rusqlite` (WAL). The frontend never talks to Legendary.

### Consequences

- Small binary and memory footprint relative to Electron, matching the under-150 MB idle target.
- Rust and TypeScript share one DTO boundary; types are mirrored and drift is caught by tests that compare generated bindings against Rust structs.
- webkit2gtk-4.1 is present, so rendering is viable on the target; Wayland-specific window behaviour is validated in Phase 2.
- `tauri-cli`, `appmenu-gtk-module` and `patchelf` must be installed before Phase 2 packaging; their absence blocks bundling, not development of the core.
- shadcn-svelte components are copied into the repo, so styling stays local and auditable; the design system is @designer's concern, not this ADR's.
- Tauri 2 app commands are declared under `src-tauri/permissions/` and referenced by capabilities; capability files alone do not gate app commands. A strict `app.security.csp` is part of the shell.

### Rejected alternatives

- **Electron:** heavier runtime and memory, no advantage for a process-supervising utility; PRODUCT.md §5 asks to avoid it.
- **egui/iced pure-Rust UI:** smaller stack but weaker for the dense data UI (graphs, tables, accessibility) the product requires.
- **GTK4 + Rust:** viable on Linux, but narrower component ecosystem and more custom work for the chart-heavy Downloads page.
- **Server + browser UI:** extra runtime and IPC surface, conflicts with "local-first, no background services".

## ADR-010 — Concurrency control

**Status:** Accepted

### Context

Legendary holds `installed.json.lock` for the duration of an operation, and its resume/state files are per config directory, not per job. Two concurrent mutating operations on the same config can corrupt install state. Heroic may also be running and mutating the same files. FR-03 allows only one active installation or update initially.

### Decision

- EDM runs as a single instance via `tauri-plugin-single-instance`, with a Unix-socket fallback; the SQLite file and its lock stay the authority for the queue slot. A second launch exits with a message instead of starting a second core.
- A job is refused if a foreign `legendary` process is detected running against the same `LEGENDARY_CONFIG_PATH` (best-effort `/proc` scan of command line and environment).
- One active job at a time in the MVP: the queue holds a single execution slot; other jobs wait in `QUEUED`.

### Consequences

- The failure mode is "refuse with an explanation", never "two writers".
- The foreign-process check is heuristic: Flatpak-sandboxed processes, renamed binaries and different config paths can hide from it, and a process that starts after the check is not seen. The consequences of a missed detection are mitigated by Legendary's own lock, which surfaces as a classified `ConfigLocked` error.
- Parallel downloads are a deliberate later change that needs its own ADR and a concurrency test, not a configuration flag.
- On Wayland/mango a running window cannot be raised from another process, so "focus the existing window" is not a behaviour EDM claims: the second launch exits and says the app is already running. The file lock protects the slot; it cannot focus a window.
- Single instance means the queue is the only scheduler; there is no second window competing for the slot.

### Rejected alternatives

- **Allow parallel jobs with per-job staging:** Legendary's lock is per config, so this needs one config per job, which breaks install discovery and Heroic compatibility.
- **Serialize only at the engine, not at EDM:** the UI would queue work it cannot run, and state would race.
- **Detect Heroic via a desktop-file/lock heuristic and trust it:** Heroic exposes no lock; `/proc` inspection is the only available signal and is treated as advisory.
- **Ask the user to close Heroic manually and assume they did:** still leaves the second-EDM-instance case unsolved.
