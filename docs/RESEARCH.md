# NoedM — Phase 0 Research

Evidence report for `PRODUCT.md` §15, Phase 0. Date of inspection: 2026-12-07.
All claims below are either verified against a local source clone, verified on the
target machine, or explicitly marked as unverified.

## Scope and method

Repositories inspected: `derrod/legendary` (upstream), `Heroic-Games-Launcher/legendary`
(Heroic fork), `Heroic-Games-Launcher/HeroicGamesLauncher`, and `RareDevs/Rare`.
Clones live under `/tmp/opencode/edm-research/`; the Heroic and Rare clones are
shallow, the upstream Legendary clone is not. The local machine was inspected
read-only: package database, Heroic/legendary binaries, Legendary config
directory, Heroic logs, and the process table. No download was started, stopped,
or reconfigured; a live `legendary update Fortnite` started by Heroic was running
and was not touched.

Citation basis: Legendary line numbers come from clone HEAD
`170964e75affc0c04be467ec2b12879376738ef5`; `git diff 0.21.1 HEAD -- legendary/`
is empty, so they also describe the installed 0.21.1 binary. Heroic line numbers
come from clone HEAD `2da1f0db2ac66ce8664112e5a57ed571c0987bdc`
(`package.json` version `3.0.0-beta.2`), which is newer than the installed
`2.22.4-2`; the "Heroic integration" section lists verified 2.22.4 anchors.

## Local target environment

| Item | Value |
|---|---|
| Distribution | CachyOS, kernel `7.3.7-2-cachyos-eac`; Wayland (`mango`, `wayland-0`) with Xwayland |
| Heroic package | `heroic-games-launcher 2.22.4-2` (pacman) |
| Legendary binary | `/usr/lib/heroic-games-launcher/app.asar.unpacked/build/bin/x64/linux/legendary` |
| Legendary version | `legendary version "0.21.1", codename "Lowlife"` |
| Python runtime | 3.14.10 (`/usr/bin/python3`), vendored deps under `~/.cache/legendary/vendored` (contains `Cryptodome`) |
| `LEGENDARY_CONFIG_PATH` | `$HOME/.config/heroic/legendaryConfig/legendary` |
| Config files present | `aliases.json`, `assets.json`, `config.ini`, `entitlements.json`, `installed.json`, `installed.json.lock` (0 bytes), `user.json`, `version.json`, plus `manifests/`, `metadata/`, `tmp/` |
| Machine | 12 CPUs, 15 GiB RAM, `enp7s0` at 1000 Mb/s (IPv4 + IPv6); `/mnt/HDDL` is ext4 with 453 G free |

Fortnite state, read from `installed.json`, `manifests/`, and Heroic's update log:

| Field | Value |
|---|---|
| Install path | `$HOME/Games/Fortnite` |
| Installed version | `++Fortnite+Release-43.11-CL-60803671-Windows` |
| Install size | 163,315,444,480 B = 152.10 GiB |
| Latest manifest on disk | `Fortnite_Windows_++Fortnite+Release-44.00-CL-61084164-Windows.manifest` |
| Update download size (last full run) | 24,826.47 MiB, 8.9% compression savings |
| Reusable data | 15,845.72 MiB chunks + 115,468.61 MiB unchanged/skipped |
| Progress denominator | 208,342 tasks in the first run; 206,769 after delta-manifest resume |
| Files left after tag filtering | 361 (first run), 220 (resumed run); `tmp/Fortnite.resume` is 31,475 bytes |

The live update process is `python3 .../legendary update Fortnite -y --skip-sdl`
(PID 19163), with 16 download workers (32 active tasks, the cap for 12 CPUs). It
holds `installed.json.lock`; a second instance cannot acquire it and exits with a
fatal error (`cli.py:846-849`, `lgndry.py:322-341`). The machine already has
traffic shaping configured: `tc qdisc show dev enp7s0` reports an `htb` root qdisc
with `sfq` classes and an `ingress` qdisc, and `ifb0` exists. Any future limiter
must not assume an empty qdisc tree.

## Legendary engine

### Version and fork

Both clones are at `170964e75affc0c04be467ec2b12879376738ef5` (2026-11-04).
`diff -rq` differs only in `.git/` metadata and `legendary/__pycache__/`; the
source trees are identical. Upstream tags include `0.21.0` and `0.21.1`; the
Heroic fork's newest tag is `0.20.34` (`56d439ed...` in both clones) and it has
no `0.21.x` tag. Consequence: no Heroic-specific engine feature, patch, or
progress hook exists to inherit; NoedM must use upstream Legendary plus its own
process supervision.

### Install pipeline

`cli.py:844 install_game` → `cli.py:991-1010 prepare_download` →
`core.py:1476-1702 prepare_download` → `downloader/mp/manager.py:31 DLManager`.
`run_analysis` (`manager.py:93`) builds the manifest comparison, applies
tag/prefix filters, reuses chunks from old files, and creates tasks/chunks
(`manager.py:119-449`). `run` (`manager.py:609`) starts the child process;
`run_real` (`manager.py:657`) allocates resources and workers.

### Worker scheduling and shared memory

- Default worker count: `max_workers = min(cpu_count() * 2, 16)` (`manager.py:52`);
  here 16, confirmed by the live process table.
- One `DLWorker` per worker (`manager.py:680-687`), one `FileWorker`
  (`manager.py:688-692`), three manager threads (`manager.py:712-714`), four
  queues (`manager.py:670-673`); active task cap is `max_workers * 2`
  (`manager.py:451-455`).
- One shared-memory block split into `biggest_chunk` segments (`manager.py:658-665`):
  workers decrypt chunks into segments, the writer reads them and writes files.
  Constructor default is 1 GiB (`manager.py:64`); CLI fallback is 2048 MiB
  (`core.py:1646`) while help still says 1 GiB (`cli.py:2827-2829`).
- Upgrade path: valid chunks in old files are patched locally; the rest becomes
  chunk tasks.

### Real install/update flags

Verified in `cli.py:2827-2891` (install parser) and `cli.py:2731-2739` (global
options). These exist and are accepted by `install`, `update`, and `repair`
unless noted.

| Group | Flags |
|---|---|
| Paths | `--base-path`, `--game-folder`, `--save-path`, `--prefix <path>` |
| Workers / memory | `--max-workers`, `--max-shared-memory` (MiB) |
| Manifests / CDN | `--manifest`, `--old-manifest`, `--delta-manifest`, `--base-url`, `--preferred-cdn`, `--no-https` |
| Behavior | `--force`, `--disable-patching`, `--download-only`, `--update-only`, `--repair`, `--repair-and-update`, `--ignore-free-space`, `--disable-delta-manifests`, `--platform <P>` |
| Selective download | `--install-tag`, `--exclude`, `--with-dlcs`, `--skip-dlcs`, `--reset-sdl`, `--skip-sdl`, `--disable-sdl` |
| Tuning / global | `--enable-reordering`, `--dl-timeout <sec>`, `--bind <IPs>`, `--dlm-debug`, `-y/--yes`, `-c/--config-file`, `-A/--api-timeout <sec>` |

Flags that do **not** exist: `--max-retries`, `--shared-memory`, `--no-shm`,
`--limit-rate`, `--proxy`. `--max-shared-memory` is the only memory knob, in MiB.

### Progress output

Output is plain log text, not a progress bar: no `tqdm`, `rich`, or equivalent
dependency (`pyproject.toml:8-12`). The manager logs every 1.0 s (`manager.py:33`,
loop at `manager.py:724-787`) in exactly these shapes (`manager.py:766-775`):

```text
= Progress: 40.02% (82740/206769), Running for 00:12:57, ETA: 00:19:25
 - Downloaded: 4861.31 MiB, Written: 12189.95 MiB
 - Cache usage: 56.00 MiB, active tasks: 32
 + Download - 8.00 MiB/s (raw) / 8.00 MiB/s (decompressed)
 + Disk - 6.53 MiB/s (write) / 0.00 MiB/s (read)
```

`Download` and `Disk` are separated from the value by a literal tab; the block
above renders it as a space.

The logger format is `[%(name)s] %(levelname)s: %(message)s` (`cli.py:54-57`); the
default handler writes to **stderr**. Human prompts use `print()` on stdout
(`cli.py:1056-1072`). Heroic feeds both streams to its parser (`launcher.ts:1853,
1868`), which is why mixed reading works there. Percentage is chunk-task based:
`processed_chunks / num_chunk_tasks * 100` (`manager.py:749`), not byte based.
Bytes are cumulative, rounded to two decimals in MiB. ETA comes from average
chunks/second since start (`manager.py:753-757`), so it reacts slowly and is
inaccurate after stalls.

### Machine-readable progress

None for install/update/repair. `UIUpdate` exists (`manager.py:778-783`,
`models/downloading.py:110-119`) and is pushed when `status_queue` is set, but the
CLI never passes `status_q` (`cli.py:991-1010`; the TODO at `cli.py:989` admits it).
`--json` exists for `launch`, `list`, `list-installed`, `list-files`, `status`,
`info`, `get-token`, `achievements` (`cli.py:2921-3111`), not for `install`,
`update`, `repair`, or `download`.

### Bandwidth limiting

None. There is no token bucket, throttle, rate configuration, or proxy flag. The
only network controls are `--bind`, `--preferred-cdn`, `--no-https`, `--base-url`.
`workers.py:47` creates `requests.session()`, which honors proxy environment
variables by default. `--max-workers` changes throughput coarsely; upstream
recommends it for that purpose (issue #132).

### Pause, cancel, resume, locking

- No pause API. SIGINT raises `KeyboardInterrupt` and runs cooperative cleanup
  (`manager.py:625-655`). No SIGTERM handler exists in `legendary/`: SIGTERM
  terminates without cleanup.
- Resume state is `<config>/tmp/<app>.resume` (`core.py:1611-1617`), appended per
  completed file (`manager.py:579-586`), validated against hashes and sizes next
  run (`manager.py:123-152`), deleted on success (`manager.py:812-816`).
  Granularity is whole files: an interrupted file restarts from its first chunk.
- `installed.json.lock` is acquired non-blocking and intentionally never released
  (`lgndry.py:120`, `lgndry.py:322-341`). `user.json` uses the locking
  `LockedJSONData` helper (`lfs/utils.py:169-192`, `lgndry.py:149-151`).
  `config.ini` has no lock, only an mtime backup guard (`lgndry.py:386-400`).

### Retry defect (upstream)

`workers.py:88` sets `tries = 0`; `workers.py:93-98` loops while
`tries < max_retries` with backoff, but `tries` is never incremented
(`workers.py:110-113`). A failing CDN URL retries forever, not seven times
(`workers.py:39`); EDM must enforce its own timeout.

### Config resolution and secrets

Order: `LEGENDARY_CONFIG_PATH` → `XDG_CONFIG_HOME/legendary` → `~/.config/legendary`
(`lgndry.py:26-31`); `-c/--config-file` overrides the file name. The refresh token
and session live in `user.json` there; treat the directory as sensitive.

### Licensing

Legendary is `GPL-3.0-or-later` (`pyproject.toml:19-20`). The vendored AES code
derives from MIT-licensed `boppreh/aes` and `bozhu/AES-Python`
(`utils/egl_crypt.py:1-7`). Calling the binary as a separate process avoids
linking questions; bundling or patching the engine triggers GPL obligations.

## Heroic integration

Heroic has a single choke point for engine calls: `runRunnerCommand`
(`library.ts:694-724`). It sets `LEGENDARY_CONFIG_PATH` only there
(`library.ts:700-708`), spawns with an environment that merges `process.env`
(`launcher.ts:1837-1839`), and resolves the binary from `settings.altLegendaryBin`
or the bundled path (`utils.ts:489-501`). Verified commands it issues:

- Install: `install <app> --platform <p> --base-path <path> --skip-dlcs -y`,
  plus optional `--max-workers N`, `--no-https`, and either `--skip-sdl` or
  repeated `--install-tag` (`games.ts:625-637`).
- Update: `update <app> -y --skip-sdl`, plus optional `--max-workers N`,
  `--no-https` (`games.ts:532-539`).
- Repair: `repair <app> -y --skip-sdl`, plus the same optional flags
  (`games.ts:813-820`). Info: `info <app> --json --platform <p>`
  (`library.ts:243-258`).

Heroic does not run `list-installed`; it reads `installed.json` directly
(`library.ts:139-164`). Progress comes from regexes over log text:
`Download size: ([\d.]+) MiB` (`games.ts:431`), `ETA: (\d\d:\d\d:\d\d)`
(`games.ts:447`), `Downloaded: (\S+.) MiB` (`games.ts:453`),
`Download\t- (\S+.) MiB` (`games.ts:460`), `Disk\t- (\S+.) MiB` (`games.ts:468`).
Percent comes from manifest `download_size` plus a cache estimate, not from the
engine's percentage (`games.ts:474-486`).

Pause is not a protocol feature. Heroic marks the queue paused, aborts the spawn
via `AbortController` (SIGTERM), then calls `killPattern` (`pkill -f`)
(`downloadqueue.ts:494-518`, `games.ts:1171-1177`); resume re-runs install/update.
Heroic's comments call the kill "very hacky" and "really dangerous"
(`utils.ts:277-280`). EDM must assume a SIGTERM'd engine dies without final state.

There is no bandwidth limiter in Heroic (`src/` has no rate-limit setting; only
UI throttling and `--max-workers`). Electron's single-instance lock
(`main.ts:346`) is the only concurrency guard. Heroic does not write
`installed.json` directly; mutations go through Legendary commands.

Paths: `~/.config/heroic` (`appFolder`, `constants/paths.ts:30`),
`legendaryConfig/legendary/`, `GamesConfig/` (`constants/paths.ts:36`); logs under
`~/.local/state/Heroic/logs` (`logger/paths.ts:12-57`). Flatpak remaps the home via
`XDG_DATA_HOME` (`constants/paths.ts:27`), so the config path becomes
`~/.var/app/com.heroicgameslauncher.hgl/config/heroic/legendaryConfig/legendary`
with no dedicated code branch.

Installed-release anchors (v2.22.4), verified from the tagged file:

| Construct | Clone HEAD 2da1f0d | v2.22.4 |
|---|---|---|
| `runRunnerCommand` | `library.ts:694` | `library.ts:684` |
| `commandToArgsArray` | `library.ts:840` | `library.ts:823` |
| `refreshInstalled` / `installed.json` | `library.ts:139` | `library.ts:131` |
| Progress regex block | `games.ts:426-486` | `games.ts:399-445` |
| Pause / stop | `downloadqueue.ts:494-518` | `downloadqueue.ts:257-277` |
| `getLegendaryBin` | `utils.ts:489` | `utils.ts:455` |

## Rare

Rare is Python 3 + PySide6, not Rust. It does not fork the engine; it subclasses
`LegendaryCLI`, `LegendaryCore`, `DLManager`, and `LGDLFS`
(`rare/lgndr/cli.py:30`, `rare/lgndr/core.py:29`, `rare/lgndr/downloader/mp/manager.py:20`,
`rare/lgndr/lfs/lgndry.py:10`). It gets structured progress by monkey-patching
`run_real` and attaching a `Queue` (`core.py:104-121`); the patched loop pushes a
rich `UIUpdate` with runtime, ETA, chunk counts, totals, cache usage, and active
tasks (`manager.py:161-175`). The reusable idea is the typed stats struct, not the
monkey-patch. There is no pause (only a cooperative kill flag over
`signals_queue`, `core.py:118-119`, `manager.py:179-185`), no rate limiter, and
`installed.json` is guarded with a non-thread-local `filelock`
(`lgndry.py:11-12`).

## Prior art for rate limiting

| Source | State | Finding |
|---|---|---|
| legendary #132 "Limit download speed" | Open since 2020-11-05, label `low priority` | Maintainer: hard with multiple workers; use `--max-workers 1` or `2` to throttle. No throttle PR merged. |
| legendary #40 "Pause the download" | Closed 2020-05-21 | Answer was CTRL+C; no pause protocol. |
| legendary #129 "Better interface for other devs" | Open since 2020-10-27 | No stable machine interface for external tools. |
| legendary #348 "API for developers" | Closed 2021-10-06 | No API shipped; progress PRs stayed out. |
| legendary PR #126, PR #685 | Closed | Progress bars/API not present in 0.21.1 source. |
| Heroic #4451 "Capping downloading speed" | Open since 2025-03-31 | Maintainer: the underlying tool must implement it; `trickle` (LD_PRELOAD) "never worked" for forked workers. |
| Heroic #5542 "Download Speed Limit" | Open since 2026-04-30 | Still requested, no implementation. |
| Heroic #2263 "Download speed limit option" | Closed 2022-12-26 (state reason: completed) | No limiter exists in 2.22.4 source; closure did not ship a feature. |
| Heroic #1964 "Wrapper around legendary" | Open since 2022-10-30 | Wrapper support itself is not implemented. |
| Heroic PR #2551 "Pause/resume downloads" | Merged | Implemented as abort + `pkill`, not engine-level pause. |
| `tc`, cgroup v2, eBPF | Kernel features | Need `CAP_NET_ADMIN`/root (tc, nftables) or eBPF privileges; cgroup v2 has no `net_cls` controller, so per-cgroup shaping needs eBPF or cgroup-bpf hooks. Not tested here. |

## Proxy feasibility

`requests` sets `trust_env = True` on every `Session` by default (verified in the
installed `requests 2.34.2`). Legendary uses a plain `requests.session()` per
worker (`workers.py:47`) and does not override proxies, so `HTTP_PROXY`,
`HTTPS_PROXY`, `ALL_PROXY`, and `NO_PROXY` are honored. With `urllib3 2.7.0`, an
HTTPS request through an `http://` proxy opens a `CONNECT` tunnel to the proxy
host/port and runs TLS end-to-end to the CDN (verified in
`HTTPSConnectionPool._new_conn`). The proxy sees host and byte counts, not
plaintext; no certificate is installed.

Consequence: a local CONNECT relay can enforce a global token bucket without root
or TLS interception. It must aggregate all worker connections: each worker is a
separate process with its own session and pool. TCP backpressure limits the relay
only while it stops reading; if the relay buffers, the CDN keeps sending and the
limit leaks. Overhead on 1 Gb/s is unmeasured and must be benchmarked.
A relay is also the only place where per-connection accounting, burst control, and
a stable machine-readable metric stream can be added without patching GPL code.

## Build toolchain on target machine

| Tool | Version | Note |
|---|---|---|
| rustc / cargo | 1.98.1 (2026-09-01) | via rustup; pacman `rust` is 1.100.1 but PATH uses rustup |
| rustup | 1.29.1, stable | default toolchain |
| node / npm | 26.13.1 / 12.2.3 | pacman `nodejs 26.13.1-3` |
| pnpm | 10.28.0 | `~/.local/bin/pnpm` shadows pacman `pnpm 12.24.0` |
| Tauri runtime libs | webkit2gtk-4.1 2.54.4, gtk3 1:3.24.52, libayatana-appindicator 0.6.1, librsvg 2:2.63.4 | all installed |
| openssl / gcc / sqlite3 | 4.1.1 / 16.2.1 / 3.54.1 | sqlite CLI and library |

Missing: `cargo-tauri` / `@tauri-apps/cli`, `appmenu-gtk-module` (not in pacman
repos), `patchelf` (AppImage). The session is Wayland (mango/wlroots) with
Xwayland; tray support must be tested against the actual status-notifier host.

## Risks and open questions

- Version drift: parsing stderr text can break on any engine update; a version
  check plus tolerant parsing (or a proxy-side counter) is required.
- SIGSTOP freezes sockets with established connections; CDNs may time out or
  reset, and resume may re-download whole files. SIGTERM kills without cleanup,
  as the live log's leaked-semaphore warnings show.
- The upstream retry bug (`workers.py:88-113`) retries a failing chunk forever;
  EDM needs its own stall timeout and must kill the process tree.
- Heroic and the Legendary process it spawns update `installed.json` while EDM
  runs; Heroic also rewrites `config.json` and `GamesConfig/*.json`, with no
  shared lock for those files.
- A running Legendary holds `installed.json.lock` for its lifetime; EDM cannot
  install/import/move until that process exits.
- Proxy overhead on 1 Gb/s is unknown; a userspace relay adds copies and needs a
  measured baseline. CDN behavior through CONNECT is untested: HTTP/2 or
  connection reuse at Fastly, Akamai, or CloudFront may change throughput.
- Engine percent counts chunk tasks, not bytes, and ETA is average-speed based;
  EDM must define and label its own byte-based progress model.
- GPL: bundling or patching Legendary imposes GPL-3.0-or-later obligations on the
  combined work; calling the installed binary separately is safer, but
  distribution terms still need legal review.
- Flatpak path variance (`~/.var/app/...`), per-user `XDG_CONFIG_HOME`, and mango's
  unverified status-notifier support mean discovery and tray UI must be tested.
  `libayatana-appindicator` alone does not prove a visible tray.
- No permission to install packages was assumed; missing `patchelf`,
  `appmenu-gtk-module`, and Tauri CLI must be resolved without root, or packaging
  leaves the first milestone.

## Sources

Repositories (inspected commits):

- https://github.com/derrod/legendary (`170964e75affc0c04be467ec2b12879376738ef5`, 2026-11-04)
- https://github.com/Heroic-Games-Launcher/legendary (same HEAD; fork tags end at `0.20.34`)
- https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher (`2da1f0db2ac66ce8664112e5a57ed571c0987bdc`; installed release `v2.22.4`)
- https://github.com/RareDevs/Rare (`7123739ae66368f4a087aa915e7d07fd9d17135b`)

Issues and pull requests:
https://github.com/legendary-gl/legendary/issues/132,
https://github.com/legendary-gl/legendary/issues/40,
https://github.com/legendary-gl/legendary/issues/129,
https://github.com/legendary-gl/legendary/issues/348,
https://github.com/legendary-gl/legendary/pull/126,
https://github.com/legendary-gl/legendary/pull/685

https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/issues/4451,
https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/issues/5542,
https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/issues/2263,
https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/issues/1964,
https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/pull/2551

Documentation used for proxy and kernel claims:
https://requests.readthedocs.io/en/latest/user/advanced/#proxies,
https://urllib3.readthedocs.io/en/stable/advanced-usage.html#http-and-https-proxies,
https://docs.kernel.org/admin-guide/cgroup-v2.html,
https://docs.kernel.org/bpf/syscall.html
