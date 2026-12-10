//! Download job commands: detection, library rows, one active job and its
//! controls. Every command returns `Result<T, String>` with a user-readable,
//! secret-free message; none blocks the UI thread for the length of a
//! cancellation ladder.

use std::collections::HashMap;
use std::ffi::OsString;
use std::sync::Arc;

use tauri::State;
use tokio::sync::Mutex;

use crate::app::AppState;
use crate::downloads::job::{
    detect_engine_status, install_request, list_cdn_hosts, load_games, load_owned, monitor,
    validate_sdl_requirement, CancelAction, EngineCapabilities, EngineStatus, GameRow,
    JobManager, JobSpawn, JobSnapshot, OwnedRow, PauseAction, Prefs, PrefsUpdate, ResumeAction,
    StartOptions, PROXY_ENV_KEYS,
};
use crate::downloads::preflight::preflight;
use crate::downloads::queue::EnqueueSpec;
use crate::downloads::supervisor::{SpawnSpec, Supervisor};
use crate::engine::argv::{build, Operation};
use crate::engine::legendary::LegendaryCli;
use crate::proxy::bucket::SharedBucket;
use crate::proxy::listener::{start, ProxyConfig};

/// Everything one launch needs, once the argv is built and the row exists.
pub(crate) struct LaunchSpec {
    pub job_id: String,
    pub app_name: String,
    pub argv: Vec<OsString>,
    pub limit: Option<u64>,
    pub options: StartOptions,
    pub total_bytes: Option<u64>,
}

/// Detect the engine, refresh the cache and report the outcome.
#[tauri::command(rename_all = "camelCase")]
pub async fn detect_engine(state: State<'_, AppState>) -> Result<EngineStatus, String> {
    let (status, engine) = tokio::task::spawn_blocking(detect_engine_status)
        .await
        .map_err(|err| format!("engine detection failed: {err}"))?;
    state
        .manager
        .lock()
        .await
        .set_detection(status.clone(), engine);
    Ok(status)
}

/// Installed games with their update state and local artwork.
#[tauri::command(rename_all = "camelCase")]
pub async fn list_games(state: State<'_, AppState>) -> Result<Vec<GameRow>, String> {
    collect_games(&state.manager).await
}

/// Refresh the same rows `list_games` returns.
#[tauri::command(rename_all = "camelCase")]
pub async fn check_updates(state: State<'_, AppState>) -> Result<Vec<GameRow>, String> {
    collect_games(&state.manager).await
}

async fn collect_games(manager: &Arc<Mutex<JobManager>>) -> Result<Vec<GameRow>, String> {
    let engine = ensure_engine(manager).await?;
    tokio::task::spawn_blocking(move || load_games(&engine))
        .await
        .map_err(|err| format!("game listing failed: {err}"))?
}

/// Owned catalog games (`legendary list --json`): owned whether or not
/// installed, titles may be `null`.
#[tauri::command(rename_all = "camelCase")]
pub async fn list_owned(state: State<'_, AppState>) -> Result<Vec<OwnedRow>, String> {
    let engine = ensure_engine(&state.manager).await?;
    tokio::task::spawn_blocking(move || load_owned(&engine))
        .await
        .map_err(|err| format!("owned listing failed: {err}"))?
}

/// Engine version + accepted long flags, from the sha256-keyed capability
/// cache. No usable engine yields `{version: null, flags: []}`.
#[tauri::command(rename_all = "camelCase")]
pub async fn engine_capabilities(
    state: State<'_, AppState>,
) -> Result<EngineCapabilities, String> {
    let engine = match ensure_engine(&state.manager).await {
        Ok(engine) => engine,
        Err(err) => {
            log::debug!("engine_capabilities: no usable engine ({err})");
            return Ok(EngineCapabilities::default());
        }
    };
    let version_engine = engine.clone();
    let version = tokio::task::spawn_blocking(move || version_engine.version().ok())
        .await
        .unwrap_or(None);
    let binary = engine.binary.clone();
    let mut flags: Vec<String> = {
        let mut guard = state.manager.lock().await;
        guard
            .capabilities_for(&binary)
            .flags()
            .map(str::to_string)
            .collect()
    };
    flags.sort();
    flags.dedup();
    Ok(EngineCapabilities { version, flags })
}

/// Unique CDN hosts from `base_urls` across `installed.json` entries.
#[tauri::command(rename_all = "camelCase")]
pub async fn list_cdns(state: State<'_, AppState>) -> Result<Vec<String>, String> {
    let engine = ensure_engine(&state.manager).await?;
    let config_dir = engine.config_dir.clone();
    tokio::task::spawn_blocking(move || list_cdn_hosts(&config_dir))
        .await
        .map_err(|err| format!("cdn listing failed: {err}"))?
}

/// Start one update job. Refuses a second job, a failed preflight or a
/// missing engine; on success the proxy and the supervisor are already live.
///
/// The job is persisted as a `QUEUED` row first, then started through the same
/// path the queue driver uses, so both share one code path.
#[tauri::command(rename_all = "camelCase")]
pub async fn start_update(
    state: State<'_, AppState>,
    app_name: String,
    options: StartOptions,
) -> Result<JobSnapshot, String> {
    start_job(&state.manager, app_name, options, Operation::Update).await
}

/// Start a verify job for the app (`verify --skip-sdl --skip-dlcs`, like update).
#[tauri::command(rename_all = "camelCase")]
pub async fn start_verify(
    state: State<'_, AppState>,
    app_name: String,
    options: StartOptions,
) -> Result<JobSnapshot, String> {
    start_job(&state.manager, app_name, options, Operation::Verify).await
}

/// Start a repair job for the app (`repair --skip-sdl --skip-dlcs`).
#[tauri::command(rename_all = "camelCase")]
pub async fn start_repair(
    state: State<'_, AppState>,
    app_name: String,
    options: StartOptions,
) -> Result<JobSnapshot, String> {
    start_job(&state.manager, app_name, options, Operation::Repair).await
}

/// Install a game the account owns (`install`, FR-02). Base path comes
/// from `options.basePath`, else the persisted `installDir` pref, else the
/// engine default; SDL/DLC skipping follows the same settings surface as
/// update. Enqueue dedupe (same app waiting/active) applies.
#[tauri::command(rename_all = "camelCase")]
pub async fn start_install(
    state: State<'_, AppState>,
    app_name: String,
    options: StartOptions,
) -> Result<JobSnapshot, String> {
    start_job(&state.manager, app_name, options, Operation::Install).await
}

/// Shared start path for update/verify/repair: reserve the slot, resolve
/// persisted-prefs fallback, persist a `QUEUED` row, then launch. A second
/// queued/active job for the same app is refused by the enqueue dedupe.
async fn start_job(
    manager: &Arc<Mutex<JobManager>>,
    app_name: String,
    options: StartOptions,
    operation: Operation,
) -> Result<JobSnapshot, String> {
    // Reserve the single slot before any slow work, so the queue driver
    // cannot claim it between the check and the start.
    manager.lock().await.reserve()?;

    let engine = match ensure_engine(manager).await {
        Ok(engine) => engine,
        Err(err) => {
            manager.lock().await.release_slot();
            return Err(err);
        }
    };

    // Persisted prefs fill absent option fields before any default applies.
    let options = manager.lock().await.effective_start_options(options);

    // SDL without tags would stall on the closed stdin; refuse before any
    // row is created.
    let resolved_tags = options.install_tags.clone().unwrap_or_default();
    if let Err(err) =
        validate_sdl_requirement(options.skip_sdl.unwrap_or(true), &resolved_tags)
    {
        manager.lock().await.release_slot();
        return Err(err);
    }

    // Best-effort total size for the progress bar; a failure only means the
    // percentage stays unavailable.
    let app_for_info = app_name.clone();
    let engine_for_info = engine.clone();
    let total_bytes = tokio::task::spawn_blocking(move || {
        engine_for_info
            .info(&app_for_info)
            .ok()
            .and_then(|info| info.manifest.download_size)
    })
    .await
    .unwrap_or(None);

    let request = install_request(app_name.clone(), operation, &options);
    let argv = build(&request);

    let spec = EnqueueSpec {
        app_name: app_name.clone(),
        display_name: None,
        operation: operation.as_str().to_string(),
        priority: 0,
        engine_path: engine.binary.clone(),
        config_dir: engine.config_dir.clone(),
        install_dir: None,
        argv: argv.clone(),
        limit_bytes_per_s: options.limit_bytes_per_sec,
        not_before: options.not_before,
    };
    let job_id = match manager.lock().await.enqueue(&spec) {
        Ok(job_id) => job_id,
        Err(err) => {
            manager.lock().await.release_slot();
            return Err(err);
        }
    };

    // Minimal scheduling (FR-07): a future notBefore leaves the job QUEUED
    // for the driver instead of launching now.
    if options
        .not_before
        .is_some_and(|due| due > crate::persistence::repo::now_ms())
    {
        manager.lock().await.release_slot();
        return manager.lock().await.queued_snapshot(&job_id);
    }

    launch_job(
        manager,
        engine,
        LaunchSpec {
            job_id,
            app_name,
            argv,
            limit: options.limit_bytes_per_sec,
            options,
            total_bytes,
        },
    )
    .await
}

/// Start one already-persisted job: preflight, relay, supervisor, monitor.
///
/// Every failure after the row exists ends the job as `FAILED` with the
/// reason, so the queue never retries a start that cannot work.
pub(crate) async fn launch_job(
    manager: &Arc<Mutex<JobManager>>,
    engine: LegendaryCli,
    spec: LaunchSpec,
) -> Result<JobSnapshot, String> {
    let LaunchSpec {
        job_id,
        app_name,
        argv,
        limit,
        options,
        total_bytes,
    } = spec;

    let bucket = Arc::new(SharedBucket::new(limit.unwrap_or(0)));
    {
        let mut guard = manager.lock().await;
        if let Err(err) = guard.begin_start_with_id(
            job_id.clone(),
            app_name.clone(),
            options,
            total_bytes,
            argv.clone(),
            Arc::clone(&bucket),
        ) {
            guard.release_slot();
            return Err(err);
        }
    }

    let engine_for_checks = engine.clone();
    let preflight_result = tokio::task::spawn_blocking(move || {
        preflight(&engine_for_checks.config_dir).map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("preflight task failed: {err}"))?;
    if let Err(message) = preflight_result {
        manager.lock().await.abort_start(message.clone());
        return Err(message);
    }

    let config = ProxyConfig::from_env(&inherited_proxy_env());
    let proxy = match start(Arc::clone(&bucket), config).await {
        Ok(proxy) => proxy,
        Err(err) => {
            let message = format!("cannot start the local relay: {err}");
            manager.lock().await.abort_start(message.clone());
            return Err(message);
        }
    };

    let mut extra_env: Vec<(OsString, OsString)> = Vec::with_capacity(PROXY_ENV_KEYS.len() + 2);
    let url = OsString::from(&proxy.url_with_credentials);
    for key in PROXY_ENV_KEYS {
        extra_env.push((OsString::from(*key), url.clone()));
    }
    extra_env.push((OsString::from("NO_PROXY"), OsString::new()));
    extra_env.push((OsString::from("no_proxy"), OsString::new()));

    let spawn_spec = SpawnSpec {
        engine,
        argv,
        extra_env,
        limit_bytes_per_s: limit,
        install_dir: None,
    };
    let spawned = tokio::task::spawn_blocking(move || Supervisor::spawn(spawn_spec))
        .await
        .map_err(|err| format!("supervisor task failed: {err}"))?;
    let supervisor = match spawned {
        Ok(supervisor) => supervisor,
        Err(err) => {
            drop(proxy);
            let message = format!("cannot spawn the engine: {err}");
            manager.lock().await.abort_start(message.clone());
            return Err(message);
        }
    };

    // Persist pgid + start ticks immediately after spawn, before the
    // ANALYZING transition inside `complete_start` (§3 pid-reuse guard).
    if let Ok(start_ticks) = supervisor.start_ticks() {
        manager
            .lock()
            .await
            .record_spawn_pgid(&job_id, supervisor.pgid(), start_ticks);
    }

    let snapshot = manager
        .lock()
        .await
        .complete_start(JobSpawn { proxy, supervisor });
    let started_id = snapshot.id.clone();
    tokio::spawn(monitor(Arc::clone(manager), started_id));
    Ok(snapshot)
}

/// Current snapshot; `IDLE` when no job exists.
#[tauri::command(rename_all = "camelCase")]
pub async fn job_status(state: State<'_, AppState>) -> Result<JobSnapshot, String> {
    Ok(state.manager.lock().await.job_status())
}

/// Freeze the engine group; `PauseFailed` restores the previous state.
#[tauri::command(rename_all = "camelCase")]
pub async fn pause_job(state: State<'_, AppState>) -> Result<JobSnapshot, String> {
    let action = {
        let mut manager = state.manager.lock().await;
        manager.begin_pause()?
    };
    let supervisor = match action {
        PauseAction::Already(snapshot) => return Ok(*snapshot),
        PauseAction::Process(supervisor) => supervisor,
    };
    let paused = tokio::task::spawn_blocking(move || {
        let handle = supervisor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        handle.pause()
    })
    .await
    .map_err(|err| format!("pause task failed: {err}"))?;

    let mut manager = state.manager.lock().await;
    match paused {
        Ok(()) => Ok(manager.confirm_pause()),
        Err(err) => {
            let message = err.to_string();
            Err(manager.fail_pause(message))
        }
    }
}

/// Send `SIGCONT` and return to the state before the pause.
#[tauri::command(rename_all = "camelCase")]
pub async fn resume_job(state: State<'_, AppState>) -> Result<JobSnapshot, String> {
    let action = {
        let mut manager = state.manager.lock().await;
        manager.begin_resume()?
    };
    let supervisor = match action {
        ResumeAction::Already(snapshot) => return Ok(*snapshot),
        ResumeAction::Process(supervisor) => supervisor,
    };
    let resumed = tokio::task::spawn_blocking(move || {
        let handle = supervisor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        handle.resume()
    })
    .await
    .map_err(|err| format!("resume task failed: {err}"))?;

    let mut manager = state.manager.lock().await;
    match resumed {
        Ok(()) => Ok(manager.confirm_resume()),
        Err(err) => {
            let message = err.to_string();
            Err(manager.fail_resume(message))
        }
    }
}

/// Run the cancellation ladder off the UI thread; returns the current
/// snapshot immediately (`CANCELLED` follows via `edm://state`).
#[tauri::command(rename_all = "camelCase")]
pub async fn cancel_job(state: State<'_, AppState>) -> Result<JobSnapshot, String> {
    let action = {
        let mut manager = state.manager.lock().await;
        manager.begin_cancel()?
    };
    match action {
        CancelAction::Done(snapshot) => Ok(snapshot),
        CancelAction::Process {
            supervisor,
            job_id,
            snapshot,
        } => {
            let manager = Arc::clone(&state.manager);
            tokio::spawn(async move {
                let outcome = tokio::task::spawn_blocking(move || {
                    let handle = supervisor
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    handle.cancel().map(|_| ()).map_err(|err| err.to_string())
                })
                .await;
                let outcome = match outcome {
                    Ok(result) => result,
                    Err(err) => Err(format!("cancel task failed: {err}")),
                };
                manager.lock().await.finish_cancel(&job_id, outcome);
            });
            Ok(snapshot)
        }
    }
}

/// Live bandwidth change; persists as the current setting for later starts.
#[tauri::command(rename_all = "camelCase")]
pub async fn set_bandwidth(
    state: State<'_, AppState>,
    limit_bytes_per_sec: Option<u64>,
) -> Result<JobSnapshot, String> {
    Ok(state
        .manager
        .lock()
        .await
        .set_limit(limit_bytes_per_sec))
}

/// The persisted preferences: bandwidth limit (`null` = unlimited) and
/// max workers (`null` = engine default).
#[tauri::command(rename_all = "camelCase")]
pub async fn get_prefs(state: State<'_, AppState>) -> Result<Prefs, String> {
    state.manager.lock().await.prefs()
}

/// Partially update the persisted preferences. Payload:
/// `{ prefs: { limitBytesPerSec?: number|null, maxWorkers?: number|null } }`
/// — an absent key is unchanged, an explicit `null` limit means unlimited.
#[tauri::command(rename_all = "camelCase")]
pub async fn set_prefs(
    state: State<'_, AppState>,
    prefs: PrefsUpdate,
) -> Result<Prefs, String> {
    state.manager.lock().await.set_prefs(&prefs)
}

/// Reuse the cached engine or detect it once. Detection is blocking.
pub(crate) async fn ensure_engine(
    manager: &Arc<Mutex<JobManager>>,
) -> Result<LegendaryCli, String> {
    {
        let guard = manager.lock().await;
        if let Some(engine) = guard.engine() {
            return Ok(engine.clone());
        }
    }
    let (status, engine) = tokio::task::spawn_blocking(detect_engine_status)
        .await
        .map_err(|err| format!("engine detection failed: {err}"))?;
    let mut guard = manager.lock().await;
    guard.set_detection(status.clone(), engine.clone());
    match engine {
        Some(engine) => Ok(engine),
        None => Err(status
            .problem
            .unwrap_or_else(|| "no usable legendary engine detected".to_string())),
    }
}

/// Proxy variables captured before the child inherits anything, so the relay
/// can chain through a corporate proxy.
fn inherited_proxy_env() -> HashMap<String, String> {
    let mut env = HashMap::new();
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
    ] {
        if let Some(value) = std::env::var_os(key) {
            env.insert(key.to_string(), value.to_string_lossy().into_owned());
        }
    }
    env
}
