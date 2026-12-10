//! Window-close commands (FR-09): the frontend dialog shown on
//! `edm://close-requested` calls these, and the settings commands persist
//! `ui.close_behavior` so the next close needs no dialog (or asks again).
//!
//! Quit paths: `close_quit_interrupt` runs the same resumable shutdown the
//! exit path runs (`shutdown_active_job`: SIGINT-first ladder, the job stays
//! resumable after a restart); `close_quit_cancel` runs the cancellation
//! ladder instead, so the job ends `CANCELLED`. Both exit with code 0.

use std::time::Duration;

use tauri::{AppHandle, Manager, State};

use crate::app::{shutdown_active_job, AppState};
use crate::configuration::settings::CloseBehavior;
use crate::downloads::job::{CancelAction, EXIT_CLEANUP_TIMEOUT};

/// Hide the main window to the tray; the app (and any job) keeps running.
/// Refused when no tray icon was registered at startup: a hidden window
/// with no tray to restore it from would strand the app (a second launch
/// exits via the single-instance plugin).
#[tauri::command(rename_all = "camelCase")]
pub async fn close_hide_to_tray(
    app_handle: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    if !state.tray_available() {
        return Err(
            "system tray is not available; cannot hide the window to the tray".to_string(),
        );
    }
    let window = app_handle
        .get_webview_window("main")
        .ok_or_else(|| "main window not found".to_string())?;
    window
        .hide()
        .map_err(|err| format!("cannot hide the window: {err}"))
}

/// Interrupt the active job resumably (the exit-path ladder), then exit 0.
#[tauri::command(rename_all = "camelCase")]
pub async fn close_quit_interrupt(app_handle: AppHandle) -> Result<(), String> {
    // `shutdown_active_job` blocking-locks the manager, so it runs on a
    // blocking thread instead of a runtime worker.
    let handle = app_handle.clone();
    tokio::task::spawn_blocking(move || shutdown_active_job(&handle))
    .await
    .map_err(|err| format!("shutdown task failed: {err}"))?;
    app_handle.exit(0);
    Ok(())
}

/// Cancel the active job (cancellation ladder, job ends `CANCELLED`), then
/// exit 0. With no active job there is nothing to cancel and the app still
/// exits: quitting was the user's choice.
#[tauri::command(rename_all = "camelCase")]
pub async fn close_quit_cancel(
    app_handle: AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let action = {
        let mut manager = state.manager.lock().await;
        manager.begin_cancel()
    };
    match action {
        Ok(CancelAction::Process {
            supervisor, job_id, ..
        }) => {
            let outcome = tokio::task::spawn_blocking(move || {
                let handle = supervisor
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                handle.cancel().map(|_| ()).map_err(|err| err.to_string())
            })
            .await
            .map_err(|err| format!("cancel task failed: {err}"))?;
            state.manager.lock().await.finish_cancel(&job_id, outcome);
        }
        Ok(CancelAction::Done(snapshot)) => {
            // Already cancel_pending: another task owns the ladder. Wait
            // (bounded) for it to land the terminal state, so the persisted
            // outcome is CANCELLED rather than app_quit-interrupted.
            if !snapshot.id.is_empty()
                && !matches!(snapshot.state.as_str(), "COMPLETED" | "FAILED" | "CANCELLED")
            {
                wait_for_terminal(&state, &snapshot.id).await;
            }
        }
        Err(err) => log::warn!("close quit with cancel: {err}; exiting anyway"),
    }
    app_handle.exit(0);
    Ok(())
}

/// Poll until job `job_id` leaves the active slot (terminal, replaced or
/// gone), bounded by the shutdown ladder budget ([`EXIT_CLEANUP_TIMEOUT`]).
/// On timeout, log and return: the caller exits anyway.
async fn wait_for_terminal(state: &State<'_, AppState>, job_id: &str) {
    let deadline = tokio::time::Instant::now() + EXIT_CLEANUP_TIMEOUT;
    loop {
        {
            let guard = state.manager.lock().await;
            let snapshot = guard.job_status();
            if snapshot.id != job_id
                || matches!(snapshot.state.as_str(), "COMPLETED" | "FAILED" | "CANCELLED")
            {
                return;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            log::warn!(
                "close quit with cancel: job {job_id} still not terminal after {:?}; exiting anyway",
                EXIT_CLEANUP_TIMEOUT
            );
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The persisted close behavior token: `"ask"`, `"tray"` or `"quit"`.
#[tauri::command(rename_all = "camelCase")]
pub async fn get_close_behavior(state: State<'_, AppState>) -> Result<String, String> {
    Ok(state
        .manager
        .lock()
        .await
        .close_behavior()
        .as_str()
        .to_string())
}

/// Persist a new close behavior; unknown tokens are rejected and nothing
/// is written. Returns the stored token.
#[tauri::command(rename_all = "camelCase")]
pub async fn set_close_behavior(
    state: State<'_, AppState>,
    behavior: String,
) -> Result<String, String> {
    let parsed = CloseBehavior::parse(&behavior)?;
    state.manager.lock().await.set_close_behavior(parsed)?;
    Ok(parsed.as_str().to_string())
}
