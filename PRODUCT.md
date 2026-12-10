# NoedM (Not Original Epic Download Manager)

**Product Requirements Document**

- Version: 0.1.0
- Status: Initial development
- Target platform: Linux
- License: Open source, subject to dependency license compatibility
- Product type: Standalone desktop download manager

---

## 1. Product vision

NoedM is a lightweight, dedicated desktop download manager for Epic Games titles, built around the Legendary download engine.

NoedM is not intended to compete with Heroic Games Launcher or replace traditional game launchers. Its purpose is to provide a superior download, installation, and update experience, inspired by Steam's download manager and traditional dedicated download management software.

The application should prioritize performance, reliability, observability, and granular user control.

**One product, one responsibility: managing Epic Games downloads exceptionally well.**

## 2. Problem statement

Existing Epic Games launchers on Linux do not always provide sufficient control over the download experience.

Common limitations include:

- Inconsistent download performance.
- Limited control over download bandwidth.
- Insufficient visibility into network and disk activity.
- Limited control over download workers and resource usage.
- Lack of advanced download scheduling.
- Limited access to underlying Legendary configuration options.
- Download management being coupled with unrelated launcher functionality.

Legendary already provides a capable download engine, but interacting with it through a terminal is inconvenient for everyday usage.

NoedM should bridge this gap.

## 3. Product principles

- Download-first, not launcher-first.
- Reuse proven infrastructure instead of reinventing it.
- Lightweight and resource-efficient.
- No unnecessary background services.
- No mandatory root privileges.
- No telemetry by default.
- No paid APIs or external subscriptions.
- Local-first architecture.
- Transparent download behavior.
- Safe interruption and recovery.
- Modern, responsive desktop interface.
- Linux-native integration.

## 4. Target users

- Linux users who download games from Epic Games.
- Existing Heroic users dissatisfied with its download management.
- Users who need precise bandwidth control.
- Users with limited or shared internet connections.
- Power users who want granular control over Legendary.
- Users who prefer dedicated applications over all-in-one launchers.

## 5. Technical stack

### Recommended stack

| Layer | Technology |
|---|---|
| Desktop framework | Tauri 2 |
| Backend | Rust |
| Frontend | Svelte + TypeScript |
| Styling | Tailwind CSS |
| UI components | shadcn-svelte |
| Download engine | Legendary |
| Persistence | SQLite or lightweight local storage |
| IPC | Tauri commands and events |
| Distribution | AppImage and native Linux packages |

This stack is a proposed baseline, not an absolute requirement.

The implementing agent may propose alternatives if they provide measurable advantages in performance, maintainability, compatibility, or implementation simplicity.

Avoid Electron unless there is a compelling technical justification.

## 6. Existing projects and references

Research the following repositories before implementing core functionality:

- https://github.com/legendary-gl/legendary
- https://github.com/Heroic-Games-Launcher/legendary
- https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher
- https://github.com/RareDevs/Rare

Use these projects to understand:

- Epic Games authentication.
- Download and installation architecture.
- Manifest processing.
- Chunk downloads.
- Download worker management.
- Patch application.
- Progress reporting.
- Resume mechanisms.
- Selective Download (SDL).
- Heroic integration.
- Existing limitations and potential improvements.

Do not rewrite Epic Games protocols or download infrastructure unless strictly necessary.

Review dependency licenses before copying, modifying, or distributing third-party code.

## 7. Operating modes

### 7.1 Heroic Companion Mode

This should be the first supported operating mode.

NoedM should automatically detect existing Heroic installations and reuse their Legendary environment where possible.

Reference environment from the initial target machine:

```bash
LEGENDARY_CONFIG_PATH=$HOME/.config/heroic/legendaryConfig/legendary \
/usr/lib/heroic-games-launcher/app.asar.unpacked/build/bin/x64/linux/legendary \
update Fortnite -y --skip-sdl
```

This command is known to work in the initial target environment.

NoedM should reproduce its functionality through a graphical interface.

Requirements:

- Automatically detect Legendary binaries.
- Detect Heroic configuration directories.
- Support custom executable and configuration paths.
- Detect native and Flatpak installations where accessible.
- Reuse existing Epic authentication when supported.
- Discover installed games.
- Preserve existing installation directories.
- Allow users to update games without opening Heroic.
- Preserve compatibility with Heroic.
- Prevent unsafe concurrent modifications.

The reference paths must not be hardcoded into production logic.

If sharing authentication or configuration is unsafe, investigate alternative integration strategies.

### 7.2 Standalone Mode

NoedM should eventually operate independently of Heroic.

Requirements:

- Bundled or independently managed Legendary engine.
- Epic Games authentication.
- Owned games discovery.
- Game installation.
- Game updates.
- Installation verification.
- Existing installation import.
- Custom installation directories.
- Account logout.

Standalone Mode is not required for the initial MVP.

## 8. Functional requirements

### FR-01 — Game discovery

NoedM must display installed games and, when supported, the user's owned Epic Games library.

Each game should expose:

- Display name.
- Application identifier.
- Cover artwork.
- Installed version.
- Available version.
- Installation directory.
- Installation size.
- Update availability.

Use structured engine output whenever available.

### FR-02 — Download management

The application must support:

- Game installation.
- Game updates.
- Game verification and repair.
- Download cancellation.
- Safe interruption.
- Download resumption when supported.
- Error recovery.
- Automatic retries.

The user must never need to open a terminal for ordinary download operations.

Distinguish between temporary interruption and destructive cancellation.

### FR-03 — Download queue

Implement a persistent download queue.

Features:

- Add and remove jobs.
- Reorder jobs.
- Pause and resume jobs.
- Prioritize a specific download.
- Automatically start the next job.
- Persist queue state across application restarts.
- Recover interrupted jobs.

Initially, allow only one active installation or update at a time.

Parallel download jobs may be introduced later if proven safe and useful.

### FR-04 — Real-time download metrics

Display the following metrics whenever reliably available:

- Current network download speed.
- Average download speed.
- Peak download speed.
- Downloaded bytes.
- Total network download size.
- Installation progress.
- Estimated remaining time.
- Disk read speed.
- Disk write speed.
- Active download workers.
- Current download phase.

Distinguish network downloads from disk writes and patch processing.

Do not report fabricated metrics.

When data is unavailable, explicitly indicate that it is unavailable.

### FR-05 — Bandwidth limiting

Precise bandwidth control is a core product feature.

Requirements:

- Unlimited download mode.
- Configurable maximum download speed.
- Support for KB/s and MB/s.
- Clear distinction between MB/s and Mbps.
- Global bandwidth limit across all download workers.
- Ability to modify the limit during an active download.
- Persistent user preferences.
- No mandatory root privileges.

Reducing the number of workers is not equivalent to bandwidth limiting and must not be presented as such.

Investigate the selected Legendary implementation before designing a new limiter.

If no suitable native limiter exists, prefer implementing a shared rate-limiting mechanism inside the download engine.

Potential implementation:

- Shared token bucket.
- Aggregate accounting across worker processes.
- Runtime configuration updates through structured IPC.
- Bounded bursts.
- Fair resource distribution.

Do not implement a separate HTTP downloader merely to introduce bandwidth limiting.

The rate limiter should not unnecessarily throttle local patching or disk operations.

### FR-06 — Advanced download configuration

Expose relevant supported Legendary options through the GUI.

Potential settings:

- Maximum download workers.
- Maximum shared memory usage.
- Selective Download options.
- CDN selection, when supported.
- Download timeout.
- Retry configuration.
- Engine-specific advanced arguments.

Include a user-friendly equivalent of:

```bash
--skip-sdl
```

Only expose flags verified against the selected Legendary version.

Provide sensible defaults for non-technical users.

### FR-07 — Download scheduling

Post-MVP functionality:

- Scheduled download start.
- Scheduled bandwidth limits.
- Different bandwidth limits by time of day.
- Automatic overnight updates.
- Temporary unlimited speed.
- Automatic pause outside allowed download windows.

### FR-08 — Download history

Maintain a local history containing:

- Game name.
- Operation type.
- Start and completion timestamps.
- Total downloaded data.
- Average speed.
- Final status.
- Relevant errors.

History should be removable by the user.

### FR-09 — System integration

Support:

- System tray.
- Desktop notifications.
- Minimize to tray.
- Background downloads while the application is running.
- Configurable close behavior.
- Native desktop entry.

The application should clearly communicate whether closing it will interrupt an active download.

### FR-10 — Diagnostics

Provide a dedicated diagnostics interface.

Features:

- Engine version.
- Detected installations.
- Active configuration path.
- Current operation.
- Download logs.
- Error details.
- Copyable diagnostic information.

Authentication tokens and other secrets must be redacted.

Raw logs should be available without becoming the primary user interface.

## 9. User interface requirements

The interface should take inspiration from Steam's download manager, modern desktop applications, and dedicated download management software.

Avoid generic dashboard templates and unnecessary visual elements.

The interface should feel like a native utility, not a website embedded in a desktop window.

### Main navigation

- Downloads
- Library
- History
- Settings

### Downloads page

This is the primary application screen.

Include:

- Real-time network activity graph.
- Real-time disk activity graph.
- Current download speed.
- Peak speed.
- Configurable bandwidth limit.
- Currently active download.
- Progress bar.
- Downloaded and remaining data.
- Estimated remaining time.
- Current operation phase.
- Pause, resume, and cancel controls.
- Upcoming download queue.

The network graph should display actual collected metrics.

Graphs should remain responsive without causing excessive CPU or memory usage.

### Library page

Include:

- Installed games.
- Available updates.
- Search.
- Game artwork.
- Installation status.
- Installation and update actions.
- Game-specific download configuration.

Do not prioritize game launching.

### History page

Display previous download operations and their results.

Allow users to inspect errors and retry failed operations.

### Settings page

Organize settings into:

- General
- Download
- Bandwidth
- Engine
- Integrations
- Storage
- Advanced

### Visual design direction

- Dark mode as the initial default.
- Compact but readable information density.
- Neutral surfaces.
- Restrained accent colors.
- Clear typography hierarchy.
- Consistent spacing.
- Functional animations only.
- Minimal visual clutter.
- Keyboard navigation.
- Accessible contrast.
- Responsive desktop layout.

Avoid excessive gradients, oversized rounded cards, decorative icons, and unnecessary marketing-style elements.

## 10. Download lifecycle

Model download operations through an explicit state machine.

Suggested states:

```text
IDLE
QUEUED
PREPARING
ANALYZING
DOWNLOADING
PATCHING
VERIFYING
PAUSING
PAUSED
COMPLETED
FAILED
CANCELLED
RECOVERING
```

Validate these states against the selected engine's actual behavior.

Every transition must be explicit, observable, and handled safely.

The frontend must not independently invent or infer critical download states.

The backend should be the source of truth.

## 11. System architecture

```text
┌──────────────────────────────────┐
│          Svelte Frontend         │
│                                  │
│ Downloads / Library / Settings   │
└────────────────┬─────────────────┘
                 │
          Tauri Commands
           Typed Events
                 │
┌────────────────▼─────────────────┐
│             Rust Core            │
│                                  │
│ Queue Manager                    │
│ Download State Machine           │
│ Process Supervisor               │
│ Metrics Collector                │
│ Configuration Manager            │
│ Heroic Integration               │
│ Persistence                      │
└────────────────┬─────────────────┘
                 │
         Engine Abstraction
                 │
┌────────────────▼─────────────────┐
│         Legendary Engine         │
│                                  │
│ Authentication                   │
│ Manifest Processing              │
│ Download Workers                 │
│ Bandwidth Control                │
│ Patching / Verification          │
└───────────┬──────────────┬───────┘
            │              │
         Epic CDN      Local Disk
```

### Engine abstraction

Legendary-specific behavior must be isolated behind a dedicated engine interface.

Conceptual operations:

```text
detect_engine()
authenticate()
list_games()
list_installed()
check_updates()
install()
update()
verify()
pause()
resume()
cancel()
set_bandwidth_limit()
get_status()
subscribe_to_events()
```

The exact interface must be derived from actual engine capabilities.

Do not tightly couple frontend components to Legendary CLI commands.

### Engine communication

Preferred communication mechanisms:

1. Existing structured engine output or interfaces.
2. Structured IPC or JSON events.
3. Version-aware CLI output parsing when necessary.

If maintaining a Legendary fork becomes necessary, consider adding a machine-readable event protocol.

Example event:

```json
{
  "type": "download_progress",
  "job_id": "job-001",
  "phase": "downloading",
  "downloaded_bytes": 1073741824,
  "total_bytes": 4294967296,
  "network_bytes_per_second": 12500000,
  "disk_write_bytes_per_second": 48000000,
  "active_workers": 8
}
```

The protocol should distinguish control messages, metrics, lifecycle events, and errors.

## 12. Suggested repository structure

```text
EpicDownloadManager/
├── PRODUCT.md
├── README.md
├── LICENSE
├── src/
│   ├── components/
│   ├── routes/
│   ├── stores/
│   ├── services/
│   └── types/
├── src-tauri/
│   ├── src/
│   │   ├── engine/
│   │   ├── downloads/
│   │   ├── integrations/
│   │   ├── metrics/
│   │   ├── persistence/
│   │   ├── configuration/
│   │   └── commands/
│   └── capabilities/
├── engines/
├── tests/
├── scripts/
└── docs/
    ├── ARCHITECTURE.md
    ├── RESEARCH.md
    ├── ROADMAP.md
    └── DECISIONS.md
```

Treat this structure as a starting point.

Avoid premature abstraction and unnecessary boilerplate.

## 13. Non-functional requirements

### Performance

- Low idle CPU usage.
- Low memory overhead.
- No unnecessary polling.
- Bounded metrics history.
- Responsive UI during downloads.
- Non-blocking backend operations.
- Efficient process communication.

Initial performance targets:

| Metric | Target |
|---|---|
| Idle RAM usage, excluding download engine | Under 150 MB |
| Idle CPU usage | Under 1% |
| Application startup | Under 2 seconds |
| Metrics refresh interval | 500–1000 ms |
| Unrestricted download throughput | At least 95% of baseline Legendary performance |

These are engineering targets, not verified benchmarks.

Measure them on the target machine and revise when justified.

### Reliability

- Recover from unexpected process termination.
- Preserve resumable download state.
- Handle network interruptions.
- Handle insufficient disk space.
- Handle permission failures.
- Handle expired authentication.
- Handle corrupted manifests or configuration.
- Prevent duplicate operations targeting the same installation.
- Avoid leaving orphaned worker processes.

### Security

- Never expose authentication tokens to the frontend unnecessarily.
- Never store credentials in plain-text application logs.
- Use minimal Tauri permissions.
- Validate command arguments.
- Avoid shell interpolation.
- Avoid unnecessary privileged operations.
- Respect existing file ownership and permissions.
- Restrict engine executable sources to trusted locations.

### Compatibility

Prioritize:

- Linux x86_64.
- Wayland.
- X11.
- Native Heroic installations.
- Heroic Flatpak installations, where technically possible.

Windows and macOS are outside the initial scope.

## 14. Explicit non-goals

NoedM should not implement:

- Wine or Proton management.
- Game compatibility configuration.
- Game launching as a primary feature.
- Achievements.
- Friends lists.
- Social features.
- Game overlays.
- Epic Games storefront replication.
- Game purchasing.
- Anti-cheat modifications.
- DRM bypasses.
- A new Epic Games protocol implementation.
- Mandatory cloud accounts.
- Subscription features.

These exclusions protect the product's scope.

## 15. Development roadmap

### Phase 0 — Research and validation

- Inspect the referenced repositories.
- Compare upstream Legendary with Heroic's fork.
- Identify existing bandwidth control functionality.
- Investigate worker architecture.
- Validate machine-readable output support.
- Investigate Heroic configuration compatibility.
- Determine safe pause, resume, and cancellation behavior.
- Review licensing.
- Identify technical risks.

Deliverables:

- RESEARCH.md
- ARCHITECTURE.md
- DECISIONS.md
- ROADMAP.md

### Phase 1 — Proof of concept

- Detect the local Heroic installation.
- Detect its Legendary executable.
- Read installed game information.
- Identify Fortnite.
- Check for updates.
- Execute an update through the backend.
- Collect real download metrics.
- Validate interruption and recovery.

Start with non-destructive tests and mocked processes.

Use live game updates only when appropriate.

### Phase 2 — Minimum viable product

- Tauri desktop application.
- Downloads page.
- Installed games library.
- Persistent download queue.
- Real-time progress.
- Network and disk metrics.
- Safe pause and resume.
- Cancellation.
- Basic error handling.
- Configurable engine options.
- Accurate bandwidth limiter.

### Phase 3 — Reliability and optimization

- Dynamic bandwidth adjustments.
- Automatic retry behavior.
- Improved recovery.
- Resource usage optimization.
- Structured diagnostics.
- Performance benchmarks.
- Expanded automated tests.

### Phase 4 — Standalone operation

- Independent Legendary engine management.
- Epic authentication.
- Owned game discovery.
- New game installations.
- Existing installation imports.
- Account management.

### Phase 5 — Distribution and advanced features

- AppImage.
- Native package distribution.
- System tray.
- Notifications.
- Download history.
- Scheduling.
- Additional Linux distribution support.

## 16. Testing strategy

Implement automated tests for:

- Engine detection.
- Argument generation.
- Configuration discovery.
- Download progress parsing.
- State transitions.
- Queue persistence.
- Rate limiter behavior.
- Cancellation.
- Worker process cleanup.
- Error recovery.
- Metrics calculation.

Use recorded engine output and mock subprocesses for repeatable tests.

Avoid requiring large real-world game downloads for routine automated testing.

### Bandwidth limiter acceptance tests

Test representative limits:

- 1 MB/s
- 5 MB/s
- 10 MB/s
- 25 MB/s
- Unlimited

Validate that:

- Aggregate throughput respects the configured limit within a documented tolerance.
- Increasing the number of workers does not multiply the global limit.
- Changing the limit during a download behaves correctly.
- Unlimited mode introduces minimal overhead.
- Interruption does not damage installation state.
- Disk processing is not incorrectly bandwidth-limited.

## 17. MVP acceptance criteria

The MVP is complete when a user with an existing Heroic installation can:

- Open NoedM.
- Automatically discover their Legendary environment.
- View their installed Epic Games titles.
- Select an available Fortnite update.
- Start the update without using a terminal.
- View actual download and installation progress.
- Monitor network and disk activity.
- Configure a real download bandwidth limit.
- Safely interrupt and resume the operation.
- Complete the update successfully.
- Continue using the updated installation through Heroic where applicable.

The application must not compromise existing authentication, configuration, or installed game data.

## 18. Instructions for the implementing AI agent

Act as the lead software engineer responsible for designing and implementing NoedM.

Follow these rules:

1. Treat this document as the product's primary source of truth.
2. Research actual upstream source code before making architectural assumptions.
3. Prefer existing, tested functionality over custom implementations.
4. Verify CLI flags and engine capabilities against the selected version.
5. Check whether a maintained implementation already provides bandwidth limiting before creating a fork.
6. Minimize modifications to upstream Legendary.
7. Document important architectural decisions and trade-offs.
8. Keep the application modular and maintainable.
9. Use typed interfaces and explicit state management.
10. Implement functionality incrementally.
11. Write tests alongside critical features.
12. Never fabricate download metrics or engine capabilities.
13. Do not silently introduce destructive operations.
14. Avoid unnecessary user questions when a reasonable, reversible engineering decision can be made autonomously.
15. Maintain a persistent development roadmap and update it as work progresses.
16. Do not stop after producing a research report. Continue toward implementation after validating the architecture.
17. Do not prioritize visual polish over download correctness.
18. Do not expand the product into a general-purpose game launcher.

Begin with Phase 0.

Investigate the existing ecosystem, determine the most appropriate Legendary implementation, document the architecture, and then proceed incrementally toward a functional MVP.

The first real milestone is a working graphical Fortnite updater compatible with the user's existing Heroic installation.

The final goal is a reliable, lightweight, standalone Epic Games download manager with significantly better download control and observability than existing alternatives.
