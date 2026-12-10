//! Phase 2 job orchestration: one active job, the §5 state machine, proxy,
//! supervisor, metrics aggregation and the IPC snapshots the UI renders.
//!
//! This module is Tauri-agnostic: snapshots leave through an [`EventSink`], so
//! the same manager runs under `app.rs` and under unit tests without a window,
//! a runtime handle or a spawned engine process.
//!
//! Rules kept from ARCHITECTURE.md §5 and §6:
//! - the backend is the only writer of a job's state;
//! - every transition goes through [`can_transition`]; nothing advances on a
//!   timer or on a guess;
//! - a metric that has no source stays `None` and its provenance says why.

use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard as StdGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::configuration::settings::CloseBehavior;
use crate::downloads::queue::{self, backoff_for_attempt, EnqueueSpec, Queue, MAX_ATTEMPTS};
use crate::downloads::state::{can_transition, JobEvent, JobState};
use crate::downloads::supervisor::{
    classify_termination as classify_tail_termination, has_permanent_token, FailureClass,
    SupervisorHandle, Termination,
};
use crate::engine::argv::{InstallRequest, Operation};
use crate::engine::capabilities::{Capabilities, CapabilityCache};
use crate::engine::legendary::{InstalledGame, LegendaryCli, OwnedGame, UpdateInfo, UpdateState};
use crate::engine::output::parser::ProgressEvent;
use crate::integrations::heroic;
use crate::metrics::aggregator::{Aggregator, Tick};
use crate::persistence::db::Db;
use crate::persistence::repo::{self, HistoryInsert, JobRow, StateUpdate};
use crate::proxy::bucket::SharedBucket;
use crate::proxy::listener::ProxyHandle;

/// Environment variable names pointing the child at the local relay.
pub const PROXY_ENV_KEYS: &[&str] = &[
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// How often the monitor loop looks at the engine and its pipes.
const MONITOR_INTERVAL: Duration = Duration::from_millis(100);

/// Metrics aggregation cadence (ARCHITECTURE.md §6).
const TICK_INTERVAL: Duration = Duration::from_secs(1);

/// Longest gap between two `edm://metrics` events.
const METRICS_INTERVAL: Duration = Duration::from_millis(500);

/// One byte of engine-reported MiB.
const MIB: f64 = 1_048_576.0;

/// Stall watchdog (ARCHITECTURE.md §5/§11 phase-3 refinement): a
/// `DOWNLOADING` job with neither a progress sample nor a proxy byte delta
/// for this long is cancelled and classified transient (unless its tail
/// names a permanent cause). Production value; tests substitute a shorter
/// per-job threshold.
pub const STALL_THRESHOLD: Duration = Duration::from_secs(120);

/// Engine version the argv/flag surface was verified against (0.21.1).
/// A different probed version still parses and runs; diagnostics note it.
pub const VERIFIED_ENGINE_VERSION: &str = "0.21.1";

// ---------------------------------------------------------------------------
// IPC DTOs — camelCase on the wire, exactly as the Phase 2 contract states.
// ---------------------------------------------------------------------------

/// Result of an engine detection pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatus {
    pub ok: bool,
    pub binary: Option<String>,
    pub version: Option<String>,
    pub config_dir: Option<String>,
    pub problem: Option<String>,
}

/// One library row: installed game plus its update state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameRow {
    pub app_name: String,
    pub title: Option<String>,
    pub installed_version: Option<String>,
    pub latest_version: Option<String>,
    pub update_state: GameUpdateState,
    pub install_path: Option<String>,
    pub artwork_url: Option<String>,
    /// On-disk install size in bytes; `null` when the engine reports none.
    pub install_size_bytes: Option<u64>,
    /// Install tags the engine recorded for this install (`[]` when absent).
    pub install_tags: Vec<String>,
}

/// One owned catalog row (`legendary list --json`, FR-01): owned whether
/// or not installed. Title comes from `app_title`; `null` when absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedRow {
    pub app_name: String,
    pub title: Option<String>,
}

impl From<&OwnedGame> for OwnedRow {
    fn from(game: &OwnedGame) -> Self {
        Self {
            app_name: game.app_name.clone(),
            title: game.title.clone(),
        }
    }
}

/// Engine capability surface (FR-06): parsed version plus the long flags
/// the binary accepts (probed from `--help`, cached by binary sha256).
/// `version` is `null` when no engine could be probed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineCapabilities {
    pub version: Option<String>,
    pub flags: Vec<String>,
}

/// Update state exposed to the UI; `unknown` is never "up to date".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GameUpdateState {
    Available,
    UpToDate,
    Unknown,
}

/// Where a metric came from (FR-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Provenance {
    Measured,
    EngineReported,
    Approximate,
    Unavailable,
}

/// Operation a job performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobOperation {
    Update,
    Verify,
    Repair,
    Install,
}

impl JobOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            JobOperation::Update => "update",
            JobOperation::Verify => "verify",
            JobOperation::Repair => "repair",
            JobOperation::Install => "install",
        }
    }

    /// Decode the `jobs.operation` column. An unknown token degrades to
    /// `Update`, which is what the queue creates in Phase 2.
    pub fn from_db(value: &str) -> Self {
        match value {
            "install" => JobOperation::Install,
            "verify" => JobOperation::Verify,
            "repair" => JobOperation::Repair,
            _ => JobOperation::Update,
        }
    }
}

impl From<Operation> for JobOperation {
    fn from(operation: Operation) -> Self {
        match operation {
            Operation::Update => JobOperation::Update,
            Operation::Verify => JobOperation::Verify,
            Operation::Repair => JobOperation::Repair,
            Operation::Install => JobOperation::Install,
        }
    }
}

/// The complete state of the active job (or `IDLE` when there is none).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobSnapshot {
    pub id: String,
    pub app_name: String,
    pub operation: JobOperation,
    /// Uppercase `IDLE`…`RECOVERING`, as printed by [`JobState`].
    pub state: String,
    pub percent: Option<f32>,
    pub downloaded_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub down_bytes_per_sec: Option<u64>,
    pub disk_write_bytes_per_sec: Option<u64>,
    pub eta_seconds: Option<u64>,
    pub active_tasks: Option<u32>,
    pub workers: Option<usize>,
    pub paused: bool,
    /// A cancel or duration stop ran: the job was interrupted, whatever the
    /// engine's exit status says.
    pub interrupted: bool,
    /// `None` while the job is live; `Some(true)` only for a clean
    /// `COMPLETED`, `Some(false)` for `FAILED` and `CANCELLED`.
    pub success: Option<bool>,
    /// Queue priority of the underlying row (`jobs.priority`); higher runs
    /// first. `0` for `IDLE`, and for a job whose row is gone.
    pub priority: i64,
    pub limit_bytes_per_sec: Option<u64>,
    /// Earliest claim time (Unix ms) from minimal scheduling (FR-07);
    /// `null` = no gate. Past values on a running job just say when it
    /// became due.
    pub not_before: Option<i64>,
    pub error: Option<String>,
    pub speed_provenance: Provenance,
    pub disk_provenance: Provenance,
}

impl JobSnapshot {
    /// Snapshot of "no job": `IDLE` with the current bandwidth setting.
    pub fn idle(limit_bytes_per_sec: Option<u64>) -> Self {
        Self {
            id: String::new(),
            app_name: String::new(),
            operation: JobOperation::Update,
            state: JobState::Idle.to_string(),
            percent: None,
            downloaded_bytes: None,
            total_bytes: None,
            down_bytes_per_sec: None,
            disk_write_bytes_per_sec: None,
            eta_seconds: None,
            active_tasks: None,
            workers: None,
            paused: false,
            interrupted: false,
            success: None,
            priority: 0,
            limit_bytes_per_sec,
            not_before: None,
            error: None,
            speed_provenance: Provenance::Unavailable,
            disk_provenance: Provenance::Unavailable,
        }
    }

    /// Snapshot of a queue row: identity and state only. Metrics belong to the
    /// running job; a waiting row has none, and `null` says exactly that.
    pub fn from_row(row: &JobRow) -> Self {
        Self {
            id: row.id.clone(),
            app_name: row.app_name.clone(),
            operation: JobOperation::from_db(&row.operation),
            state: row.state.clone(),
            percent: None,
            downloaded_bytes: None,
            total_bytes: None,
            down_bytes_per_sec: None,
            disk_write_bytes_per_sec: None,
            eta_seconds: None,
            active_tasks: None,
            workers: None,
            paused: row.state == "PAUSED",
            interrupted: row.state == "CANCELLED",
            success: row
                .finished_at
                .map(|_| row.state == "COMPLETED"),
            priority: row.priority,
            limit_bytes_per_sec: row.limit_bytes_per_s,
            not_before: row.not_before,
            error: row.error_class.clone(),
            speed_provenance: Provenance::Unavailable,
            disk_provenance: Provenance::Unavailable,
        }
    }
}

/// Options accepted by the start commands. Every field is optional: an
/// absent option falls back to the persisted pref ([`Prefs`]), then to the
/// engine default. `notBefore` is Unix ms (FR-07 minimal scheduling).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StartOptions {
    pub limit_bytes_per_sec: Option<u64>,
    pub max_workers: Option<u32>,
    /// `--skip-dlcs`; omitted or `null` means `true`, so a `-y` update never
    /// auto-installs DLC content.
    pub skip_dlcs: Option<bool>,
    /// `--dl-timeout` seconds (FR-06).
    pub dl_timeout_sec: Option<u64>,
    /// `--max-shared-memory` MiB (FR-06).
    pub max_shared_memory_mib: Option<u32>,
    /// `--preferred-cdn` host (FR-06).
    pub preferred_cdn: Option<String>,
    /// `--skip-sdl`; omitted means the persisted pref (default `true`).
    pub skip_sdl: Option<bool>,
    /// `--install-tag` values (FR-06); needed when SDL is not skipped.
    pub install_tags: Option<Vec<String>>,
    /// `--base-path` for installs; empty/missing means the pref, then the
    /// engine default.
    pub base_path: Option<String>,
    /// Earliest claim time, Unix ms (FR-07). `None` = due now.
    pub not_before: Option<i64>,
}

/// One finished job from the `history` table (FR-08). Absent metrics and
/// timestamps stay `null` instead of being invented.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryRow {
    /// The job id this row was recorded for.
    pub id: String,
    pub app_name: String,
    pub operation: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub bytes_total: Option<u64>,
    pub avg_bytes_per_s: Option<u64>,
    pub peak_bytes_per_s: Option<u64>,
    pub final_state: String,
    pub error_class: Option<String>,
}

impl HistoryRow {
    pub fn from_record(record: &crate::persistence::repo::HistoryRecord) -> Self {
        Self {
            id: record.job_id.clone(),
            app_name: record.app_name.clone(),
            operation: record.operation.clone(),
            started_at: record.started_at,
            finished_at: record.finished_at,
            bytes_total: record.bytes_total,
            avg_bytes_per_s: record.avg_bytes_per_s,
            peak_bytes_per_s: record.peak_bytes_per_s,
            final_state: record.final_state.clone(),
            error_class: record.error_class.clone(),
        }
    }
}

/// Persisted user preferences (FR-05/FR-06). `null` limit means unlimited;
/// `null` workers/timeout/shared-memory/CDN means the engine default;
/// `skip_sdl` defaults to `true`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Prefs {
    pub limit_bytes_per_sec: Option<u64>,
    pub max_workers: Option<u32>,
    pub dl_timeout_sec: Option<u64>,
    pub max_shared_memory_mib: Option<u32>,
    pub preferred_cdn: Option<String>,
    #[serde(default = "default_skip_sdl")]
    pub skip_sdl: bool,
    pub install_tags: Vec<String>,
    pub install_dir: Option<String>,
}

fn default_skip_sdl() -> bool {
    true
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            limit_bytes_per_sec: None,
            max_workers: None,
            dl_timeout_sec: None,
            max_shared_memory_mib: None,
            preferred_cdn: None,
            skip_sdl: true,
            install_tags: Vec::new(),
            install_dir: None,
        }
    }
}

/// Partial update for [`Prefs`]: an absent field is unchanged, while an
/// explicit `null` clears it (limit `null` = unlimited). The double-`Option`
/// fields keep "absent" and `null` apart on the wire. `skip_sdl` and
/// `install_tags` are plain options: absent = unchanged, present = set
/// (an empty tag list clears the tags).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PrefsUpdate {
    #[serde(deserialize_with = "double_option")]
    pub limit_bytes_per_sec: Option<Option<u64>>,
    #[serde(deserialize_with = "double_option")]
    pub max_workers: Option<Option<u32>>,
    #[serde(deserialize_with = "double_option")]
    pub dl_timeout_sec: Option<Option<u64>>,
    #[serde(deserialize_with = "double_option")]
    pub max_shared_memory_mib: Option<Option<u32>>,
    #[serde(deserialize_with = "double_option")]
    pub preferred_cdn: Option<Option<String>>,
    pub skip_sdl: Option<bool>,
    pub install_tags: Option<Vec<String>>,
    #[serde(deserialize_with = "double_option")]
    pub install_dir: Option<Option<String>>,
}

/// Present-field wrapper for [`PrefsUpdate`]: `null` becomes `Some(None)`,
/// a number becomes `Some(Some(..))`; a missing field keeps the default
/// `None` (unchanged). Flat Tauri arguments cannot tell missing from `null`,
/// so `set_prefs` takes this struct.
fn double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// What a window close request resolves to (FR-09).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseDecision {
    /// Let the window (and app) close; the exit path interrupts any active
    /// job resumably.
    Allow,
    /// Keep the app running and hide the window to the tray.
    HideToTray,
    /// Keep the window open and let the frontend ask the user, via the
    /// `edm://close-requested` event.
    AskFrontend,
}

/// Pure close policy: with no active job every behavior allows the close;
/// with one, `quit` allows it (the shutdown ladder runs), `tray` hides and
/// `ask` defers to the frontend dialog.
pub fn decide_close(has_active_job: bool, behavior: CloseBehavior) -> CloseDecision {
    if !has_active_job {
        return CloseDecision::Allow;
    }
    match behavior {
        CloseBehavior::Ask => CloseDecision::AskFrontend,
        CloseBehavior::Tray => CloseDecision::HideToTray,
        CloseBehavior::Quit => CloseDecision::Allow,
    }
}

/// Fallback precedence for a start: an explicit option wins, then the
/// persisted preference, then unlimited / engine default. After resolution
/// `skip_sdl` is always `Some` (pref, default `true`) and `install_tags`
/// always `Some` (possibly empty). `base_path` falls back to the pref
/// `install_dir`; empty strings mean "engine default" and normalize to
/// `None`. `not_before` has no pref and passes through untouched.
pub fn resolve_with_prefs(options: &StartOptions, prefs: &Prefs) -> StartOptions {
    StartOptions {
        limit_bytes_per_sec: options.limit_bytes_per_sec.or(prefs.limit_bytes_per_sec),
        max_workers: options.max_workers.or(prefs.max_workers),
        skip_dlcs: options.skip_dlcs,
        dl_timeout_sec: options.dl_timeout_sec.or(prefs.dl_timeout_sec),
        max_shared_memory_mib: options
            .max_shared_memory_mib
            .or(prefs.max_shared_memory_mib),
        preferred_cdn: options
            .preferred_cdn
            .clone()
            .or_else(|| prefs.preferred_cdn.clone()),
        skip_sdl: Some(options.skip_sdl.unwrap_or(prefs.skip_sdl)),
        install_tags: Some(
            options
                .install_tags
                .clone()
                .unwrap_or_else(|| prefs.install_tags.clone()),
        ),
        base_path: non_empty(options.base_path.clone())
            .or_else(|| non_empty(prefs.install_dir.clone())),
        not_before: options.not_before,
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty())
}

/// SDL without tags cannot run unattended: the engine prompts on stdin,
/// which is closed (`/dev/null`) for supervised jobs, and legendary would
/// stall or fail. Refuse the start early with an actionable message.
pub fn validate_sdl_requirement(skip_sdl: bool, install_tags: &[String]) -> Result<(), String> {
    if skip_sdl || !install_tags.is_empty() {
        return Ok(());
    }
    Err(
        "SDL install needs install tags: with skipSdl off, legendary prompts \
         for SDL components on stdin, which is closed, so the job cannot \
         answer. Set install tags (installTags) or turn skipSdl on."
            .to_string(),
    )
}

/// Build the engine argv request from *resolved* start options (see
/// [`resolve_with_prefs`]). `--base-path` is only emitted for installs:
/// update/verify/repair act on the existing install directory.
pub fn install_request(
    app_name: String,
    operation: Operation,
    options: &StartOptions,
) -> InstallRequest {
    InstallRequest {
        app_name,
        operation,
        base_path: match operation {
            Operation::Install => options
                .base_path
                .as_deref()
                .filter(|path| !path.trim().is_empty())
                .map(std::path::PathBuf::from),
            _ => None,
        },
        max_workers: options.max_workers,
        max_shared_memory_mib: options.max_shared_memory_mib,
        dl_timeout: options.dl_timeout_sec,
        skip_sdl: options.skip_sdl.unwrap_or(true),
        skip_dlcs: options.skip_dlcs.unwrap_or(true),
        install_tags: options.install_tags.clone().unwrap_or_default(),
        preferred_cdn: options.preferred_cdn.clone(),
        no_https: false,
    }
}

// ---------------------------------------------------------------------------
// Event sink
// ---------------------------------------------------------------------------

/// Where snapshots leave the manager. `app.rs` implements this with the Tauri
/// `AppHandle`; tests use [`NoopSink`].
pub trait EventSink: Send + Sync {
    /// `edm://state`, emitted on every transition.
    fn state(&self, snapshot: &JobSnapshot);
    /// `edm://metrics`, emitted at most every 500 ms.
    fn metrics(&self, snapshot: &JobSnapshot);
    /// `edm://queue`, emitted whenever the queue's membership or order
    /// changes: the whole list, ordered as the queue would serve it.
    fn queue(&self, _rows: &[JobSnapshot]) {}
    /// A job reached a terminal `COMPLETED` or `FAILED` state and the
    /// transition was persisted. The Tauri sink turns this into a desktop
    /// notification (FR-09); headless sinks ignore it.
    fn job_finished(&self, _snapshot: &JobSnapshot) {}
}

/// Sink that drops every event, for headless use and tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopSink;

impl EventSink for NoopSink {
    fn state(&self, _snapshot: &JobSnapshot) {}
    fn metrics(&self, _snapshot: &JobSnapshot) {}
}

// ---------------------------------------------------------------------------
// Engine detection and library listing
// ---------------------------------------------------------------------------

/// Detect the engine and probe `--version`. Blocking: run it off the UI thread.
pub fn detect_engine_status() -> (EngineStatus, Option<LegendaryCli>) {
    let report = heroic::detect(None);
    let Some(chosen) = report.chosen else {
        let detail = report
            .candidates
            .first()
            .map(describe_candidate)
            .unwrap_or_else(|| "no candidate path was found".to_string());
        let status = EngineStatus {
            ok: false,
            binary: None,
            version: None,
            config_dir: None,
            problem: Some(format!("no usable legendary engine detected ({detail})")),
        };
        return (status, None);
    };

    let engine = LegendaryCli::new(chosen.binary.clone(), chosen.config_dir.clone());
    let binary = Some(chosen.binary.display().to_string());
    let config_dir = Some(chosen.config_dir.display().to_string());
    match engine.version() {
        Ok(version) => (
            EngineStatus {
                ok: true,
                binary,
                version: Some(version),
                config_dir,
                problem: None,
            },
            Some(engine),
        ),
        Err(err) => (
            EngineStatus {
                ok: false,
                binary,
                version: None,
                config_dir,
                problem: Some(format!("the engine did not report a version: {err}")),
            },
            None,
        ),
    }
}
fn describe_candidate(candidate: &heroic::Candidate) -> String {
    let path = candidate.path.display();
    match &candidate.reason {
        heroic::CandidateReason::Accepted => format!("{path} was accepted"),
        heroic::CandidateReason::Rejected { reason, detail } => {
            format!("{path}: {} ({detail})", reason.human())
        }
    }
}

/// Read installed games and their update state. Blocking: engine `--json`
/// calls. Artwork comes from `<config>/metadata/<app>.json` `keyImages`
/// first, then the `<config>/assets.json` fallback; nothing is fetched
/// over the network for it.
pub fn load_games(engine: &LegendaryCli) -> Result<Vec<GameRow>, String> {
    let games = engine
        .list_installed()
        .map_err(|err| format!("cannot list installed games: {err}"))?;
    let assets_path = engine.config_dir.join("assets.json");
    let metadata_dir = engine.config_dir.join("metadata");
    Ok(games
        .iter()
        .map(|game| game_row(engine, &assets_path, &metadata_dir, game))
        .collect())
}

/// Read owned catalog games (`legendary list --json`). Blocking: one
/// engine `--json` call.
pub fn load_owned(engine: &LegendaryCli) -> Result<Vec<OwnedRow>, String> {
    let games = engine
        .list_owned()
        .map_err(|err| format!("cannot list owned games: {err}"))?;
    Ok(games.iter().map(OwnedRow::from).collect())
}

/// Unique CDN hosts from the `base_urls` of `installed.json` entries
/// (FR-06), sorted. The file is a JSON object keyed by app (or an array,
/// defensively); malformed entries are skipped, a missing/unreadable file
/// or malformed JSON is an error.
pub fn list_cdn_hosts(config_dir: &Path) -> Result<Vec<String>, String> {
    let path = config_dir.join("installed.json");
    let text = std::fs::read_to_string(&path)
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    extract_cdn_hosts(&text)
}

pub fn extract_cdn_hosts(text: &str) -> Result<Vec<String>, String> {
    let document: serde_json::Value =
        serde_json::from_str(text).map_err(|err| format!("installed.json is not valid JSON: {err}"))?;
    let entries: Vec<&serde_json::Value> = match &document {
        serde_json::Value::Array(items) => items.iter().collect(),
        serde_json::Value::Object(map) => map.values().collect(),
        _ => Vec::new(),
    };
    let mut hosts = std::collections::BTreeSet::new();
    for entry in entries {
        for key in ["base_urls", "baseUrls"] {
            if let Some(urls) = entry.get(key).and_then(serde_json::Value::as_array) {
                for url in urls.iter().filter_map(serde_json::Value::as_str) {
                    if let Some(host) = url_host(url) {
                        hosts.insert(host);
                    }
                }
            }
        }
    }
    Ok(hosts.into_iter().collect())
}

/// Host part of an absolute URL, without a URL parser dependency:
/// everything between `://` and the first `/`, `:` (port), `?` or `#`.
fn url_host(url: &str) -> Option<String> {
    let rest = url.trim().split("://").nth(1)?;
    let host = rest.split(['/', ':', '?', '#']).next().unwrap_or("");
    (!host.is_empty()).then(|| host.to_string())
}

fn game_row(
    engine: &LegendaryCli,
    assets_path: &Path,
    metadata_dir: &Path,
    game: &InstalledGame,
) -> GameRow {
    let update = engine.check_update(&game.app_name).unwrap_or_else(|err| {
        UpdateInfo {
            app_name: game.app_name.clone(),
            installed_version: game.version.clone(),
            latest_version: None,
            state: UpdateState::Unknown {
                reason: err.to_string(),
            },
        }
    });
    GameRow {
        app_name: game.app_name.clone(),
        title: game.title.clone(),
        installed_version: update
            .installed_version
            .clone()
            .or_else(|| game.version.clone()),
        latest_version: update.latest_version.clone(),
        update_state: game_update_state(&update.state),
        install_path: game.install_path.as_ref().map(|path| path.display().to_string()),
        artwork_url: artwork_from_metadata(
            &metadata_dir.join(format!("{}.json", game.app_name)),
        )
        .or_else(|| artwork_from_assets(assets_path, &game.app_name)),
        install_size_bytes: plausible_install_size(game.install_size),
        install_tags: game.install_tags.clone(),
    }
}

/// Corrupt `installed.json` entries can carry absurd sizes (e.g. 50 bytes
/// for Fortnite); anything under 1 MiB cannot be a real game install, so it
/// is exposed as unknown instead of a misleading "0 B" in the UI.
fn plausible_install_size(size: Option<u64>) -> Option<u64> {
    size.filter(|size| *size >= 1_048_576)
}

fn game_update_state(state: &UpdateState) -> GameUpdateState {
    match state {
        UpdateState::Available => GameUpdateState::Available,
        UpdateState::UpToDate => GameUpdateState::UpToDate,
        UpdateState::Unknown { .. } => GameUpdateState::Unknown,
    }
}

/// Candidate artwork URL keys accepted in an `assets.json` entry.
const ARTWORK_KEYS: &[&str] = &[
    "artwork",
    "artwork_url",
    "artworkUrl",
    "image",
    "image_url",
    "imageUrl",
    "thumbnail",
    "thumbnailUrl",
    "keyImage",
    "key_image",
];

/// `keyImages` types in preference order for library artwork (verified
/// against legendary 0.21.1 metadata files): portrait box art first.
const METADATA_ARTWORK_TYPES: &[&str] = &[
    "DieselGameBoxTall",
    "DieselGameBox",
    "OfferImageTall",
    "OfferImageWide",
    "DieselGameBoxLogo",
    "Featured",
    "Thumbnail",
];

/// Best-effort artwork lookup in one legendary metadata file
/// (`<config>/metadata/<app>.json`, `metadata.keyImages[]`). Prefers the
/// types in [`METADATA_ARTWORK_TYPES`], then the first usable URL. A
/// missing file, malformed JSON or no URL yields `None`.
pub fn artwork_from_metadata(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let document: serde_json::Value = serde_json::from_str(&text).ok()?;
    let images = document
        .get("metadata")?
        .get("keyImages")?
        .as_array()?;
    let first = images.iter().find_map(|image| {
        image
            .get("url")
            .and_then(serde_json::Value::as_str)
            .and_then(usable_url)
    });
    // Ranked pass: earliest preferred type present wins.
    for wanted in METADATA_ARTWORK_TYPES {
        for image in images {
            if image.get("type").and_then(serde_json::Value::as_str) != Some(*wanted) {
                continue;
            }
            if let Some(url) = image
                .get("url")
                .and_then(serde_json::Value::as_str)
                .and_then(usable_url)
            {
                return Some(url);
            }
        }
    }
    first
}

/// Best-effort artwork lookup in legendary's `assets.json`. A missing file,
/// malformed JSON, no matching entry or no URL all yield `None`.
pub fn artwork_from_assets(path: &Path, app_name: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let document: serde_json::Value = serde_json::from_str(&text).ok()?;
    find_asset(&document, app_name).and_then(extract_artwork)
}

fn find_asset<'a>(value: &'a serde_json::Value, app_name: &str) -> Option<&'a serde_json::Value> {
    match value {
        serde_json::Value::Object(map) => {
            if asset_matches(value, app_name) {
                return Some(value);
            }
            map.values().find_map(|child| find_asset(child, app_name))
        }
        serde_json::Value::Array(items) => items
            .iter()
            .find_map(|child| find_asset(child, app_name)),
        _ => None,
    }
}

fn asset_matches(asset: &serde_json::Value, app_name: &str) -> bool {
    ["app_name", "appName", "asset_id", "assetId"]
        .iter()
        .filter_map(|key| asset.get(key).and_then(serde_json::Value::as_str))
        .any(|value| value.eq_ignore_ascii_case(app_name))
}

fn extract_artwork(asset: &serde_json::Value) -> Option<String> {
    for key in ARTWORK_KEYS {
        if let Some(url) = asset.get(*key).and_then(serde_json::Value::as_str) {
            if let Some(url) = usable_url(url) {
                return Some(url);
            }
        }
    }
    if let Some(metadata) = asset.get("metadata") {
        for key in ARTWORK_KEYS {
            if let Some(url) = metadata.get(*key).and_then(serde_json::Value::as_str) {
                if let Some(url) = usable_url(url) {
                    return Some(url);
                }
            }
        }
        if let Some(images) = metadata
            .get("keyImages")
            .and_then(serde_json::Value::as_array)
        {
            for image in images {
                if let Some(url) = image.get("url").and_then(serde_json::Value::as_str) {
                    if let Some(url) = usable_url(url) {
                        return Some(url);
                    }
                }
            }
        }
    }
    None
}

fn usable_url(raw: &str) -> Option<String> {
    let url = raw.trim();
    (url.starts_with("https://") || url.starts_with("http://")).then(|| url.to_string())
}

// ---------------------------------------------------------------------------
// Job record
// ---------------------------------------------------------------------------

/// Shared handle to one supervised engine group, cloneable into blocking
/// tasks without holding the manager lock.
pub type SupervisorSlot = Arc<StdMutex<SupervisorHandle>>;

/// Process-backed part of a start, assembled by the command layer.
pub struct JobSpawn {
    pub proxy: ProxyHandle,
    pub supervisor: SupervisorHandle,
}

/// Action a pause request resolves to.
pub enum PauseAction {
    /// Job is already paused; nothing to do.
    Already(Box<JobSnapshot>),
    /// Freeze this process group, then call
    /// [`JobManager::confirm_pause`] or [`JobManager::fail_pause`].
    Process(SupervisorSlot),
}

/// Action a resume request resolves to.
pub enum ResumeAction {
    /// Job is not paused; nothing to do.
    Already(Box<JobSnapshot>),
    /// Send `SIGCONT`, then call [`JobManager::confirm_resume`] or
    /// [`JobManager::fail_resume`].
    Process(SupervisorSlot),
}

/// Process handles handed to the shutdown path.
pub struct RuntimeHandles {
    pub supervisor: Option<SupervisorSlot>,
    pub proxy: Option<ProxyHandle>,
}

/// Action a cancel request resolves to.
pub enum CancelAction {
    /// Transition already applied (queued job, or process already gone).
    Done(JobSnapshot),
    /// Run the cancellation ladder, then call [`JobManager::finish_cancel`].
    Process {
        supervisor: SupervisorSlot,
        job_id: String,
        snapshot: JobSnapshot,
    },
}

struct Job {
    id: String,
    app_name: String,
    operation: JobOperation,
    state: JobState,
    state_before_pause: Option<JobState>,
    cancel_pending: bool,
    paused: bool,
    limit: Option<u64>,
    error: Option<String>,
    argv: Vec<String>,
    pgid: Option<i32>,
    total_bytes: Option<u64>,
    supervisor: Option<SupervisorSlot>,
    proxy: Option<ProxyHandle>,
    proxy_attached: bool,
    attempt: i64,
    exit_code: Option<i32>,
    exit_signal: Option<i32>,
    next_attempt_at: Option<i64>,
    /// `jobs.not_before` copied at start (FR-07); informational only, the
    /// queue gate already passed by the time a job runs.
    not_before: Option<i64>,
    proxy_down_bytes: Option<u64>,
    last_activity_at: Instant,
    last_proxy_total: Option<u64>,
    stall_threshold: Duration,
    stall_pending: bool,
    engine_down_bytes_s: Option<u64>,
    bucket: Arc<SharedBucket>,
    aggregator: Aggregator,
    last_tick: Tick,
    last_metrics_emit: Instant,
    last_tick_at: Instant,
}

impl Job {
    fn snapshot(&self) -> JobSnapshot {
        let tick = &self.last_tick;
        let (down_bytes_per_sec, speed_provenance) = if self.proxy_attached {
            (tick.down_bytes_s, Provenance::Measured)
        } else if let Some(speed) = self.engine_down_bytes_s {
            (Some(speed), Provenance::EngineReported)
        } else {
            (None, Provenance::Unavailable)
        };
        let disk_provenance = if self.pgid.is_some() {
            Provenance::Approximate
        } else {
            Provenance::Unavailable
        };
        let interrupted = self.cancel_pending || self.state == JobState::Cancelled;
        let success = if self.state.is_terminal() {
            Some(self.state == JobState::Completed)
        } else {
            None
        };
        JobSnapshot {
            id: self.id.clone(),
            app_name: self.app_name.clone(),
            operation: self.operation,
            state: self.state.to_string(),
            percent: tick.percent,
            downloaded_bytes: tick.downloaded_mib.map(mib_to_bytes),
            // Prefer the delta the engine reported for this run; the manifest
            // size from `info` is only the fallback before that line arrives.
            total_bytes: self.aggregator.total_bytes().or(self.total_bytes),
            down_bytes_per_sec,
            disk_write_bytes_per_sec: tick.disk_write_bytes_s,
            eta_seconds: tick.eta.map(|eta| eta.as_secs()),
            active_tasks: tick.active_tasks,
            workers: tick.workers,
            paused: self.paused,
            interrupted,
            success,
            // Filled from `jobs.priority` by the manager: the in-memory job
            // carries no queue metadata.
            priority: 0,
            limit_bytes_per_sec: self.limit,
            not_before: self.not_before,
            error: self.error.clone(),
            speed_provenance,
            disk_provenance,
        }
    }
}

fn mib_to_bytes(mib: f64) -> u64 {
    (mib * MIB).round().max(0.0) as u64
}

/// Apply one §5 event, refusing anything [`can_transition`] rejects.
fn apply_event(job: &mut Job, event: JobEvent) -> bool {
    if !can_transition(job.state, event) {
        log::warn!("job {}: rejected {} in state {}", job.id, event, job.state);
        return false;
    }
    job.state = match event {
        JobEvent::JobEnqueued => JobState::Queued,
        JobEvent::JobStarted => JobState::Preparing,
        JobEvent::PreflightOk => JobState::Analyzing,
        JobEvent::DownloadStarted => JobState::Downloading,
        JobEvent::DownloadComplete => JobState::Patching,
        JobEvent::PatchComplete => JobState::Verifying,
        JobEvent::JobSucceeded => JobState::Completed,
        JobEvent::PauseRequested => {
            job.state_before_pause = Some(job.state);
            JobState::Pausing
        }
        JobEvent::PauseConfirmed => {
            job.paused = true;
            JobState::Paused
        }
        JobEvent::ResumeConfirmed => {
            job.paused = false;
            job.state_before_pause.unwrap_or(JobState::Downloading)
        }
        JobEvent::ResumeRestart => {
            job.paused = false;
            JobState::Queued
        }
        JobEvent::CancelRequested => {
            job.cancel_pending = true;
            job.state
        }
        JobEvent::CancelConfirmed => JobState::Cancelled,
        JobEvent::JobCancelled => JobState::Cancelled,
        JobEvent::ChildFailedPermanent => JobState::Failed,
        JobEvent::TransientFailed | JobEvent::StartupGap => JobState::Recovering,
        JobEvent::RecoveryResumed => JobState::Queued,
        JobEvent::RetryExhausted => JobState::Failed,
    };
    true
}




/// The operation named by an argv's first token; used when no persisted
/// row carries the operation (headless starts).
fn operation_from_argv(argv: &[OsString]) -> JobOperation {
    match argv.first().map(|arg| arg.to_string_lossy().into_owned()) {
        Some(token) if token == "verify" => JobOperation::Verify,
        Some(token) if token == "repair" => JobOperation::Repair,
        Some(token) if token == "install" => JobOperation::Install,
        _ => JobOperation::Update,
    }
}

fn describe_termination(termination: Termination) -> String {
    match (termination.code, termination.signal) {
        (Some(code), _) => format!("legendary exited with code {code}"),
        (None, Some(signal)) => format!("legendary was terminated by signal {signal}"),
        (None, None) => "legendary ended without an exit status".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Job manager
// ---------------------------------------------------------------------------

/// Owns the single active job. Every method that mutates state emits through
/// the [`EventSink`]; none of them spawn or block beyond an atomic swap.
pub struct JobManager {
    engine: Option<LegendaryCli>,
    engine_status: EngineStatus,
    limit: Option<u64>,
    starting: bool,
    job: Option<Job>,
    last_error: Option<String>,
    sink: Arc<dyn EventSink>,
    /// SQLite handle; `None` in headless unit tests, which then skip every
    /// database write instead of failing.
    db: Option<Arc<Db>>,
    /// The persisted `queue.paused` setting, mirrored for cheap reads.
    queue_paused: bool,
    /// The persisted `queue.auto_start` setting, mirrored for the driver gate.
    queue_auto_start: bool,
    /// The persisted `download.max_workers` preference, mirrored for starts.
    max_workers_pref: Option<u32>,
    /// Mirrors of the remaining FR-06 engine prefs, for the no-database
    /// fallback in [`JobManager::prefs`].
    dl_timeout_pref: Option<u64>,
    max_shared_memory_pref: Option<u32>,
    preferred_cdn_pref: Option<String>,
    skip_sdl_pref: bool,
    install_tags_pref: Vec<String>,
    install_dir_pref: Option<String>,
    /// Engine capability probe cache (FR-06); keyed by binary sha256.
    capability_cache: CapabilityCache,
    /// sha256 of the last probed engine binary, for diagnostics.
    engine_sha256: Option<String>,
    /// The persisted `ui.close_behavior` setting, mirrored for the window
    /// close handler (FR-09).
    close_behavior: CloseBehavior,
    /// Stall watchdog threshold for newly started jobs (production
    /// [`STALL_THRESHOLD`]; tests may shorten it).
    stall_threshold: Duration,
}

/// A job the queue has chosen and whose slot is already reserved.
///
/// Spawning needs the async command layer (proxy, supervisor, tokio tasks), so
/// [`JobManager::start_next`] only claims the slot and returns this; the
/// caller performs the start and reports the outcome back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingStart {
    pub job_id: String,
    pub app_name: String,
    pub argv: Vec<OsString>,
    pub limit_bytes_per_s: Option<u64>,
}

impl JobManager {
    pub fn new(sink: Arc<dyn EventSink>) -> Self {
        Self {
            engine: None,
            engine_status: EngineStatus {
                ok: false,
                binary: None,
                version: None,
                config_dir: None,
                problem: Some("engine not detected yet".to_string()),
            },
            limit: None,
            starting: false,
            job: None,
            last_error: None,
            sink,
            db: None,
            queue_paused: false,
            queue_auto_start: true,
            max_workers_pref: None,
            dl_timeout_pref: None,
            max_shared_memory_pref: None,
            preferred_cdn_pref: None,
            skip_sdl_pref: true,
            install_tags_pref: Vec::new(),
            install_dir_pref: None,
            capability_cache: CapabilityCache::new(),
            engine_sha256: None,
            close_behavior: CloseBehavior::Ask,
            stall_threshold: STALL_THRESHOLD,
        }
    }

    /// Manager backed by the persistent queue; recovery must have run first.
    pub fn new_with_db(sink: Arc<dyn EventSink>, db: Arc<Db>) -> Self {
        let mut manager = Self::new(sink);
        manager.attach_persistence(db);
        manager
    }

    /// Attach the database and read the persisted settings (queue pause,
    /// auto-start, bandwidth limit and max workers).
    pub fn attach_persistence(&mut self, db: Arc<Db>) {
        self.queue_paused = Queue::new(Arc::clone(&db)).paused().unwrap_or_else(|err| {
            log::warn!("cannot read the queue pause setting: {err}");
            false
        });
        self.queue_auto_start = crate::configuration::settings::queue_auto_start(&db).unwrap_or_else(|err| {
            log::warn!("cannot read the queue auto-start setting: {err}");
            true
        });
        if let Ok(limit) = crate::configuration::settings::bandwidth_limit(&db) {
            self.limit = limit;
        }
        if let Ok(workers) = crate::configuration::settings::max_workers(&db) {
            self.max_workers_pref = workers;
        }
        if let Ok(timeout) = crate::configuration::settings::dl_timeout_sec(&db) {
            self.dl_timeout_pref = timeout;
        }
        if let Ok(mib) = crate::configuration::settings::max_shared_memory_mib(&db) {
            self.max_shared_memory_pref = mib;
        }
        if let Ok(cdn) = crate::configuration::settings::preferred_cdn(&db) {
            self.preferred_cdn_pref = cdn;
        }
        if let Ok(skip) = crate::configuration::settings::skip_sdl(&db) {
            self.skip_sdl_pref = skip;
        }
        if let Ok(tags) = crate::configuration::settings::install_tags(&db) {
            self.install_tags_pref = tags;
        }
        if let Ok(dir) = crate::configuration::settings::install_dir(&db) {
            self.install_dir_pref = dir;
        }
        self.close_behavior =
            crate::configuration::settings::close_behavior(&db).unwrap_or_else(|err| {
                log::warn!("cannot read the close behavior setting: {err}");
                CloseBehavior::Ask
            });
        self.db = Some(db);
    }

    fn queue(&self) -> Option<Queue> {
        self.db.as_ref().map(|db| Queue::new(Arc::clone(db)))
    }

    /// Is the whole queue paused? The mirror used by the driver's cheap gate.
    pub fn queue_paused(&self) -> bool {
        self.queue_paused
    }

    /// Re-read the persisted `queue.paused` setting and refresh the mirror.
    /// The UI calls this after a restart, when the in-memory value is older
    /// than the row on disk.
    pub fn read_queue_paused(&mut self) -> Result<bool, String> {
        let queue = self
            .queue()
            .ok_or_else(|| "persistence is not available".to_string())?;
        let paused = queue.paused().map_err(|err| err.to_string())?;
        self.queue_paused = paused;
        Ok(paused)
    }

    /// Cache a detection result.
    pub fn set_detection(&mut self, status: EngineStatus, engine: Option<LegendaryCli>) {
        if let Some(problem) = status.problem.clone() {
            self.last_error = Some(problem);
        }
        self.engine_status = status;
        // Probe (cached by binary sha256) so `engine_capabilities` and the
        // diagnostics sha line are warm right after detection. A version
        // other than the verified one still parses; diagnostics note it.
        if let Some(engine) = &engine {
            let binary = engine.binary.clone();
            self.capabilities_for(&binary);
        }
        self.engine = engine;
    }

    /// Capabilities for `binary`, probing through the cache on first use
    /// and recording the binary's sha256 for diagnostics. Blocking (runs
    /// the engine's `--help`); callers keep it off the UI thread.
    pub fn capabilities_for(&mut self, binary: &Path) -> Capabilities {
        let caps = self.capability_cache.get_or_probe(binary);
        self.engine_sha256 = self
            .capability_cache
            .last_sha256()
            .map(str::to_string);
        caps
    }

    pub fn engine_status(&self) -> &EngineStatus {
        &self.engine_status
    }

    pub fn engine(&self) -> Option<&LegendaryCli> {
        self.engine.as_ref()
    }

    pub fn limit(&self) -> Option<u64> {
        self.limit
    }

    pub fn is_starting(&self) -> bool {
        self.starting
    }

    pub fn has_active_job(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(|job| !job.state.is_terminal())
    }

    /// Refuse a second start while one is running or being prepared.
    pub fn ensure_idle(&self) -> Result<(), String> {
        if self.starting {
            return Err("another job is already starting".to_string());
        }
        if let Some(job) = &self.job {
            if !job.state.is_terminal() {
                return Err(format!("a job is already running ({})", job.state));
            }
        }
        Ok(())
    }

    // -- queue -------------------------------------------------------------

    /// Create a `QUEUED` row and emit `edm://queue`.
    pub fn enqueue(&mut self, spec: &EnqueueSpec) -> Result<String, String> {
        let queue = self
            .queue()
            .ok_or_else(|| "persistence is not available".to_string())?;
        let job_id = queue.enqueue(spec).map_err(|err| err.to_string())?;
        self.emit_queue();
        Ok(job_id)
    }

    /// The queue as the UI renders it.
    pub fn queue_snapshots(&self) -> Result<Vec<JobSnapshot>, String> {
        let queue = self
            .queue()
            .ok_or_else(|| "persistence is not available".to_string())?;
        let rows = queue.list().map_err(|err| err.to_string())?;
        Ok(rows.iter().map(JobSnapshot::from_row).collect())
    }

    /// Snapshot of one stored row, whatever its state.
    pub fn queued_snapshot(&self, job_id: &str) -> Result<JobSnapshot, String> {
        let queue = self
            .queue()
            .ok_or_else(|| "persistence is not available".to_string())?;
        let row = queue
            .get(job_id)
            .map_err(|err| err.to_string())?
            .ok_or_else(|| format!("job {job_id} not found"))?;
        Ok(JobSnapshot::from_row(&row))
    }

    /// `QUEUED -> CANCELLED` for one waiting job; a `PAUSED` row (whose
    /// process may be gone) is removed the same direct way.
    pub fn remove_queued(&mut self, job_id: &str) -> Result<(), String> {
        let queue = self
            .queue()
            .ok_or_else(|| "persistence is not available".to_string())?;
        queue.remove(job_id).map_err(|err| err.to_string())?;
        // Keep an in-memory paused job for this row in step with the row.
        let mut proxy_to_shutdown = None;
        if let Some(job) = self.job.as_mut() {
            if job.id == job_id && job.state == JobState::Paused {
                apply_event(job, JobEvent::CancelConfirmed);
                job.paused = false;
                job.supervisor = None;
                proxy_to_shutdown = job.proxy.take();
            }
        }
        if let Some(proxy) = proxy_to_shutdown {
            proxy.shutdown();
        }
        self.emit_state();
        self.emit_queue();
        Ok(())
    }

    /// Set an explicit priority; higher runs first.
    pub fn reorder_queued(&mut self, job_id: &str, priority: i64) -> Result<(), String> {
        let queue = self
            .queue()
            .ok_or_else(|| "persistence is not available".to_string())?;
        queue
            .reorder(job_id, priority)
            .map_err(|err| err.to_string())?;
        self.emit_queue();
        Ok(())
    }

    /// Move one waiting job ahead of every other.
    pub fn prioritize_queued(&mut self, job_id: &str) -> Result<(), String> {
        let queue = self
            .queue()
            .ok_or_else(|| "persistence is not available".to_string())?;
        queue.prioritize(job_id).map_err(|err| err.to_string())?;
        self.emit_queue();
        Ok(())
    }

    /// Pause or resume the whole queue; survives a restart.
    pub fn set_queue_paused(&mut self, paused: bool) -> Result<(), String> {
        let queue = self
            .queue()
            .ok_or_else(|| "persistence is not available".to_string())?;
        queue.set_paused(paused).map_err(|err| err.to_string())?;
        self.queue_paused = paused;
        self.emit_queue();
        Ok(())
    }

    /// Atomically reorder waiting jobs so `ids` order is the run order.
    pub fn reorder_queue(&mut self, ids: &[String]) -> Result<(), String> {
        let queue = self
            .queue()
            .ok_or_else(|| "persistence is not available".to_string())?;
        queue.reorder_all(ids).map_err(|err| err.to_string())?;
        self.emit_queue();
        Ok(())
    }

    /// Is driver auto-start currently enabled? (Mirror of the persisted setting.)
    pub fn queue_auto_start(&self) -> bool {
        self.queue_auto_start
    }

    /// Re-read the persisted `queue.auto_start` setting and refresh the mirror.
    pub fn read_queue_auto_start(&mut self) -> Result<bool, String> {
        let queue = self
            .queue()
            .ok_or_else(|| "persistence is not available".to_string())?;
        let enabled = queue.auto_start().map_err(|err| err.to_string())?;
        self.queue_auto_start = enabled;
        Ok(enabled)
    }

    /// Enable or disable driver auto-start; persists across restarts.
    /// Manual starts still work when disabled.
    pub fn set_queue_auto_start(&mut self, enabled: bool) -> Result<(), String> {
        let queue = self
            .queue()
            .ok_or_else(|| "persistence is not available".to_string())?;
        queue
            .set_auto_start(enabled)
            .map_err(|err| err.to_string())?;
        self.queue_auto_start = enabled;
        self.emit_queue();
        Ok(())
    }

    /// The persisted preferences (FR-05/FR-06), read fresh from SQLite.
    pub fn prefs(&self) -> Result<Prefs, String> {
        match &self.db {
            Some(db) => {
                use crate::configuration::settings;
                Ok(Prefs {
                    limit_bytes_per_sec: settings::bandwidth_limit(db)
                        .map_err(|err| err.to_string())?,
                    max_workers: settings::max_workers(db).map_err(|err| err.to_string())?,
                    dl_timeout_sec: settings::dl_timeout_sec(db)
                        .map_err(|err| err.to_string())?,
                    max_shared_memory_mib: settings::max_shared_memory_mib(db)
                        .map_err(|err| err.to_string())?,
                    preferred_cdn: settings::preferred_cdn(db)
                        .map_err(|err| err.to_string())?,
                    skip_sdl: settings::skip_sdl(db).map_err(|err| err.to_string())?,
                    install_tags: settings::install_tags(db).map_err(|err| err.to_string())?,
                    install_dir: settings::install_dir(db).map_err(|err| err.to_string())?,
                })
            }
            None => Ok(Prefs {
                limit_bytes_per_sec: self.limit,
                max_workers: self.max_workers_pref,
                dl_timeout_sec: self.dl_timeout_pref,
                max_shared_memory_mib: self.max_shared_memory_pref,
                preferred_cdn: self.preferred_cdn_pref.clone(),
                skip_sdl: self.skip_sdl_pref,
                install_tags: self.install_tags_pref.clone(),
                install_dir: self.install_dir_pref.clone(),
            }),
        }
    }

    /// Apply a partial preference update and return the stored prefs:
    /// absent fields stay unchanged, explicit `null` clears (unlimited /
    /// engine default).
    pub fn set_prefs(&mut self, update: &PrefsUpdate) -> Result<Prefs, String> {
        use crate::configuration::settings;
        if let Some(limit) = update.limit_bytes_per_sec {
            if let Some(db) = &self.db {
                settings::set_bandwidth_limit(db, limit).map_err(|err| err.to_string())?;
            }
            self.limit = limit;
        }
        if let Some(workers) = update.max_workers {
            if let Some(db) = &self.db {
                settings::set_max_workers(db, workers).map_err(|err| err.to_string())?;
            }
            self.max_workers_pref = workers;
        }
        if let Some(timeout) = update.dl_timeout_sec {
            if let Some(db) = &self.db {
                settings::set_dl_timeout_sec(db, timeout).map_err(|err| err.to_string())?;
            }
            self.dl_timeout_pref = timeout;
        }
        if let Some(mib) = update.max_shared_memory_mib {
            if let Some(db) = &self.db {
                settings::set_max_shared_memory_mib(db, mib).map_err(|err| err.to_string())?;
            }
            self.max_shared_memory_pref = mib;
        }
        if let Some(cdn) = &update.preferred_cdn {
            if let Some(db) = &self.db {
                settings::set_preferred_cdn(db, cdn.clone()).map_err(|err| err.to_string())?;
            }
            self.preferred_cdn_pref = cdn.clone();
        }
        if let Some(skip) = update.skip_sdl {
            if let Some(db) = &self.db {
                settings::set_skip_sdl(db, skip).map_err(|err| err.to_string())?;
            }
            self.skip_sdl_pref = skip;
        }
        if let Some(tags) = &update.install_tags {
            if let Some(db) = &self.db {
                settings::set_install_tags(db, tags).map_err(|err| err.to_string())?;
            }
            self.install_tags_pref = tags.clone();
        }
        if let Some(dir) = &update.install_dir {
            if let Some(db) = &self.db {
                settings::set_install_dir(db, dir.clone()).map_err(|err| err.to_string())?;
            }
            self.install_dir_pref = dir.clone();
        }
        self.prefs()
    }

    /// Start options with persisted preferences filling absent fields.
    pub fn effective_start_options(&self, options: StartOptions) -> StartOptions {
        resolve_with_prefs(&options, &self.prefs().unwrap_or_default())
    }

    /// The persisted window-close behavior (FR-09), mirrored at attach and
    /// on every [`JobManager::set_close_behavior`].
    pub fn close_behavior(&self) -> CloseBehavior {
        self.close_behavior
    }

    /// Persist a new close behavior and refresh the mirror. Validation of
    /// the frontend token happens in the command layer
    /// ([`CloseBehavior::parse`]).
    pub fn set_close_behavior(&mut self, behavior: CloseBehavior) -> Result<(), String> {
        if let Some(db) = &self.db {
            crate::configuration::settings::set_close_behavior(db, behavior)
                .map_err(|err| err.to_string())?;
        }
        self.close_behavior = behavior;
        Ok(())
    }

    /// Every history row, newest first (FR-08).
    pub fn history_rows(&self) -> Result<Vec<HistoryRow>, String> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| "persistence is not available".to_string())?;
        Ok(repo::list_history(db)
            .map_err(|err| err.to_string())?
            .iter()
            .map(HistoryRow::from_record)
            .collect())
    }

    /// Delete one history row; returns the refreshed list, newest first.
    pub fn delete_history(&mut self, id: &str) -> Result<Vec<HistoryRow>, String> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| "persistence is not available".to_string())?;
        repo::delete_history(db, id).map_err(|err| err.to_string())?;
        self.history_rows()
    }

    /// Delete every history row; returns the refreshed (empty) list.
    pub fn clear_history(&mut self) -> Result<Vec<HistoryRow>, String> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| "persistence is not available".to_string())?;
        repo::clear_history(db).map_err(|err| err.to_string())?;
        self.history_rows()
    }

    /// Claim the single slot for the next `QUEUED` job, if one may run.
    ///
    /// Returns `None` when the queue is paused, a job is active or being
    /// prepared, or nothing is waiting. The caller must either start the job
    /// (`begin_start_with_id`) or release the slot (`release_slot`).
    pub fn start_next(&mut self) -> Result<Option<PendingStart>, String> {
        if self.queue_paused || !self.queue_auto_start || self.starting || self.has_active_job() {
            return Ok(None);
        }
        let queue = self
            .queue()
            .ok_or_else(|| "persistence is not available".to_string())?;
        // Due RECOVERING rows (retry backoff elapsed) re-enter the queue
        // before the driver picks the next job.
        queue
            .promote_due_recovering()
            .map_err(|err| err.to_string())?;
        let Some(row) = queue.next().map_err(|err| err.to_string())? else {
            return Ok(None);
        };
        self.starting = true;
        let argv = row.argv();
        Ok(Some(PendingStart {
            job_id: row.id,
            app_name: row.app_name,
            argv,
            limit_bytes_per_s: row.limit_bytes_per_s,
        }))
    }

    /// Shorten the stall watchdog for a job about to start. Test-only in
    /// spirit: production keeps [`STALL_THRESHOLD`] (120 s).
    pub fn set_stall_threshold_for_test(&mut self, threshold: Duration) {
        self.stall_threshold = threshold;
    }

    /// Persist the spawned group's pgid/start ticks right after spawn,
    /// before the `ANALYZING` transition is recorded (pid-reuse guard).
    pub fn record_spawn_pgid(&self, job_id: &str, pgid: i32, start_ticks: u64) {
        let Some(db) = &self.db else { return };
        if let Err(err) = repo::set_job_pgid(db, job_id, pgid, start_ticks) {
            log::warn!("job {job_id}: cannot record the pgid: {err}");
        }
    }

    /// Reserve the slot before a start that is being prepared (the command
    /// path), so the queue driver cannot claim it in the meantime.
    pub fn reserve(&mut self) -> Result<(), String> {
        self.ensure_idle()?;
        self.starting = true;
        Ok(())
    }

    /// Give back a reservation whose start was abandoned before it began.
    pub fn release_slot(&mut self) {
        self.starting = false;
    }

    // -- start -------------------------------------------------------------

    /// Create the in-memory job for the row `job_id` and move it
    /// `QUEUED -> PREPARING`, persisting the transition.
    ///
    /// `job_id` is the `QUEUED` row the queue already created.
    pub fn begin_start_with_id(
        &mut self,
        job_id: String,
        app_name: String,
        options: StartOptions,
        total_bytes: Option<u64>,
        argv: Vec<OsString>,
        bucket: Arc<SharedBucket>,
    ) -> Result<(), String> {
        if let Some(job) = &self.job {
            if !job.state.is_terminal() {
                return Err(format!("a job is already running ({})", job.state));
            }
        }
        let now = Instant::now();
        let existing = self
            .db
            .as_ref()
            .and_then(|db| repo::get_job(db, &job_id).ok().flatten());
        let attempt = existing.as_ref().map(|row| row.attempt).unwrap_or(0);
        let not_before = existing.as_ref().and_then(|row| row.not_before);
        let operation = existing
            .as_ref()
            .map(|row| JobOperation::from_db(&row.operation))
            .unwrap_or_else(|| operation_from_argv(&argv));
        let stall_threshold = self.stall_threshold;
        let job = Job {
            id: job_id,
            app_name,
            operation,
            state: JobState::Queued,
            state_before_pause: None,
            cancel_pending: false,
            paused: false,
            limit: options.limit_bytes_per_sec,
            error: None,
            argv: argv
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect(),
            pgid: None,
            total_bytes,
            supervisor: None,
            proxy: None,
            proxy_attached: false,
            attempt,
            exit_code: None,
            exit_signal: None,
            next_attempt_at: None,
            not_before,
            proxy_down_bytes: None,
            last_activity_at: now,
            last_proxy_total: None,
            stall_threshold,
            stall_pending: false,
            engine_down_bytes_s: None,
            bucket: Arc::clone(&bucket),
            aggregator: Aggregator::new(bucket),
            last_tick: Tick::default(),
            last_metrics_emit: now.checked_sub(METRICS_INTERVAL).unwrap_or(now),
            last_tick_at: now.checked_sub(TICK_INTERVAL).unwrap_or(now),
        };
        self.job = Some(job);
        self.starting = true;
        self.apply_and_emit(JobEvent::JobStarted);
        log::info!(
            "job {}: starting {} for {}",
            self.job.as_ref().map_or("?", |job| job.id.as_str()),
            self.job.as_ref().map_or("update", |job| job.operation.as_str()),
            self.job.as_ref().map_or("?", |job| job.app_name.as_str())
        );
        Ok(())
    }

    /// Create the job row and move it `QUEUED -> PREPARING`, emitting both.
    ///
    /// Kept for callers without a persisted row (unit tests): production code
    /// enqueues first and uses [`JobManager::begin_start_with_id`].
    pub fn begin_start(
        &mut self,
        app_name: String,
        options: StartOptions,
        total_bytes: Option<u64>,
        argv: Vec<OsString>,
        bucket: Arc<SharedBucket>,
    ) -> Result<(), String> {
        self.ensure_idle()?;
        self.begin_start_with_id(next_job_id(), app_name, options, total_bytes, argv, bucket)
    }

    /// Attach the running proxy and engine, then move `PREPARING -> ANALYZING`.
    pub fn complete_start(&mut self, spawn: JobSpawn) -> JobSnapshot {
        let JobSpawn { proxy, supervisor } = spawn;
        self.starting = false;
        let pgid = supervisor.pgid();
        let start_ticks = supervisor.start_ticks().ok();
        if let Some(job) = self.job.as_mut() {
            let counters = proxy.counters();
            // The totals line is read before the relay is attached: keep the
            // delta total when the aggregator is rebuilt for this job.
            let known_total = job.aggregator.total_bytes();
            job.aggregator = Aggregator::with_counters(Arc::clone(&job.bucket), counters);
            job.aggregator.set_total_bytes(known_total);
            job.aggregator.set_pgid(Some(pgid));
            job.pgid = Some(pgid);
            job.last_activity_at = Instant::now();
            job.last_proxy_total = None;
            job.proxy = Some(proxy);
            job.proxy_attached = true;
            job.supervisor = Some(Arc::new(StdMutex::new(supervisor)));
        }
        // pid-reuse guard: the group id alone is not enough (§3, §8).
        if let (Some(db), Some(ticks)) = (&self.db, start_ticks) {
            if let Some(job) = self.job.as_ref() {
                if let Err(err) = repo::set_job_pgid(db, &job.id, pgid, ticks) {
                    log::warn!("job {}: cannot record the pgid: {err}", job.id);
                }
            }
        }
        self.apply_and_emit(JobEvent::PreflightOk);
        self.job_status()
    }

    /// Mark a start that failed before the engine ran as `FAILED`.
    pub fn abort_start(&mut self, message: String) {
        self.starting = false;
        let mut emit = false;
        if let Some(job) = self.job.as_mut() {
            emit = apply_event(job, JobEvent::ChildFailedPermanent);
            job.error = Some(message.clone());
        }
        self.last_error = Some(message);
        if emit {
            self.record(JobEvent::ChildFailedPermanent);
            self.emit_state();
            self.emit_queue();
        }
    }

    /// Current snapshot; `IDLE` when no job exists.
    pub fn job_status(&self) -> JobSnapshot {
        self.current_snapshot()
            .unwrap_or_else(|| JobSnapshot::idle(self.limit))
    }

    /// Is this job id the one the monitor still owns?
    pub fn owns_job(&self, job_id: &str) -> bool {
        self.job.as_ref().is_some_and(|job| job.id == job_id)
    }

    /// Is this job finished (or replaced), so its monitor can stop?
    pub fn job_finished(&self, job_id: &str) -> bool {
        match &self.job {
            Some(job) => {
                job.id != job_id || job.state.is_terminal() || job.supervisor.is_none()
            }
            None => true,
        }
    }

    /// One monitor iteration: drain progress, tick metrics, detect exit.
    ///
    /// A non-zero exit is classified from the stderr tail: transient
    /// failures go to `RECOVERING` with a backoff `next_attempt_at` while
    /// attempts remain (`retry_exhausted` -> `FAILED` at the limit),
    /// permanent ones to `FAILED`. The exit code/signal is persisted either
    /// way. A stalled `DOWNLOADING` job (no progress sample and no proxy
    /// byte delta for the stall threshold) gets the cancellation ladder and
    /// a transient outcome unless its tail names a permanent cause.
    pub fn pump(&mut self, job_id: &str) {
        let mut state_changed = false;
        let mut metrics_due = false;
        let mut applied_events: Vec<JobEvent> = Vec::new();
        // Transient scheduling drops the in-memory job after persisting
        // RECOVERING, so the queue driver can promote and claim the row.
        let mut clear_recovering_job = false;
        let finished;
        {
            let Some(job) = self.job.as_mut() else {
                return;
            };
            if job.id != job_id || job.state.is_terminal() {
                return;
            }

            let mut sample_seen = false;
            let mut termination = None;
            let mut tail_text = String::new();
            if let Some(supervisor) = job.supervisor.clone() {
                if let Ok(mut handle) = supervisor.try_lock() {
                    while let Some(event) = handle.try_recv_progress() {
                        match event {
                            ProgressEvent::Sample(sample) => {
                                job.engine_down_bytes_s =
                                    sample.download_raw_mib_s.map(mib_to_bytes);
                                job.aggregator.ingest(sample);
                                sample_seen = true;
                            }
                        }
                    }
                    match handle.try_wait() {
                        Ok(term) => {
                            termination = term;
                            if term.is_some() {
                                tail_text = handle.wait_stderr_tail_text(Duration::from_millis(500));
                            }
                        }
                        Err(err) => log::warn!("job {}: cannot poll the engine: {err}", job.id),
                    }
                }
            }

            if sample_seen {
                job.last_activity_at = Instant::now();
            }
            if sample_seen
                && job.state == JobState::Analyzing
                && apply_event(job, JobEvent::DownloadStarted)
            {
                state_changed = true;
                applied_events.push(JobEvent::DownloadStarted);
            }

            // Proxy activity counts for the stall watchdog even when the
            // engine's stderr parser sees nothing.
            if let Some(proxy) = &job.proxy {
                let total = proxy.counters().bytes_down() + proxy.counters().bytes_up();
                if job.last_proxy_total.is_some_and(|previous| total > previous) {
                    job.last_activity_at = Instant::now();
                }
                job.last_proxy_total = Some(total);
            }

            if job.last_tick_at.elapsed() >= TICK_INTERVAL {
                job.last_tick = job.aggregator.tick();
                job.last_tick_at = Instant::now();
            }

            if job.last_metrics_emit.elapsed() >= METRICS_INTERVAL {
                job.last_metrics_emit = Instant::now();
                metrics_due = true;
            }

            // Stall watchdog: run the same cancellation ladder the cancel
            // command uses, off-thread, and let the termination branch
            // below classify the outcome.
            if job.state == JobState::Downloading
                && !job.cancel_pending
                && !job.stall_pending
                && job.supervisor.is_some()
                && job.last_activity_at.elapsed() >= job.stall_threshold
            {
                job.stall_pending = true;
                log::warn!(
                    "job {}: stalled (no progress or proxy traffic for {:?}); cancelling engine",
                    job.id,
                    job.stall_threshold
                );
                if let Some(supervisor) = job.supervisor.clone() {
                    std::thread::spawn(move || {
                        let handle = lock(&supervisor);
                        if let Err(err) = handle.cancel() {
                            log::warn!("stall watchdog: cancellation failed: {err}");
                        }
                    });
                }
            }

            if let Some(termination) = termination {
                job.exit_code = termination.code;
                job.exit_signal = termination.signal;
                if let Some(proxy) = &job.proxy {
                    job.proxy_down_bytes = Some(proxy.counters().bytes_down());
                }
                // The cancellation task owns the transition while a ladder
                // runs; it reuses this same handle.
                if !job.cancel_pending {
                    let stalled = job.stall_pending;
                    if termination.success() && !stalled {
                        if apply_event(job, JobEvent::JobSucceeded) {
                            state_changed = true;
                            applied_events.push(JobEvent::JobSucceeded);
                        }
                    } else {
                        let class = if stalled {
                            if has_permanent_token(&tail_text) {
                                FailureClass::Permanent
                            } else {
                                FailureClass::Transient
                            }
                        } else {
                            classify_tail_termination(termination, &tail_text)
                        };
                        let applied = match class {
                            FailureClass::Transient if job.attempt < MAX_ATTEMPTS => {
                                let event = JobEvent::TransientFailed;
                                let ok = apply_event(job, event);
                                if ok {
                                    let backoff_ms =
                                        backoff_for_attempt(job.attempt).as_millis() as i64;
                                    job.next_attempt_at =
                                        Some(repo::now_ms().saturating_add(backoff_ms));
                                    job.error = Some(if stalled {
                                        format!(
                                            "engine stalled (no progress or proxy traffic); {}",
                                            describe_termination(termination)
                                        )
                                    } else {
                                        describe_termination(termination)
                                    });
                                    clear_recovering_job = true;
                                    applied_events.push(event);
                                }
                                ok
                            }
                            FailureClass::Transient => {
                                // At the attempt limit the transient event
                                // targets FAILED, recorded as retry_exhausted.
                                apply_event(job, JobEvent::TransientFailed);
                                let ok = apply_event(job, JobEvent::RetryExhausted);
                                if ok {
                                    job.next_attempt_at = None;
                                    job.error = Some(describe_termination(termination));
                                    applied_events.push(JobEvent::RetryExhausted);
                                }
                                ok
                            }
                            FailureClass::Permanent => {
                                let event = JobEvent::ChildFailedPermanent;
                                let ok = apply_event(job, event);
                                if ok {
                                    job.error = Some(describe_termination(termination));
                                    applied_events.push(event);
                                }
                                ok
                            }
                        };
                        state_changed |= applied;
                        if !applied {
                            // A paused job whose process is gone stays PAUSED
                            // (§5); resume_restart / cancel handle it from here.
                            job.error = Some(format!(
                                "the engine process ended while the job was {}; start the update again",
                                job.state
                            ));
                            state_changed = true;
                        }
                    }
                }
                // Engine gone: clear the worker count and take a post-exit
                // tick so snapshots stop reporting stale workers.
                job.aggregator.on_engine_exit();
                job.last_tick = job.aggregator.tick();
                job.supervisor = None;
            }

            finished = job.state.is_terminal() || job.supervisor.is_none();
        }

        for event in applied_events {
            self.record(event);
        }
        if state_changed {
            self.emit_state();
            self.emit_queue();
        }
        if metrics_due && !finished {
            self.emit_metrics();
        }
        if finished {
            self.cleanup_finished();
        }
        if clear_recovering_job
            && self
                .job
                .as_ref()
                .is_some_and(|job| job.id == job_id && job.state == JobState::Recovering)
        {
            self.job = None;
        }
    }

    fn cleanup_finished(&mut self) {
        if let Some(job) = self.job.as_mut() {
            job.supervisor = None;
            if let Some(proxy) = job.proxy.take() {
                proxy.shutdown();
            }
        }
    }

    // -- pause -------------------------------------------------------------

    pub fn begin_pause(&mut self) -> Result<PauseAction, String> {
        let outcome;
        let mut transitions = false;
        {
            let Some(job) = self.job.as_mut() else {
                return Err("no active job".to_string());
            };
            if job.state == JobState::Paused {
                return Ok(PauseAction::Already(Box::new(with_row_priority(
                    self.db.as_deref(),
                    job.snapshot(),
                ))));
            }
            if !can_transition(job.state, JobEvent::PauseRequested) {
                return Err(format!("cannot pause a job in state {}", job.state));
            }
            apply_event(job, JobEvent::PauseRequested);
            // Gate first, SIGSTOP second: the relay freezes before the engine
            // stops, so no byte can cross between the two.
            job.bucket.pause();
            log::info!("job {}: pause requested", job.id);
            outcome = match job.supervisor.clone() {
                Some(supervisor) => {
                    transitions = true;
                    Ok(PauseAction::Process(supervisor))
                }
                None => {
                    let message = "PauseFailed: the engine process is not available".to_string();
                    job.state = job.state_before_pause.unwrap_or(JobState::Downloading);
                    job.error = Some(message.clone());
                    job.bucket.resume();
                    Err(message)
                }
            };
        }
        if transitions {
            self.record(JobEvent::PauseRequested);
        }
        self.emit_state();
        if let Err(message) = &outcome {
            self.last_error = Some(message.clone());
        }
        outcome
    }

    pub fn confirm_pause(&mut self) -> JobSnapshot {
        let mut changed = false;
        if let Some(job) = self.job.as_mut() {
            if apply_event(job, JobEvent::PauseConfirmed) {
                changed = true;
                job.error = None;
                job.aggregator.pause();
                log::info!("job {}: paused", job.id);
            }
        }
        if changed {
            self.record(JobEvent::PauseConfirmed);
        }
        self.emit_state();
        self.job_status()
    }

    pub fn fail_pause(&mut self, message: String) -> String {
        if let Some(job) = self.job.as_mut() {
            job.state = job.state_before_pause.unwrap_or(JobState::Downloading);
            job.paused = false;
            job.bucket.resume();
            job.aggregator.resume();
            job.error = Some(message.clone());
        }
        log::warn!("pause failed: {message}");
        self.record_custom("pause_failed");
        self.last_error = Some(message.clone());
        self.emit_state();
        message
    }

    // -- resume ------------------------------------------------------------

    pub fn begin_resume(&mut self) -> Result<ResumeAction, String> {
        let outcome;
        let mut restarted = false;
        {
            let Some(job) = self.job.as_mut() else {
                return Err("no active job".to_string());
            };
            if job.state != JobState::Paused {
                return Ok(ResumeAction::Already(Box::new(with_row_priority(
                    self.db.as_deref(),
                    job.snapshot(),
                ))));
            }
            match job.supervisor.clone() {
                Some(supervisor) => {
                    outcome = Ok(ResumeAction::Process(supervisor));
                }
                None => {
                    // Process gone (ARCH §5 resume_restart): re-run the
                    // persisted argv through the queue instead of erroring.
                    if !apply_event(job, JobEvent::ResumeRestart) {
                        return Err(format!(
                            "cannot resume a job in state {}",
                            job.state
                        ));
                    }
                    job.error = None;
                    job.next_attempt_at = None;
                    restarted = true;
                    outcome = Ok(ResumeAction::Already(Box::new(with_row_priority(
                        self.db.as_deref(),
                        job.snapshot(),
                    ))));
                }
            }
        }
        if restarted {
            self.record(JobEvent::ResumeRestart);
            // The queue driver claims the QUEUED row and starts it fresh;
            // holding it here would block the single slot.
            self.job = None;
            self.emit_queue();
        }
        outcome
    }

    pub fn confirm_resume(&mut self) -> JobSnapshot {
        let mut changed = false;
        if let Some(job) = self.job.as_mut() {
            // Order: SIGCONT first (command layer), gate second.
            job.bucket.resume();
            if apply_event(job, JobEvent::ResumeConfirmed) {
                changed = true;
                job.error = None;
                job.aggregator.resume();
                log::info!("job {}: resumed", job.id);
            }
        }
        if changed {
            self.record(JobEvent::ResumeConfirmed);
        }
        self.emit_state();
        self.job_status()
    }

    pub fn fail_resume(&mut self, message: String) -> String {
        if let Some(job) = self.job.as_mut() {
            job.error = Some(message.clone());
        }
        log::warn!("resume failed: {message}");
        self.last_error = Some(message.clone());
        self.emit_state();
        message
    }

    // -- cancel ------------------------------------------------------------

    /// Cancel a persisted `PAUSED` row that has no in-memory supervisor.
    /// `None` when there is no database or no such row. A still-live
    /// recorded group is terminated first (verified ladder), then the row
    /// becomes `CANCELLED` directly via `cancel_confirmed`.
    fn cancel_paused_row_in_db(&mut self) -> Option<Result<CancelAction, String>> {
        let db = self.db.clone()?;
        let row = repo::list_jobs_in_state(&db, "PAUSED").ok()?.into_iter().next()?;
        if let (Some(pgid), Some(ticks)) = (row.pgid, row.child_start_ticks) {
            crate::downloads::supervisor::cleanup_group_verified(pgid, ticks);
        }
        let now = repo::now_ms();
        let update = StateUpdate {
            state: "CANCELLED",
            finished_at: Some(now),
            next_attempt_at: Some(None),
            event: "cancel_confirmed",
            payload: Some(r#"{"event":"cancel_confirmed","state":"CANCELLED"}"#),
            at: now,
            ..StateUpdate::default()
        };
        let history = HistoryInsert {
            job_id: &row.id,
            finished_at: now,
            bytes_total: None,
            avg_bytes_per_s: None,
            peak_bytes_per_s: None,
            final_state: "CANCELLED",
            error_class: None,
        };
        if let Err(err) = queue::mark_terminal(&db, &update, &history) {
            return Some(Err(format!("cannot cancel the paused job: {err}")));
        }
        let updated = repo::get_job(&db, &row.id)
            .ok()
            .flatten()
            .unwrap_or(row);
        self.emit_queue();
        Some(Ok(CancelAction::Done(JobSnapshot::from_row(&updated))))
    }

    pub fn begin_cancel(&mut self) -> Result<CancelAction, String> {
        // No in-memory job (e.g. after a restart) but the database holds a
        // PAUSED row: with no live supervisor it is cancelled directly.
        if self.job.is_none() {
            if let Some(outcome) = self.cancel_paused_row_in_db() {
                return outcome;
            }
        }
        let outcome;
        let transition: Option<JobEvent>;
        {
            let Some(job) = self.job.as_mut() else {
                return Err("no active job".to_string());
            };
            if job.state.is_terminal() {
                return Err("the job already finished".to_string());
            }
            if job.cancel_pending {
                return Ok(CancelAction::Done(with_row_priority(
                    self.db.as_deref(),
                    job.snapshot(),
                )));
            }
            if job.state == JobState::Queued {
                apply_event(job, JobEvent::JobCancelled);
                job.error = None;
                transition = Some(JobEvent::JobCancelled);
                outcome = Ok(CancelAction::Done(with_row_priority(
                    self.db.as_deref(),
                    job.snapshot(),
                )));
            } else if !apply_event(job, JobEvent::CancelRequested) {
                return Err(format!("cannot cancel a job in state {}", job.state));
            } else {
                // A paused job must be running for the ladder; opening the
                // gate also releases any tunnel parked in `acquire`.
                job.bucket.resume();
                log::info!("job {}: cancel requested", job.id);
                outcome = match job.supervisor.clone() {
                    Some(supervisor) => {
                        transition = Some(JobEvent::CancelRequested);
                        Ok(CancelAction::Process {
                            supervisor,
                            job_id: job.id.clone(),
                            snapshot: with_row_priority(self.db.as_deref(), job.snapshot()),
                        })
                    }
                    None => {
                        apply_event(job, JobEvent::CancelConfirmed);
                        job.error = None;
                        transition = Some(JobEvent::CancelConfirmed);
                        Ok(CancelAction::Done(with_row_priority(
                            self.db.as_deref(),
                            job.snapshot(),
                        )))
                    }
                };
            }
        }
        if let Some(event) = transition {
            self.record(event);
        }
        self.emit_state();
        self.emit_queue();
        outcome
    }

    /// Finalise a cancellation after the supervisor ladder returned.
    pub fn finish_cancel(&mut self, job_id: &str, outcome: Result<(), String>) {
        let emit;
        let mut new_error = None;
        let event: Option<JobEvent>;
        {
            let Some(job) = self.job.as_mut() else {
                return;
            };
            if job.id != job_id || job.state.is_terminal() {
                return;
            }
            match outcome {
                Ok(()) => {
                    emit = apply_event(job, JobEvent::CancelConfirmed);
                    job.error = None;
                    event = Some(JobEvent::CancelConfirmed);
                    log::info!("job {}: cancelled", job.id);
                }
                Err(message) => {
                    let text = format!("cancel failed: {message}");
                    emit = apply_event(job, JobEvent::ChildFailedPermanent);
                    job.error = Some(text.clone());
                    event = Some(JobEvent::ChildFailedPermanent);
                    new_error = Some(text);
                }
            }
            job.paused = false;
            job.bucket.resume();
            job.next_attempt_at = None;
            // Persist how the engine actually ended; the ladder stored the
            // termination in the handle before returning.
            if let Some(supervisor) = &job.supervisor {
                if let Ok(handle) = supervisor.try_lock() {
                    if let Ok(Some(term)) = handle.try_wait() {
                        job.exit_code = term.code;
                        job.exit_signal = term.signal;
                    }
                }
            }
            if let Some(proxy) = &job.proxy {
                job.proxy_down_bytes = Some(proxy.counters().bytes_down());
            }
            job.aggregator.on_engine_exit();
            job.last_tick = job.aggregator.tick();
            job.supervisor = None;
            if let Some(proxy) = job.proxy.take() {
                proxy.shutdown();
            }
        }
        if let Some(error) = new_error {
            self.last_error = Some(error);
        }
        if emit {
            if let Some(event) = event {
                self.record(event);
            }
            self.emit_state();
            self.emit_queue();
        }
    }

    /// Live bandwidth change: swap the bucket rate and the recorded setting.
    pub fn set_limit(&mut self, limit: Option<u64>) -> JobSnapshot {
        self.limit = limit;
        if let Some(db) = &self.db {
            if let Err(err) = crate::configuration::settings::set_bandwidth_limit(db, limit) {
                log::warn!("cannot persist the bandwidth limit: {err}");
            }
        }
        let mut emit = false;
        if let Some(job) = self.job.as_mut() {
            job.bucket.set_rate(limit.unwrap_or(0));
            job.limit = limit;
            emit = !job.state.is_terminal();
        }
        log::info!(
            "bandwidth limit set to {}",
            limit
                .map(|bytes| format!("{bytes} B/s"))
                .unwrap_or_else(|| "unlimited".to_string())
        );
        if emit {
            self.emit_metrics();
        }
        self.job_status()
    }

    /// Detach the process handles for application shutdown.
    pub fn take_runtime(&mut self) -> Option<RuntimeHandles> {
        self.mark_app_quit();
        let job = self.job.as_mut()?;
        let supervisor = job.supervisor.take();
        let proxy = job.proxy.take();
        if supervisor.is_none() && proxy.is_none() {
            return None;
        }
        Some(RuntimeHandles { supervisor, proxy })
    }

    /// Record that the application quit while the job was still running, so
    /// the next start knows this was a quit and not a crash (§5).
    fn mark_app_quit(&self) {
        let (Some(db), Some(job)) = (&self.db, self.job.as_ref()) else {
            return;
        };
        if job.state.is_terminal() {
            return;
        }
        if let Err(err) = repo::set_interrupt_reason(db, &job.id, "app_quit") {
            log::warn!("job {}: cannot record app_quit: {err}", job.id);
        }
    }

    // -- diagnostics -------------------------------------------------------

    /// Job- and setting-level diagnostics, one line each.
    pub fn diagnostic_lines(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "bandwidth limit: {}",
            self.limit
                .map(|bytes| format!("{bytes} B/s"))
                .unwrap_or_else(|| "unlimited".to_string())
        )];
        lines.push(format!(
            "engine version: {}",
            self.engine_status
                .version
                .as_deref()
                .unwrap_or("unknown")
        ));
        if let Some(version) = &self.engine_status.version {
            if version != VERIFIED_ENGINE_VERSION {
                lines.push(format!(
                    "engine version note: {version} differs from verified \
                     {VERIFIED_ENGINE_VERSION}; flags come from --help probing"
                ));
            }
        }
        lines.push(format!(
            "engine binary sha256: {}",
            self.engine_sha256.as_deref().unwrap_or("unknown")
        ));
        match &self.job {
            Some(job) => {
                lines.push(format!("job id: {}", job.id));
                lines.push(format!("job app: {}", job.app_name));
                lines.push(format!("job operation: {}", job.operation.as_str()));
                lines.push(format!("job state: {}", job.state));
                lines.push(format!(
                    "job argv: {}",
                    serde_json::to_string(&job.argv)
                        .unwrap_or_else(|_| "unavailable".to_string())
                ));
                lines.push(format!(
                    "job pgid: {}",
                    job.pgid
                        .map(|pgid| pgid.to_string())
                        .unwrap_or_else(|| "unavailable".to_string())
                ));
                lines.push(format!("job paused: {}", job.paused));
                lines.push(format!(
                    "job limit: {}",
                    job.limit
                        .map(|bytes| format!("{bytes} B/s"))
                        .unwrap_or_else(|| "unlimited".to_string())
                ));
                if let Some(error) = &job.error {
                    lines.push(format!("job error: {error}"));
                }
            }
            None => lines.push("job state: IDLE".to_string()),
        }
        if let Some(error) = &self.last_error {
            lines.push(format!("last error: {error}"));
        }
        lines
    }

    // -- emission ----------------------------------------------------------

    fn emit_state(&mut self) {
        if let Some(snapshot) = self.current_snapshot() {
            self.sink.state(&snapshot);
        }
    }

    fn emit_metrics(&mut self) {
        if let Some(snapshot) = self.current_snapshot() {
            self.sink.metrics(&snapshot);
        }
    }

    /// `edm://queue`: the whole queue, ordered as it would be served.
    fn emit_queue(&mut self) {
        let Some(db) = self.db.clone() else {
            return;
        };
        match repo::list_queue(&db) {
            Ok(rows) => {
                let snapshots: Vec<JobSnapshot> =
                    rows.iter().map(JobSnapshot::from_row).collect();
                self.sink.queue(&snapshots);
            }
            Err(err) => log::warn!("cannot read the queue for edm://queue: {err}"),
        }
    }

    fn current_snapshot(&self) -> Option<JobSnapshot> {
        self.job
            .as_ref()
            .map(|job| with_row_priority(self.db.as_deref(), job.snapshot()))
    }

    fn apply_and_emit(&mut self, event: JobEvent) -> bool {
        let changed = match self.job.as_mut() {
            Some(job) => apply_event(job, event),
            None => false,
        };
        if changed {
            self.record(event);
            self.emit_state();
            self.emit_queue();
        }
        changed
    }

    /// Persist the transition that just happened to the in-memory job.
    fn record(&self, event: JobEvent) {
        self.persist_job(&event.to_string());
    }

    /// Persist a state write that has no §5 event (a pause that failed and
    /// reverted). `job_events` still explains the row.
    fn record_custom(&self, event_name: &str) {
        self.persist_job(event_name);
    }

    fn persist_job(&self, event_name: &str) {
        let (Some(db), Some(job)) = (&self.db, self.job.as_ref()) else {
            return;
        };
        let now = repo::now_ms();
        let state = job.state.to_string();
        let before = job.state_before_pause.map(|state| state.to_string());
        // The terminal write is gated on the event that *caused* the
        // terminal state, not on the current state: `pump` applies a whole
        // batch (e.g. DownloadStarted + JobSucceeded) and only then records
        // each event, so every record in the batch sees the final state.
        // Gating on state would write history (and notify) for the batch's
        // first event and fail the duplicate insert on the second.
        let terminal = matches!(
            event_name,
            "job_succeeded"
                | "child_failed_permanent"
                | "retry_exhausted"
                | "cancel_confirmed"
                | "job_cancelled"
        );
        let error_class = error_class_for_event(event_name);
        let payload = serde_json::json!({
            "event": event_name,
            "state": state,
            "error": job.error,
        })
        .to_string();
        let update = StateUpdate {
            state: &state,
            state_before_pause: before.as_deref(),
            started_at: (event_name == "job_started").then_some(now),
            finished_at: terminal.then_some(now),
            attempt: None,
            exit_code: Some(job.exit_code),
            exit_signal: Some(job.exit_signal),
            next_attempt_at: Some(job.next_attempt_at),
            error_class: Some(error_class),
            interrupt_reason: None,
            event: event_name,
            payload: Some(&payload),
            at: now,
        };
        // Notify only on the event that caused COMPLETED/FAILED (FR-09),
        // once the write below lands; CANCELLED stays silent. Same batching
        // reason as `terminal` above: exactly one event per batch qualifies.
        let finished_snapshot = matches!(
            event_name,
            "job_succeeded" | "child_failed_permanent" | "retry_exhausted"
        )
        .then(|| with_row_priority(self.db.as_deref(), job.snapshot()));
        let outcome = if terminal {
            // History bytes prefer the proxy's measured counter when the
            // proxy was attached; engine MiB is only the fallback.
            let history_bytes = if job.proxy_attached {
                job.proxy_down_bytes.or_else(|| {
                    job.proxy
                        .as_ref()
                        .map(|proxy| proxy.counters().bytes_down())
                })
            } else {
                job.last_tick.downloaded_mib.map(mib_to_bytes)
            };
            let history = HistoryInsert {
                job_id: &job.id,
                finished_at: now,
                bytes_total: history_bytes,
                avg_bytes_per_s: job.aggregator.avg_down_bytes_s().map(|rate| rate as u64),
                peak_bytes_per_s: job.aggregator.peak_down_bytes_s(),
                final_state: &state,
                error_class,
            };
            queue::mark_terminal(db, &update, &history)
        } else {
            repo::update_job_state(db, &job.id, &update)
        };
        match outcome {
            Ok(_) => {
                if let Some(snapshot) = finished_snapshot {
                    self.sink.job_finished(&snapshot);
                }
            }
            Err(err) => log::warn!("job {}: cannot persist {event_name}: {err}", job.id),
        }
    }
}

/// Fill a snapshot's `priority` from its persisted row.
///
/// The in-memory [`Job`] deliberately carries no queue metadata, so the value
/// is read once per snapshot. A missing row (finished and pruned) or a manager
/// without a database leaves the `0` default; nothing is invented.
fn with_row_priority(db: Option<&Db>, mut snapshot: JobSnapshot) -> JobSnapshot {
    let Some(db) = db else {
        return snapshot;
    };
    match repo::get_job(db, &snapshot.id) {
        Ok(Some(row)) => snapshot.priority = row.priority,
        Ok(None) => {}
        Err(err) => log::warn!("cannot read the priority of {}: {err}", snapshot.id),
    }
    snapshot
}

/// Short token for `error_class` for a given event; `None` otherwise.
fn error_class_for_event(event_name: &str) -> Option<&'static str> {
    match event_name {
        "child_failed_permanent" => Some("engine_failed"),
        "retry_exhausted" => Some("retry_exhausted"),
        "transient_failed" => Some("transient"),
        _ => None,
    }
}

/// Monitor loop: one [`JobManager::pump`] every 100 ms until the job ends.
pub async fn monitor(manager: Arc<tokio::sync::Mutex<JobManager>>, job_id: String) {
    loop {
        tokio::time::sleep(MONITOR_INTERVAL).await;
        let mut guard = manager.lock().await;
        if !guard.owns_job(&job_id) {
            return;
        }
        guard.pump(&job_id);
        if guard.job_finished(&job_id) {
            return;
        }
    }
}

/// Longest allowed time for engine cleanup at application exit: the full
/// shared cancellation ladder (SIGINT grace + SIGTERM grace + SIGKILL
/// grace) plus a second of slack.
pub const EXIT_CLEANUP_TIMEOUT: Duration = Duration::from_secs(
    crate::downloads::supervisor::CANCEL_INT_GRACE.as_secs()
        + crate::downloads::supervisor::CANCEL_TERM_GRACE.as_secs()
        + crate::downloads::supervisor::CANCEL_KILL_GRACE.as_secs()
        + 1,
);

/// Cancel the active job with the SIGINT-first ladder and stop the proxy,
/// blocking the caller for at most [`EXIT_CLEANUP_TIMEOUT`]. The ladder
/// itself sends `SIGCONT` first for a paused/pausing group. On timeout a
/// `SIGKILL` is fired directly at the pgid before this process exits, so a
/// paused group is never left frozen behind.
pub fn shutdown_manager(manager: &tokio::sync::Mutex<JobManager>) {
    let extracted = {
        let mut guard = manager.blocking_lock();
        guard.take_runtime()
    };
    let Some(RuntimeHandles { supervisor, proxy }) = extracted else {
        return;
    };
    let pgid = supervisor.as_ref().map(|slot| lock(slot).pgid());
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if let Some(supervisor) = supervisor {
            let handle = lock(&supervisor);
            if let Err(err) = handle.cancel() {
                log::warn!("shutdown: cancellation failed: {err}");
            }
        }
        drop(proxy);
        let _ = sender.send(());
    });
    if receiver.recv_timeout(EXIT_CLEANUP_TIMEOUT).is_err() {
        log::warn!(
            "shutdown: engine cleanup exceeded {} s; firing SIGKILL at the group",
            EXIT_CLEANUP_TIMEOUT.as_secs()
        );
        if let Some(pgid) = pgid {
            crate::downloads::supervisor::force_kill_group(pgid);
        }
    }
}

fn lock(mutex: &StdMutex<SupervisorHandle>) -> StdGuard<'_, SupervisorHandle> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

static JOB_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Monotonic-per-process job id: wall clock in ms plus a counter, which keeps
/// it sortable like the uuid v7 §8 suggests without adding a dependency.
pub(crate) fn next_job_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    let sequence = JOB_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("job-{millis}-{sequence}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::output::parser::ProgressSample;

    fn fake_job(state: JobState) -> Job {
        let bucket = Arc::new(SharedBucket::new(0));
        let now = Instant::now();
        Job {
            id: "job-test".to_string(),
            app_name: "Fortnite".to_string(),
            operation: JobOperation::Update,
            state,
            state_before_pause: None,
            cancel_pending: false,
            paused: false,
            limit: None,
            error: None,
            argv: vec![
                "update".to_string(),
                "Fortnite".to_string(),
                "-y".to_string(),
                "--skip-sdl".to_string(),
            ],
            pgid: None,
            total_bytes: Some(1_000),
            supervisor: None,
            proxy: None,
            proxy_attached: false,
            attempt: 0,
            exit_code: None,
            exit_signal: None,
            next_attempt_at: None,
            not_before: None,
            proxy_down_bytes: None,
            last_activity_at: now,
            last_proxy_total: None,
            stall_threshold: STALL_THRESHOLD,
            stall_pending: false,
            engine_down_bytes_s: None,
            aggregator: Aggregator::new(Arc::clone(&bucket)),
            bucket,
            last_tick: Tick::default(),
            last_metrics_emit: now,
            last_tick_at: now,
        }
    }

    #[test]
    fn transition_guards_follow_the_table() {
        let mut job = fake_job(JobState::Preparing);
        assert!(!apply_event(&mut job, JobEvent::DownloadStarted));
        assert_eq!(job.state, JobState::Preparing);

        assert!(apply_event(&mut job, JobEvent::PreflightOk));
        assert_eq!(job.state, JobState::Analyzing);
        assert!(apply_event(&mut job, JobEvent::DownloadStarted));
        assert_eq!(job.state, JobState::Downloading);

        assert!(apply_event(&mut job, JobEvent::PauseRequested));
        assert_eq!(job.state, JobState::Pausing);
        assert_eq!(job.state_before_pause, Some(JobState::Downloading));
        assert!(apply_event(&mut job, JobEvent::PauseConfirmed));
        assert_eq!(job.state, JobState::Paused);
        assert!(job.paused);

        assert!(apply_event(&mut job, JobEvent::ResumeConfirmed));
        assert_eq!(job.state, JobState::Downloading);
        assert!(!job.paused);

        assert!(apply_event(&mut job, JobEvent::JobSucceeded));
        assert_eq!(job.state, JobState::Completed);
        assert!(job.state.is_terminal());
    }

    #[test]
    fn cancel_requested_keeps_state_and_sets_pending() {
        let mut job = fake_job(JobState::Downloading);
        assert!(apply_event(&mut job, JobEvent::CancelRequested));
        assert_eq!(job.state, JobState::Downloading);
        assert!(job.cancel_pending);
        assert!(apply_event(&mut job, JobEvent::CancelConfirmed));
        assert_eq!(job.state, JobState::Cancelled);
    }

    #[test]
    fn snapshot_wire_format_carries_priority() {
        let idle = serde_json::to_value(JobSnapshot::idle(None)).expect("serialize");
        assert_eq!(idle["priority"], 0);
        assert!(
            idle.get("priority").is_some_and(serde_json::Value::is_i64),
            "priority is an integer on the wire"
        );
    }

    fn start_first_queued_job(manager: &mut JobManager) -> String {
        let job_id = manager
            .enqueue(&EnqueueSpec::new(
                "Fortnite",
                "/usr/bin/legendary",
                "/tmp/legendary",
                vec![OsString::from("update"), OsString::from("Fortnite")],
            ))
            .expect("enqueue");
        manager.start_next().expect("read").expect("job");
        manager
            .begin_start_with_id(
                job_id.clone(),
                "Fortnite".to_string(),
                StartOptions::default(),
                None,
                vec![OsString::from("update")],
                Arc::new(SharedBucket::new(0)),
            )
            .expect("begin");
        job_id
    }

    #[test]
    fn a_live_snapshot_reads_the_persisted_priority() {
        let (_dir, db, mut manager) = manager_with_db();
        let job_id = start_first_queued_job(&mut manager);
        // `reorder_queued` is QUEUED-only, so write the column directly: the
        // point is that the snapshot reads the row instead of assuming 0.
        repo::set_priority(&db, &job_id, 42).expect("set priority");
        assert_eq!(manager.job_status().priority, 42);
        let snapshot = serde_json::to_value(manager.job_status()).expect("serialize");
        assert_eq!(snapshot["priority"], 42);
    }

    #[test]
    fn queue_paused_reflects_the_persisted_setting_across_restarts() {
        let (_dir, db, mut manager) = manager_with_db();
        assert!(!manager.read_queue_paused().expect("default"));
        manager.set_queue_paused(true).expect("pause");
        assert!(manager.read_queue_paused().expect("paused"));
        manager.set_queue_paused(false).expect("resume");
        assert!(!manager.read_queue_paused().expect("resumed"));
        manager.set_queue_paused(true).expect("pause again");

        // A fresh manager on the same file is a restart: the command must
        // report the stored value, not a default.
        let mut restarted = JobManager::new_with_db(Arc::new(NoopSink), Arc::clone(&db));
        assert!(restarted.read_queue_paused().expect("still paused"));
    }

    #[test]
    fn snapshot_prefers_the_engine_delta_total_over_the_manifest_fallback() {
        let mut job = fake_job(JobState::Downloading);
        let manifest = 148u64 * 1024 * 1024 * 1024;
        job.total_bytes = Some(manifest);
        assert_eq!(
            job.snapshot().total_bytes,
            Some(manifest),
            "the info fallback stands until the engine prints its totals"
        );

        job.aggregator.ingest(ProgressSample {
            downloaded_mib: Some(237.0),
            download_size_mib: Some(24_826.47),
            ..ProgressSample::default()
        });
        let delta = job.snapshot().total_bytes.expect("delta total");
        assert_eq!(delta, (24_826.47_f64 * 1_048_576.0).round() as u64);
        assert!(delta < manifest, "an update never fetches the whole install");
    }

    #[test]
    fn queue_snapshot_maps_the_row_without_inventing_metrics() {
        let row = JobRow {
            id: "job-7".to_string(),
            app_name: "Fortnite".to_string(),
            display_name: None,
            operation: "verify".to_string(),
            state: "PAUSED".to_string(),
            state_before_pause: None,
            attempt: 1,
            priority: 3,
            engine_path: "/usr/bin/legendary".to_string(),
            config_dir: "/tmp/legendary".to_string(),
            install_dir: None,
            argv_json: "[]".to_string(),
            pgid: None,
            child_start_ticks: None,
            limit_bytes_per_s: Some(1_000),
            created_at: 1,
            started_at: None,
            finished_at: None,
            exit_code: None,
            exit_signal: None,
            error_class: Some("engine_failed".to_string()),
            interrupt_reason: None,
            next_attempt_at: None,
            not_before: Some(4242),
        };
        let snapshot = JobSnapshot::from_row(&row);
        assert_eq!(snapshot.id, "job-7");
        assert_eq!(snapshot.operation, JobOperation::Verify);
        assert_eq!(snapshot.state, "PAUSED");
        assert!(snapshot.paused);
        assert_eq!(snapshot.limit_bytes_per_sec, Some(1_000));
        assert_eq!(snapshot.not_before, Some(4242));
        assert_eq!(snapshot.error.as_deref(), Some("engine_failed"));
        assert_eq!(snapshot.percent, None, "a stored row has no metrics");
        assert_eq!(snapshot.speed_provenance, Provenance::Unavailable);
    }

    fn manager_with_db() -> (tempfile::TempDir, Arc<Db>, JobManager) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Arc::new(Db::open(dir.path().join("edm.sqlite3")).expect("open"));
        crate::persistence::migrations::migrate(&db).expect("migrate");
        let manager = JobManager::new_with_db(Arc::new(NoopSink), Arc::clone(&db));
        (dir, db, manager)
    }

    #[test]
    fn start_next_claims_the_slot_and_respects_the_queue_pause() {
        let (dir, _db, mut manager) = manager_with_db();
        let spec = EnqueueSpec::new(
            "Fortnite",
            "/usr/bin/legendary",
            dir.path(),
            vec![OsString::from("update"), OsString::from("Fortnite")],
        );
        let job_id = manager.enqueue(&spec).expect("enqueue");

        let pending = manager.start_next().expect("read").expect("a waiting job");
        assert_eq!(pending.job_id, job_id);
        assert_eq!(pending.argv.len(), 2);
        assert!(
            manager.start_next().expect("read").is_none(),
            "the slot is already claimed"
        );
        manager.release_slot();

        manager.set_queue_paused(true).expect("pause");
        assert!(manager.start_next().expect("read").is_none());
        manager.set_queue_paused(false).expect("resume");
        assert_eq!(
            manager.start_next().expect("read").expect("job").job_id,
            job_id
        );
    }

    #[test]
    fn a_started_and_failed_job_is_persisted_with_history() {
        let (dir, db, mut manager) = manager_with_db();
        let spec = EnqueueSpec::new(
            "Fortnite",
            "/usr/bin/legendary",
            dir.path(),
            vec![OsString::from("update"), OsString::from("Fortnite")],
        );
        let job_id = manager.enqueue(&spec).expect("enqueue");
        manager.start_next().expect("read").expect("job");
        manager
            .begin_start_with_id(
                job_id.clone(),
                "Fortnite".to_string(),
                StartOptions::default(),
                None,
                vec![OsString::from("update")],
                Arc::new(SharedBucket::new(0)),
            )
            .expect("begin");

        let queue = Queue::new(Arc::clone(&db));
        let row = queue.get(&job_id).expect("get").expect("present");
        assert_eq!(row.state, "PREPARING");
        assert!(row.started_at.is_some());

        manager.abort_start("preflight failed".to_string());
        let row = queue.get(&job_id).expect("get").expect("present");
        assert_eq!(row.state, "FAILED");
        assert_eq!(row.error_class.as_deref(), Some("engine_failed"));
        let history: String = db
            .conn()
            .query_row(
                "SELECT final_state FROM history WHERE job_id = ?1",
                [&job_id],
                |row| row.get(0),
            )
            .expect("history row");
        assert_eq!(history, "FAILED");
    }

    #[test]
    fn terminal_states_reject_every_event() {
        let mut job = fake_job(JobState::Completed);
        for event in [
            JobEvent::JobEnqueued,
            JobEvent::JobStarted,
            JobEvent::PreflightOk,
            JobEvent::DownloadStarted,
            JobEvent::JobSucceeded,
            JobEvent::PauseRequested,
            JobEvent::PauseConfirmed,
            JobEvent::ResumeConfirmed,
            JobEvent::CancelRequested,
            JobEvent::CancelConfirmed,
            JobEvent::ChildFailedPermanent,
            JobEvent::TransientFailed,
            JobEvent::StartupGap,
        ] {
            assert!(!apply_event(&mut job, event), "Completed accepted {event}");
            assert_eq!(job.state, JobState::Completed);
        }
    }

    #[test]
    fn failure_paths_only_run_from_live_states() {
        let mut job = fake_job(JobState::Paused);
        assert!(!apply_event(&mut job, JobEvent::ChildFailedPermanent));
        assert_eq!(job.state, JobState::Paused);

        let mut job = fake_job(JobState::Downloading);
        assert!(apply_event(&mut job, JobEvent::TransientFailed));
        assert_eq!(job.state, JobState::Recovering);
        assert!(apply_event(&mut job, JobEvent::RetryExhausted));
        assert_eq!(job.state, JobState::Failed);
    }

    #[test]
    fn resume_of_a_paused_job_without_a_process_requeues_via_resume_restart() {
        let (_dir, db, mut manager) = manager_with_db();
        let job_id = start_first_queued_job(&mut manager);
        // Pause with no supervisor attached (process gone this session).
        if let Some(job) = manager.job.as_mut() {
            assert!(apply_event(job, JobEvent::PauseRequested));
            assert!(apply_event(job, JobEvent::PauseConfirmed));
            job.supervisor = None;
        }
        let action = manager.begin_resume().expect("resume_restart accepted");
        let snapshot = match action {
            ResumeAction::Already(snapshot) => *snapshot,
            ResumeAction::Process(_) => panic!("no process to SIGCONT"),
        };
        assert_eq!(snapshot.state, "QUEUED");
        assert!(!snapshot.paused);
        assert!(manager.job.is_none(), "the driver owns the requeued row now");
        let row = Queue::new(db).get(&job_id).expect("get").expect("present");
        assert_eq!(row.state, "QUEUED");
        assert_eq!(row.attempt, 0, "resume_restart leaves the attempt unchanged");
    }

    #[test]
    fn cancel_of_a_persisted_paused_row_without_a_supervisor_cancels_directly() {
        let (_dir, db, mut manager) = manager_with_db();
        let spec = EnqueueSpec::new(
            "Fortnite",
            "/usr/bin/legendary",
            "/tmp/legendary",
            vec![OsString::from("update"), OsString::from("Fortnite")],
        );
        let job_id = manager.enqueue(&spec).expect("enqueue");
        repo::update_job_state(
            &db,
            &job_id,
            &StateUpdate {
                state: "PAUSED",
                event: "pause_confirmed",
                payload: Some(r#"{"event":"pause_confirmed","state":"PAUSED"}"#),
                at: repo::now_ms(),
                ..StateUpdate::default()
            },
        )
        .expect("paused row");
        assert!(manager.job.is_none());

        let action = manager.begin_cancel().expect("cancel accepted");
        let snapshot = match action {
            CancelAction::Done(snapshot) => snapshot,
            CancelAction::Process { .. } => panic!("no process to ladder"),
        };
        assert_eq!(snapshot.state, "CANCELLED");
        assert_eq!(snapshot.success, Some(false));
        let row = Queue::new(Arc::clone(&db))
            .get(&job_id).expect("get").expect("present");
        assert_eq!(row.state, "CANCELLED");
        assert!(row.finished_at.is_some());
    }

    #[test]
    fn history_bytes_prefer_proxy_measured_bytes_over_engine_mib() {
        let (_dir, db, mut manager) = manager_with_db();
        let spec = EnqueueSpec::new(
            "Fortnite",
            "/usr/bin/legendary",
            "/tmp/legendary",
            vec![OsString::from("update"), OsString::from("Fortnite")],
        );
        let job_id = manager.enqueue(&spec).expect("enqueue");
        manager
            .begin_start_with_id(
                job_id.clone(),
                "Fortnite".to_string(),
                StartOptions::default(),
                None,
                vec![OsString::from("update")],
                Arc::new(SharedBucket::new(0)),
            )
            .expect("begin");
        if let Some(job) = manager.job.as_mut() {
            job.proxy_attached = true;
            job.proxy_down_bytes = Some(7_777_777);
            job.last_tick.downloaded_mib = Some(1.0); // engine would say 1 MiB
        }
        manager.abort_start("engine_failed for test".to_string());
        let bytes: i64 = db
            .conn()
            .query_row(
                "SELECT bytes_total FROM history WHERE job_id = ?1",
                [&job_id],
                |row| row.get::<_, Option<i64>>(0).map(|value| value.unwrap_or(-1)),
            )
            .expect("history row");
        assert_eq!(bytes, 7_777_777, "proxy measured bytes win in history");
    }

    #[test]
    fn manager_refuses_a_second_start() {
        let mut manager = JobManager::new(Arc::new(NoopSink));
        manager.job = Some(fake_job(JobState::Downloading));
        let result = manager.begin_start(
            "Fortnite".to_string(),
            StartOptions::default(),
            None,
            vec![OsString::from("update")],
            Arc::new(SharedBucket::new(0)),
        );
        assert!(result.is_err());
    }

    #[test]
    fn idle_snapshot_carries_the_current_limit() {
        let mut manager = JobManager::new(Arc::new(NoopSink));
        manager.limit = Some(2_500_000);
        let snapshot = manager.job_status();
        assert_eq!(snapshot.state, "IDLE");
        assert_eq!(snapshot.limit_bytes_per_sec, Some(2_500_000));
        assert_eq!(snapshot.speed_provenance, Provenance::Unavailable);
    }

    #[test]
    fn engine_measured_speed_is_used_only_without_a_proxy() {
        let mut job = fake_job(JobState::Downloading);
        job.engine_down_bytes_s = Some(4_000_000);
        let snapshot = job.snapshot();
        assert_eq!(snapshot.down_bytes_per_sec, Some(4_000_000));
        assert_eq!(snapshot.speed_provenance, Provenance::EngineReported);

        job.proxy_attached = true;
        job.last_tick.down_bytes_s = Some(3_000_000);
        let snapshot = job.snapshot();
        assert_eq!(snapshot.down_bytes_per_sec, Some(3_000_000));
        assert_eq!(snapshot.speed_provenance, Provenance::Measured);
    }

    #[test]
    fn snapshot_reports_interrupted_and_success() {
        let paused = fake_job(JobState::Paused).snapshot();
        assert!(!paused.interrupted);
        assert_eq!(paused.success, None);

        let completed = fake_job(JobState::Completed).snapshot();
        assert!(!completed.interrupted);
        assert_eq!(completed.success, Some(true));

        let mut cancelled_job = fake_job(JobState::Downloading);
        assert!(apply_event(&mut cancelled_job, JobEvent::CancelRequested));
        assert!(apply_event(&mut cancelled_job, JobEvent::CancelConfirmed));
        let cancelled = cancelled_job.snapshot();
        assert!(cancelled.interrupted);
        assert_eq!(cancelled.success, Some(false));
        assert_eq!(cancelled.state, "CANCELLED");

        let failed = fake_job(JobState::Failed).snapshot();
        assert!(!failed.interrupted);
        assert_eq!(failed.success, Some(false));
    }

    #[test]
    fn cancel_reopens_the_gate_before_the_ladder() {
        let mut manager = JobManager::new(Arc::new(NoopSink));
        let job = fake_job(JobState::Downloading);
        job.bucket.pause();
        manager.job = Some(job);

        let action = manager.begin_cancel().expect("cancel accepted");
        let snapshot = match action {
            CancelAction::Done(snapshot) => snapshot,
            CancelAction::Process { snapshot, .. } => snapshot,
        };
        let job = manager.job.as_ref().expect("job stays");
        assert!(!job.bucket.is_paused(), "cancel must resume the gate");
        assert!(snapshot.interrupted);
        assert_eq!(snapshot.success, Some(false));
        assert_eq!(snapshot.state, "CANCELLED");
    }

    #[test]
    fn snapshot_serializes_with_camel_case_keys_and_upper_states() {
        let snapshot = JobSnapshot::idle(Some(1_000));
        let value = serde_json::to_value(&snapshot).expect("snapshot serializes");
        assert_eq!(value["state"], "IDLE");
        assert_eq!(value["appName"], "");
        assert_eq!(value["operation"], "update");
        assert_eq!(value["limitBytesPerSec"], 1_000);
        assert_eq!(value["speedProvenance"], "unavailable");
        assert_eq!(value["diskProvenance"], "unavailable");
        assert_eq!(value["interrupted"], false);
        assert_eq!(value["success"], serde_json::Value::Null);
        for key in [
            "id",
            "downloadedBytes",
            "totalBytes",
            "downBytesPerSec",
            "diskWriteBytesPerSec",
            "etaSeconds",
            "activeTasks",
            "workers",
            "paused",
            "error",
        ] {
            assert!(value.get(key).is_some(), "missing key {key}");
        }
    }

    #[test]
    fn implausible_install_sizes_are_exposed_as_unknown() {
        // Fortnite's corrupt installed.json reports 50 bytes.
        assert_eq!(plausible_install_size(Some(50)), None);
        assert_eq!(plausible_install_size(Some(0)), None);
        assert_eq!(plausible_install_size(Some(1_048_575)), None);
        assert_eq!(plausible_install_size(None), None);
        assert_eq!(plausible_install_size(Some(1_048_576)), Some(1_048_576));
        assert_eq!(
            plausible_install_size(Some(166_246_568_715)),
            Some(166_246_568_715)
        );
    }

    #[test]
    fn game_row_serializes_update_state_and_artwork() {
        let row = GameRow {
            app_name: "Fortnite".to_string(),
            title: Some("Fortnite".to_string()),
            installed_version: Some("v1".to_string()),
            latest_version: Some("v1".to_string()),
            update_state: GameUpdateState::UpToDate,
            install_path: Some("/games/Fortnite".to_string()),
            artwork_url: None,
            install_size_bytes: None,
            install_tags: Vec::new(),
        };
        let value = serde_json::to_value(&row).expect("row serializes");
        assert_eq!(value["appName"], "Fortnite");
        assert_eq!(value["updateState"], "upToDate");
        assert_eq!(value["installPath"], "/games/Fortnite");
        assert_eq!(value["artworkUrl"], serde_json::Value::Null);
        assert_eq!(value["installSizeBytes"], serde_json::Value::Null);
        assert_eq!(value["installTags"], serde_json::json!([]));

        let sized = GameRow {
            install_size_bytes: Some(1_234_567),
            install_tags: vec!["A".to_string(), "B".to_string()],
            ..row.clone()
        };
        let value = serde_json::to_value(&sized).expect("row serializes");
        assert_eq!(value["installSizeBytes"], 1_234_567);
        assert_eq!(value["installTags"], serde_json::json!(["A", "B"]));

        let available = GameUpdateState::Available;
        assert_eq!(
            serde_json::to_value(available).expect("state serializes"),
            "available"
        );
        assert_eq!(
            serde_json::to_value(GameUpdateState::Unknown).expect("state serializes"),
            "unknown"
        );
    }

    #[test]
    fn engine_status_and_start_options_use_camel_case() {
        let status = EngineStatus {
            ok: true,
            binary: Some("/bin/legendary".to_string()),
            version: Some("0.21.1".to_string()),
            config_dir: Some("/config".to_string()),
            problem: None,
        };
        let value = serde_json::to_value(&status).expect("status serializes");
        assert_eq!(value["configDir"], "/config");
        assert_eq!(value["version"], "0.21.1");

        let options: StartOptions =
            serde_json::from_str(r#"{"limitBytesPerSec":5000,"maxWorkers":8}"#)
                .expect("options parse");
        assert_eq!(options.limit_bytes_per_sec, Some(5000));
        assert_eq!(options.max_workers, Some(8));
        // Omitted `skipDlcs` leaves the choice to the caller's default (true).
        assert_eq!(options.skip_dlcs, None);

        let with_dlcs: StartOptions =
            serde_json::from_str(r#"{"skipDlcs":false}"#).expect("options parse");
        assert_eq!(with_dlcs.skip_dlcs, Some(false));

        let empty: StartOptions = serde_json::from_str("{}").expect("missing fields default");
        assert_eq!(empty, StartOptions::default());
    }

    #[test]
    fn provenance_serializes_all_variants() {
        let cases = [
            (Provenance::Measured, "measured"),
            (Provenance::EngineReported, "engineReported"),
            (Provenance::Approximate, "approximate"),
            (Provenance::Unavailable, "unavailable"),
        ];
        for (value, expected) in cases {
            assert_eq!(
                serde_json::to_value(value).expect("provenance serializes"),
                expected
            );
        }
    }

    #[test]
    fn assets_lookup_matches_entry_and_extracts_url() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("assets.json");
        let document = serde_json::json!({
            "Windows": [
                {"app_name": "Other"},
                {
                    "app_name": "Fortnite",
                    "metadata": {
                        "keyImages": [
                            {"type": "DieselGameBox", "url": "https://cdn.example/fortnite.jpg"}
                        ]
                    }
                }
            ]
        });
        std::fs::write(&path, document.to_string()).expect("write assets");
        assert_eq!(
            artwork_from_assets(&path, "fortnite").as_deref(),
            Some("https://cdn.example/fortnite.jpg")
        );
        assert_eq!(artwork_from_assets(&path, "Unknown"), None);
        assert_eq!(artwork_from_assets(&directory.path().join("absent.json"), "Fortnite"), None);
    }

    #[test]
    fn job_operation_maps_verify_and_repair() {
        assert_eq!(JobOperation::from_db("verify"), JobOperation::Verify);
        assert_eq!(JobOperation::from_db("repair"), JobOperation::Repair);
        assert_eq!(JobOperation::from_db("install"), JobOperation::Install);
        assert_eq!(JobOperation::from_db("update"), JobOperation::Update);
        assert_eq!(JobOperation::from(Operation::Repair), JobOperation::Repair);
        assert_eq!(JobOperation::from(Operation::Verify), JobOperation::Verify);
        assert_eq!(
            serde_json::to_value(JobOperation::Repair).expect("repair serializes"),
            "repair"
        );
        assert_eq!(
            serde_json::to_value(JobOperation::Verify).expect("verify serializes"),
            "verify"
        );
        // A queue row for a repair snapshots as "repair", not "install".
        let mut row = JobRow {
            id: "job-r".to_string(),
            app_name: "Fortnite".to_string(),
            display_name: None,
            operation: "repair".to_string(),
            state: "QUEUED".to_string(),
            state_before_pause: None,
            attempt: 0,
            priority: 0,
            engine_path: "/usr/bin/legendary".to_string(),
            config_dir: "/tmp/legendary".to_string(),
            install_dir: None,
            argv_json: "[]".to_string(),
            pgid: None,
            child_start_ticks: None,
            limit_bytes_per_s: None,
            created_at: 1,
            started_at: None,
            finished_at: None,
            exit_code: None,
            exit_signal: None,
            error_class: None,
            interrupt_reason: None,
            next_attempt_at: None,
            not_before: None,
        };
        assert_eq!(JobSnapshot::from_row(&row).operation, JobOperation::Repair);
        row.operation = "verify".to_string();
        assert_eq!(JobSnapshot::from_row(&row).operation, JobOperation::Verify);
    }

    #[test]
    fn prefs_update_distinguishes_absent_from_null() {
        let absent: PrefsUpdate = serde_json::from_str("{}").expect("empty patch");
        assert_eq!(absent.limit_bytes_per_sec, None);
        assert_eq!(absent.max_workers, None);

        let null_limit: PrefsUpdate =
            serde_json::from_str(r#"{"limitBytesPerSec":null}"#).expect("null limit patch");
        assert_eq!(null_limit.limit_bytes_per_sec, Some(None));
        assert_eq!(null_limit.max_workers, None);

        let valued: PrefsUpdate =
            serde_json::from_str(r#"{"limitBytesPerSec":5000,"maxWorkers":8}"#)
                .expect("valued patch");
        assert_eq!(valued.limit_bytes_per_sec, Some(Some(5000)));
        assert_eq!(valued.max_workers, Some(Some(8)));
    }

    #[test]
    fn resolve_with_prefs_prefers_call_then_persisted_then_default() {
        let prefs = Prefs {
            limit_bytes_per_sec: Some(2_000),
            max_workers: Some(4),
            ..Prefs::default()
        };
        let explicit = StartOptions {
            limit_bytes_per_sec: Some(9_000),
            max_workers: Some(16),
            skip_dlcs: Some(false),
            ..StartOptions::default()
        };
        let resolved = resolve_with_prefs(&explicit, &prefs);
        assert_eq!(resolved.limit_bytes_per_sec, Some(9_000), "call wins");
        assert_eq!(resolved.max_workers, Some(16), "call wins");

        let resolved = resolve_with_prefs(&StartOptions::default(), &prefs);
        assert_eq!(resolved.limit_bytes_per_sec, Some(2_000), "persisted fallback");
        assert_eq!(resolved.max_workers, Some(4), "persisted fallback");

        let resolved = resolve_with_prefs(&StartOptions::default(), &Prefs::default());
        assert_eq!(resolved.limit_bytes_per_sec, None, "unlimited last");
        assert_eq!(resolved.max_workers, None, "engine default last");
    }

    #[test]
    fn resolve_with_prefs_extends_to_engine_settings() {
        let prefs = Prefs {
            dl_timeout_sec: Some(45),
            max_shared_memory_mib: Some(512),
            preferred_cdn: Some("cdn.pref.example".to_string()),
            skip_sdl: false,
            install_tags: vec!["Base Game".to_string()],
            install_dir: Some("/mnt/games".to_string()),
            ..Prefs::default()
        };
        // Absent options take every persisted pref.
        let resolved = resolve_with_prefs(&StartOptions::default(), &prefs);
        assert_eq!(resolved.dl_timeout_sec, Some(45));
        assert_eq!(resolved.max_shared_memory_mib, Some(512));
        assert_eq!(resolved.preferred_cdn.as_deref(), Some("cdn.pref.example"));
        assert_eq!(resolved.skip_sdl, Some(false));
        assert_eq!(resolved.install_tags, Some(vec!["Base Game".to_string()]));
        assert_eq!(resolved.base_path.as_deref(), Some("/mnt/games"));
        assert_eq!(resolved.not_before, None, "scheduling has no pref");

        // Explicit options win over prefs, field by field.
        let explicit = StartOptions {
            dl_timeout_sec: Some(5),
            skip_sdl: Some(true),
            install_tags: Some(vec!["Other".to_string()]),
            base_path: Some("/elsewhere".to_string()),
            not_before: Some(1_700_000_000_000),
            ..StartOptions::default()
        };
        let resolved = resolve_with_prefs(&explicit, &prefs);
        assert_eq!(resolved.dl_timeout_sec, Some(5));
        assert_eq!(resolved.max_shared_memory_mib, Some(512), "pref fills rest");
        assert_eq!(resolved.skip_sdl, Some(true));
        assert_eq!(resolved.install_tags, Some(vec!["Other".to_string()]));
        assert_eq!(resolved.base_path.as_deref(), Some("/elsewhere"));
        assert_eq!(resolved.not_before, Some(1_700_000_000_000));

        // Defaults: skip_sdl true, no tags, no base path; empty install_dir
        // in prefs means engine default too.
        let resolved = resolve_with_prefs(
            &StartOptions::default(),
            &Prefs {
                install_dir: Some(String::new()),
                ..Prefs::default()
            },
        );
        assert_eq!(resolved.skip_sdl, Some(true));
        assert_eq!(resolved.install_tags, Some(Vec::new()));
        assert_eq!(resolved.base_path, None);
    }

    #[test]
    fn install_request_emits_engine_flags_and_base_path_only_for_install() {
        let options = StartOptions {
            dl_timeout_sec: Some(30),
            max_shared_memory_mib: Some(1024),
            preferred_cdn: Some("egdownload.fastly-edge.com".to_string()),
            skip_sdl: Some(false),
            install_tags: Some(vec!["Base Game".to_string(), "DLC 1".to_string()]),
            base_path: Some("/mnt/games".to_string()),
            max_workers: Some(8),
            ..StartOptions::default()
        };
        let strings = |args: &[std::ffi::OsString]| {
            args.iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let install = install_request("Fortnite".to_string(), Operation::Install, &options);
        assert_eq!(
            strings(&crate::engine::argv::build(&install)),
            vec![
                "install",
                "Fortnite",
                "-y",
                "--skip-dlcs",
                "--install-tag",
                "Base Game",
                "--install-tag",
                "DLC 1",
                "--max-workers",
                "8",
                "--max-shared-memory",
                "1024",
                "--dl-timeout",
                "30",
                "--preferred-cdn",
                "egdownload.fastly-edge.com",
                "--base-path",
                "/mnt/games",
            ]
        );
        // Update carries the engine flags but no base path.
        let update = install_request("Fortnite".to_string(), Operation::Update, &options);
        let update_args = strings(&crate::engine::argv::build(&update));
        assert!(update_args.contains(&"--dl-timeout".to_string()));
        assert!(!update_args.contains(&"--base-path".to_string()));
        assert!(!update_args.contains(&"--skip-sdl".to_string()));
    }

    #[test]
    fn sdl_without_tags_is_refused_and_with_tags_allowed() {
        let err = validate_sdl_requirement(false, &[]).expect_err("must refuse");
        assert!(err.contains("install tags"), "message explains: {err}");
        assert!(err.contains("stdin"), "message explains why: {err}");
        assert!(validate_sdl_requirement(true, &[]).is_ok());
        assert!(validate_sdl_requirement(false, &["Base Game".to_string()]).is_ok());
    }

    #[test]
    fn manager_extended_prefs_round_trip_absent_vs_null() {
        let (_dir, db, mut manager) = manager_with_db();
        let patch: PrefsUpdate = serde_json::from_str(
            r#"{"dlTimeoutSec":60,"maxSharedMemoryMib":2048,"preferredCdn":"cdn.example","skipSdl":false,"installTags":["Base Game"],"installDir":"/mnt/games"}"#,
        )
        .expect("patch");
        let stored = manager.set_prefs(&patch).expect("set");
        assert_eq!(stored.dl_timeout_sec, Some(60));
        assert_eq!(stored.max_shared_memory_mib, Some(2048));
        assert_eq!(stored.preferred_cdn.as_deref(), Some("cdn.example"));
        assert!(!stored.skip_sdl);
        assert_eq!(stored.install_tags, vec!["Base Game".to_string()]);
        assert_eq!(stored.install_dir.as_deref(), Some("/mnt/games"));

        // Absent = unchanged; explicit null clears nullable fields only.
        let stored = manager.set_prefs(&PrefsUpdate::default()).expect("empty patch");
        assert_eq!(stored.dl_timeout_sec, Some(60));
        let patch: PrefsUpdate =
            serde_json::from_str(r#"{"dlTimeoutSec":null,"preferredCdn":null,"installDir":null,"installTags":[]}"#)
                .expect("clear patch");
        let stored = manager.set_prefs(&patch).expect("clear");
        assert_eq!(stored.dl_timeout_sec, None);
        assert_eq!(stored.preferred_cdn, None);
        assert_eq!(stored.install_dir, None);
        assert_eq!(stored.install_tags, Vec::<String>::new(), "empty list replaces");
        assert!(!stored.skip_sdl, "absent skipSdl is unchanged");
        assert_eq!(stored.max_shared_memory_mib, Some(2048));

        // Everything survives a restart (fresh SQLite read).
        let restarted = JobManager::new_with_db(Arc::new(NoopSink), Arc::clone(&db));
        let prefs = restarted.prefs().expect("restarted prefs");
        assert!(!prefs.skip_sdl);
        assert_eq!(prefs.max_shared_memory_mib, Some(2048));
    }

    #[test]
    fn scheduling_not_before_blocks_then_passes() {
        let (dir, db, mut manager) = manager_with_db();
        let now = crate::persistence::repo::now_ms();
        let mut future_spec = EnqueueSpec::new(
            "FutureApp",
            "/usr/bin/legendary",
            dir.path(),
            vec![OsString::from("update"), OsString::from("FutureApp")],
        );
        future_spec.not_before = Some(now + 60_000);
        let future_id = manager.enqueue(&future_spec).expect("enqueue future");
        let due_spec = EnqueueSpec::new(
            "DueApp",
            "/usr/bin/legendary",
            dir.path(),
            vec![OsString::from("update"), OsString::from("DueApp")],
        );
        let due_id = manager.enqueue(&due_spec).expect("enqueue due");

        // The due row is claimed while the future row waits behind it.
        let claimed = manager
            .start_next()
            .expect("read")
            .expect("due job claimed");
        assert_eq!(claimed.job_id, due_id);
        manager.release_slot();
        // Take the due row out of the queue so only the gated row remains:
        // claiming alone does not start it, so it would be claimed again.
        manager.remove_queued(&due_id).expect("remove due row");
        assert!(
            manager.start_next().expect("read").is_none(),
            "future not_before blocks the claim"
        );

        // The row snapshot carries the gate.
        let snapshot = manager.queued_snapshot(&future_id).expect("snapshot");
        assert_eq!(snapshot.not_before, Some(now + 60_000));

        // Once due, the same row is claimed.
        db.conn()
            .execute(
                "UPDATE jobs SET not_before = ?1 WHERE id = ?2",
                rusqlite::params![now - 1_000, future_id],
            )
            .expect("move due time into the past");
        let claimed = manager
            .start_next()
            .expect("read")
            .expect("now-due job claimed");
        assert_eq!(claimed.job_id, future_id);
    }

    #[test]
    fn cdn_hosts_are_unique_sorted_and_defensively_parsed() {
        // installed.json shape recorded from legendary 0.21.1 (object keyed
        // by app), with malformed entries mixed in.
        let fixture = r#"{"Fortnite":{"app_name":"Fortnite","base_urls":["https://egs-cloudfront-chunks.epicgamescdn.com/Builds/Fortnite/CloudDir","https://epicgames-download1.akamaized.net/Builds/Fortnite/CloudDir","https://egs-cloudfront-chunks.epicgamescdn.com/again"]},"Other":{"app_name":"Other","base_urls":["https://egdownload.fastly-edge.com:443/x",42,null]},"Broken":{"app_name":"Broken"}}"#;
        assert_eq!(
            extract_cdn_hosts(fixture).expect("hosts"),
            vec![
                "egdownload.fastly-edge.com".to_string(),
                "egs-cloudfront-chunks.epicgamescdn.com".to_string(),
                "epicgames-download1.akamaized.net".to_string(),
            ]
        );
        assert!(extract_cdn_hosts("not json").is_err());
    }

    #[test]
    fn artwork_from_metadata_prefers_portrait_box_art() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("Fortnite.json");
        std::fs::write(
            &path,
            r#"{"metadata":{"keyImages":[{"type":"AndroidIcon","url":"https://cdn1.epicgames.com/icon.png"},{"type":"DieselGameBox","url":"https://cdn1.epicgames.com/wide.png"},{"type":"DieselGameBoxTall","url":"https://cdn1.epicgames.com/tall.png"}]}}"#,
        )
        .expect("fixture");
        assert_eq!(
            artwork_from_metadata(&path).as_deref(),
            Some("https://cdn1.epicgames.com/tall.png")
        );
        std::fs::write(
            &path,
            r#"{"metadata":{"keyImages":[{"type":"AndroidIcon","url":"https://cdn1.epicgames.com/icon.png"}]}}"#,
        )
        .expect("fixture");
        assert_eq!(
            artwork_from_metadata(&path).as_deref(),
            Some("https://cdn1.epicgames.com/icon.png"),
            "falls back to the first usable image"
        );
        assert_eq!(artwork_from_metadata(&dir.path().join("missing.json")), None);
    }

    #[test]
    fn history_row_wire_format_uses_camel_case_and_nulls() {
        let record = repo::HistoryRecord {
            job_id: "job-9".to_string(),
            app_name: "Fortnite".to_string(),
            operation: "verify".to_string(),
            started_at: 100,
            finished_at: None,
            bytes_total: None,
            avg_bytes_per_s: None,
            peak_bytes_per_s: None,
            final_state: "FAILED".to_string(),
            error_class: Some("engine_failed".to_string()),
        };
        let value = serde_json::to_value(HistoryRow::from_record(&record)).expect("serializes");
        assert_eq!(value["id"], "job-9");
        assert_eq!(value["appName"], "Fortnite");
        assert_eq!(value["operation"], "verify");
        assert_eq!(value["startedAt"], 100);
        assert_eq!(value["finishedAt"], serde_json::Value::Null);
        assert_eq!(value["bytesTotal"], serde_json::Value::Null);
        assert_eq!(value["avgBytesPerSec"], serde_json::Value::Null);
        assert_eq!(value["peakBytesPerSec"], serde_json::Value::Null);
        assert_eq!(value["finalState"], "FAILED");
        assert_eq!(value["errorClass"], "engine_failed");
    }

    #[test]
    fn manager_prefs_round_trip_and_fallback_survive_restart() {
        let (_dir, db, mut manager) = manager_with_db();
        let stored = manager
            .set_prefs(&PrefsUpdate {
                limit_bytes_per_sec: Some(Some(3_000_000)),
                max_workers: Some(Some(6)),
                ..PrefsUpdate::default()
            })
            .expect("set prefs");
        assert_eq!(stored.limit_bytes_per_sec, Some(3_000_000));
        assert_eq!(stored.max_workers, Some(6));

        // Absent fields are unchanged; explicit null limit = unlimited.
        let stored = manager.set_prefs(&PrefsUpdate::default()).expect("empty patch");
        assert_eq!(stored.limit_bytes_per_sec, Some(3_000_000));
        let stored = manager
            .set_prefs(&PrefsUpdate {
                limit_bytes_per_sec: Some(None),
                ..PrefsUpdate::default()
            })
            .expect("clear limit");
        assert_eq!(stored.limit_bytes_per_sec, None);
        assert_eq!(stored.max_workers, Some(6), "workers untouched by limit patch");

        // Fallback: absent options take the persisted values.
        let effective = manager.effective_start_options(StartOptions::default());
        assert_eq!(effective.limit_bytes_per_sec, None);
        assert_eq!(effective.max_workers, Some(6));

        // set_limit persists too, visible to a fresh manager on the same file.
        manager.set_limit(Some(777_000));
        let restarted = JobManager::new_with_db(Arc::new(NoopSink), Arc::clone(&db));
        let prefs = restarted.prefs().expect("restarted prefs");
        assert_eq!(prefs.limit_bytes_per_sec, Some(777_000));
        assert_eq!(prefs.max_workers, Some(6));
        assert_eq!(restarted.job_status().limit_bytes_per_sec, Some(777_000));
    }

    #[test]
    fn auto_start_off_blocks_the_driver_but_persists() {
        let (dir, _db, mut manager) = manager_with_db();
        let spec = EnqueueSpec::new(
            "Fortnite",
            "/usr/bin/legendary",
            dir.path(),
            vec![OsString::from("update"), OsString::from("Fortnite")],
        );
        let job_id = manager.enqueue(&spec).expect("enqueue");

        manager.set_queue_auto_start(false).expect("disable");
        assert!(!manager.queue_auto_start());
        assert!(
            manager.start_next().expect("read").is_none(),
            "the driver must not auto-start while disabled"
        );
        manager.set_queue_auto_start(true).expect("enable");
        assert!(manager.queue_auto_start());
        assert_eq!(
            manager.start_next().expect("read").expect("job").job_id,
            job_id
        );
    }

    #[test]
    fn close_decision_matrix() {
        // No active job: every behavior allows the close.
        for behavior in [CloseBehavior::Ask, CloseBehavior::Tray, CloseBehavior::Quit] {
            assert_eq!(
                decide_close(false, behavior),
                CloseDecision::Allow,
                "no job + {behavior:?}"
            );
        }
        // Active job: ask defers, tray hides, quit allows (exit ladder runs).
        assert_eq!(
            decide_close(true, CloseBehavior::Ask),
            CloseDecision::AskFrontend
        );
        assert_eq!(
            decide_close(true, CloseBehavior::Tray),
            CloseDecision::HideToTray
        );
        assert_eq!(decide_close(true, CloseBehavior::Quit), CloseDecision::Allow);
    }

    #[test]
    fn manager_close_behavior_persists_and_survives_restart() {
        let (_dir, db, mut manager) = manager_with_db();
        assert_eq!(manager.close_behavior(), CloseBehavior::Ask);

        manager
            .set_close_behavior(CloseBehavior::Tray)
            .expect("set tray");
        assert_eq!(manager.close_behavior(), CloseBehavior::Tray);
        assert_eq!(
            crate::configuration::settings::close_behavior(&db).expect("stored"),
            CloseBehavior::Tray
        );

        let restarted = JobManager::new_with_db(Arc::new(NoopSink), Arc::clone(&db));
        assert_eq!(restarted.close_behavior(), CloseBehavior::Tray);
    }

    /// Sink that records terminal notifications for the FR-09 hook test.
    #[derive(Debug, Default)]
    struct RecordingSink {
        finished: StdMutex<Vec<JobSnapshot>>,
    }

    impl EventSink for RecordingSink {
        fn state(&self, _snapshot: &JobSnapshot) {}
        fn metrics(&self, _snapshot: &JobSnapshot) {}
        fn job_finished(&self, snapshot: &JobSnapshot) {
            self.finished
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(snapshot.clone());
        }
    }

    #[test]
    fn a_failed_job_notifies_exactly_once_and_other_states_do_not() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Arc::new(Db::open(dir.path().join("edm.sqlite3")).expect("open"));
        crate::persistence::migrations::migrate(&db).expect("migrate");
        let sink = Arc::new(RecordingSink::default());
        let mut manager = JobManager::new_with_db(
            sink.clone() as Arc<dyn EventSink>,
            Arc::clone(&db),
        );

        let spec = EnqueueSpec::new(
            "Fortnite",
            "/usr/bin/legendary",
            dir.path(),
            vec![OsString::from("update"), OsString::from("Fortnite")],
        );
        let job_id = manager.enqueue(&spec).expect("enqueue");
        manager.start_next().expect("read").expect("job");
        manager
            .begin_start_with_id(
                job_id,
                "Fortnite".to_string(),
                StartOptions::default(),
                None,
                vec![OsString::from("update")],
                Arc::new(SharedBucket::new(0)),
            )
            .expect("begin");
        assert!(
            sink.finished.lock().expect("sink").is_empty(),
            "PREPARING must not notify"
        );

        manager.abort_start("preflight failed".to_string());
        let finished = sink.finished.lock().expect("sink");
        assert_eq!(finished.len(), 1, "FAILED notifies exactly once");
        assert_eq!(finished[0].state, "FAILED");
        assert_eq!(finished[0].app_name, "Fortnite");
        assert_eq!(finished[0].operation, JobOperation::Update);
    }

    #[test]
    fn pump_batch_download_started_and_succeeded_notifies_and_writes_history_once() {
        // `pump` applies a whole batch of events to the in-memory job and
        // only then records each one, so every record in the batch sees the
        // final COMPLETED state. Reproduced exactly: apply
        // DownloadStarted + JobSucceeded first, then record both in order.
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Arc::new(Db::open(dir.path().join("edm.sqlite3")).expect("open"));
        crate::persistence::migrations::migrate(&db).expect("migrate");
        let sink = Arc::new(RecordingSink::default());
        let mut manager = JobManager::new_with_db(
            sink.clone() as Arc<dyn EventSink>,
            Arc::clone(&db),
        );

        let spec = EnqueueSpec::new(
            "Fortnite",
            "/usr/bin/legendary",
            dir.path(),
            vec![OsString::from("update"), OsString::from("Fortnite")],
        );
        let job_id = manager.enqueue(&spec).expect("enqueue");
        manager.start_next().expect("read").expect("job");
        manager
            .begin_start_with_id(
                job_id.clone(),
                "Fortnite".to_string(),
                StartOptions::default(),
                None,
                vec![OsString::from("update")],
                Arc::new(SharedBucket::new(0)),
            )
            .expect("begin");

        // PREPARING --preflight_ok--> ANALYZING (recorded on its own, as at
        // complete_start), then the pump batch: both events applied to the
        // job before either is recorded.
        {
            let job = manager.job.as_mut().expect("job");
            assert!(apply_event(job, JobEvent::PreflightOk));
        }
        manager.record(JobEvent::PreflightOk);
        assert!(
            sink.finished.lock().expect("sink").is_empty(),
            "ANALYZING must not notify"
        );
        {
            let job = manager.job.as_mut().expect("job");
            assert!(apply_event(job, JobEvent::DownloadStarted));
            assert!(apply_event(job, JobEvent::JobSucceeded));
            assert_eq!(job.state, JobState::Completed);
        }
        for event in [JobEvent::DownloadStarted, JobEvent::JobSucceeded] {
            manager.record(event);
        }

        let finished = sink.finished.lock().expect("sink");
        assert_eq!(finished.len(), 1, "one notification for the whole batch");
        assert_eq!(finished[0].state, "COMPLETED");
        assert_eq!(finished[0].app_name, "Fortnite");
        drop(finished);

        let history_count: i64 = db
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM history WHERE job_id = ?1",
                [&job_id],
                |row| row.get(0),
            )
            .expect("history count");
        assert_eq!(history_count, 1, "one history row for the whole batch");
        let row = Queue::new(Arc::clone(&db))
            .get(&job_id)
            .expect("get")
            .expect("present");
        assert_eq!(row.state, "COMPLETED");
        assert!(row.finished_at.is_some());
    }

}
