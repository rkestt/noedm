//! History commands (FR-08): finished-job rows, newest first.
//!
//! The rows are written by the manager when a job becomes terminal; these
//! handlers only read, delete and clear them, always returning the
//! refreshed list so the UI can re-render in one round trip.

use tauri::State;

use crate::app::AppState;
use crate::downloads::job::HistoryRow;

/// Every history row, newest first.
#[tauri::command(rename_all = "camelCase")]
pub async fn list_history(state: State<'_, AppState>) -> Result<Vec<HistoryRow>, String> {
    state.manager.lock().await.history_rows()
}

/// Delete one history row by job id; returns the refreshed list.
#[tauri::command(rename_all = "camelCase")]
pub async fn delete_history(
    state: State<'_, AppState>,
    id: String,
) -> Result<Vec<HistoryRow>, String> {
    state.manager.lock().await.delete_history(&id)
}

/// Delete every history row; returns the refreshed (empty) list.
#[tauri::command(rename_all = "camelCase")]
pub async fn clear_history(state: State<'_, AppState>) -> Result<Vec<HistoryRow>, String> {
    state.manager.lock().await.clear_history()
}
