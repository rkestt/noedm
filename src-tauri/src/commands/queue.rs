//! Queue commands and the driver that starts the next waiting job.
//!
//! The queue itself lives in the database ([`crate::downloads::queue`]); these
//! handlers stay thin, format errors as user-readable strings and emit
//! `edm://queue` through the manager. The driver is the only automatic
//! starter: it runs in the background and claims the slot when it is free, so
//! a finished job never leaves the queue stalled.

use std::sync::Arc;
use std::time::Duration;

use tauri::State;
use tokio::sync::Mutex;

use crate::app::AppState;
use crate::commands::jobs::{ensure_engine, launch_job, LaunchSpec};
use crate::downloads::job::{
    install_request, validate_sdl_requirement, JobManager, JobSnapshot, StartOptions,
};
use crate::downloads::queue::EnqueueSpec;
use crate::engine::argv::{build, Operation};

/// How often the driver looks for work. Short enough to feel immediate, long
/// enough to cost nothing when the queue is idle.
const DRIVE_INTERVAL: Duration = Duration::from_millis(300);

/// Back-off after a failed engine detection, so a broken installation is not
/// re-probed five times a second.
const ENGINE_RETRY_INTERVAL: Duration = Duration::from_secs(15);

/// Add an update to the queue without starting it.
#[tauri::command(rename_all = "camelCase")]
pub async fn enqueue_update(
    state: State<'_, AppState>,
    app_name: String,
    options: StartOptions,
) -> Result<JobSnapshot, String> {
    let engine = ensure_engine(&state.manager).await?;
    // Persisted prefs fill absent option fields (limit / workers / FR-06
    // engine settings).
    let options = state.manager.lock().await.effective_start_options(options);
    let resolved_tags = options.install_tags.clone().unwrap_or_default();
    validate_sdl_requirement(options.skip_sdl.unwrap_or(true), &resolved_tags)?;
    let request = install_request(app_name.clone(), Operation::Update, &options);
    let argv = build(&request);
    let spec = EnqueueSpec {
        app_name: app_name.clone(),
        display_name: None,
        operation: Operation::Update.as_str().to_string(),
        priority: 0,
        engine_path: engine.binary.clone(),
        config_dir: engine.config_dir.clone(),
        install_dir: None,
        argv,
        limit_bytes_per_s: options.limit_bytes_per_sec,
        not_before: options.not_before,
    };
    let mut manager = state.manager.lock().await;
    let job_id = manager.enqueue(&spec)?;
    manager.queued_snapshot(&job_id)
}

/// The queue, ordered as it will be served.
#[tauri::command(rename_all = "camelCase")]
pub async fn list_queue(state: State<'_, AppState>) -> Result<Vec<JobSnapshot>, String> {
    state.manager.lock().await.queue_snapshots()
}

/// Remove one waiting job (`QUEUED -> CANCELLED`); returns the new queue.
#[tauri::command(rename_all = "camelCase")]
pub async fn remove_queued(
    state: State<'_, AppState>,
    job_id: String,
) -> Result<Vec<JobSnapshot>, String> {
    let mut manager = state.manager.lock().await;
    manager.remove_queued(&job_id)?;
    manager.queue_snapshots()
}

/// Set an explicit priority on a waiting job; returns the new queue.
#[tauri::command(rename_all = "camelCase")]
pub async fn reorder_queued(
    state: State<'_, AppState>,
    job_id: String,
    priority: i64,
) -> Result<Vec<JobSnapshot>, String> {
    let mut manager = state.manager.lock().await;
    manager.reorder_queued(&job_id, priority)?;
    manager.queue_snapshots()
}

/// Atomically reorder the whole queue to `ids` (first runs next); returns
/// the new queue. One transaction - a bad id changes nothing.
#[tauri::command(rename_all = "camelCase")]
pub async fn reorder_queue(
    state: State<'_, AppState>,
    ids: Vec<String>,
) -> Result<Vec<JobSnapshot>, String> {
    let mut manager = state.manager.lock().await;
    manager.reorder_queue(&ids)?;
    manager.queue_snapshots()
}

/// Move one waiting job ahead of every other; returns the new queue.
#[tauri::command(rename_all = "camelCase")]
pub async fn prioritize_queued(
    state: State<'_, AppState>,
    job_id: String,
) -> Result<Vec<JobSnapshot>, String> {
    let mut manager = state.manager.lock().await;
    manager.prioritize_queued(&job_id)?;
    manager.queue_snapshots()
}

/// Read the persisted queue pause, e.g. after a restart when the UI has no
/// other source for it.
#[tauri::command(rename_all = "camelCase")]
pub async fn queue_paused(state: State<'_, AppState>) -> Result<bool, String> {
    state.manager.lock().await.read_queue_paused()
}

/// Pause or resume the whole queue; returns the new setting.
#[tauri::command(rename_all = "camelCase")]
pub async fn set_queue_paused(
    state: State<'_, AppState>,
    paused: bool,
) -> Result<bool, String> {
    state.manager.lock().await.set_queue_paused(paused)?;
    Ok(paused)
}

/// Read the persisted auto-start setting (default `true`).
#[tauri::command(rename_all = "camelCase")]
pub async fn queue_auto_start(state: State<'_, AppState>) -> Result<bool, String> {
    state.manager.lock().await.read_queue_auto_start()
}

/// Enable or disable driver auto-start; returns the new setting. Manual
/// starts still work while disabled.
#[tauri::command(rename_all = "camelCase")]
pub async fn set_queue_auto_start(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<bool, String> {
    state.manager.lock().await.set_queue_auto_start(enabled)?;
    Ok(enabled)
}

/// Background starter: when the slot is free, take the highest-priority
/// waiting job and run it. Stops nothing by itself; a terminal job frees the
/// slot, and a paused queue makes [`JobManager::start_next`] return `None`.
pub async fn queue_driver(manager: Arc<Mutex<JobManager>>) {
    loop {
        tokio::time::sleep(DRIVE_INTERVAL).await;
        let pending = match manager.lock().await.start_next() {
            Ok(pending) => pending,
            Err(err) => {
                log::warn!("queue driver: cannot read the queue: {err}");
                continue;
            }
        };
        let Some(pending) = pending else {
            continue;
        };

        let engine = match ensure_engine(&manager).await {
            Ok(engine) => engine,
            Err(err) => {
                // The job stays QUEUED: the user can fix the engine and the
                // queue resumes by itself.
                log::warn!("queue driver: no usable engine yet: {err}");
                manager.lock().await.release_slot();
                tokio::time::sleep(ENGINE_RETRY_INTERVAL).await;
                continue;
            }
        };

        let limit = pending.limit_bytes_per_s;
        let spec = LaunchSpec {
            job_id: pending.job_id,
            app_name: pending.app_name,
            argv: pending.argv,
            limit,
            options: StartOptions {
                limit_bytes_per_sec: limit,
                ..StartOptions::default()
            },
            total_bytes: None,
        };
        if let Err(err) = launch_job(&manager, engine, spec).await {
            log::warn!("queue driver: cannot start the next job: {err}");
        }
    }
}
