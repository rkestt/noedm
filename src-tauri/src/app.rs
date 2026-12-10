//! Tauri 2 shell around the engine-agnostic `edm` core.
//!
//! Phase 2 wiring: [`AppState`] owns the single [`JobManager`], the command
//! surface lives in [`crate::commands`], and state/metrics/queue leave through
//! the `edm://state`, `edm://metrics` and `edm://queue` events. On exit the
//! active job is interrupted with the SIGINT-first ladder and the relay is
//! stopped.
//!
//! Startup order matters (ADR-010, ARCHITECTURE.md §8):
//! 1. the single-instance plugin is registered **first**, before any other
//!    plugin, as its documentation requires;
//! 2. the database is opened, migrated and reconciled (orphan groups
//!    terminated, interrupted jobs re-queued) before commands are registered;
//! 3. a database newer than this binary aborts the start instead of running
//!    against a schema it does not understand.

use std::sync::Arc;

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::commands::diagnostics::install_log_capture;
use crate::downloads::job::{
    decide_close, shutdown_manager, CloseDecision, EventSink, JobManager, JobSnapshot,
};
use crate::downloads::queue::{recover, SystemProbe};
use crate::persistence::db::Db;
use crate::persistence::migrations;

/// File name of the database inside the app data directory.
const DATABASE_FILE: &str = "edm.sqlite3";

/// Managed state shared by every command.
pub struct AppState {
    pub manager: Arc<tokio::sync::Mutex<JobManager>>,
    /// Whether the tray icon registered at startup. Hide-to-tray is only
    /// offered when this is true; a hidden window with no tray (or no way
    /// back) would strand the app, since a second launch exits via the
    /// single-instance plugin.
    tray_available: Arc<std::sync::atomic::AtomicBool>,
}

impl AppState {
    /// True only after `install_tray` succeeded during setup.
    pub fn tray_available(&self) -> bool {
        self.tray_available
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Bridges manager snapshots to Tauri events.
struct TauriSink(tauri::AppHandle);

impl EventSink for TauriSink {
    fn state(&self, snapshot: &JobSnapshot) {
        if let Err(err) = self.0.emit("edm://state", snapshot) {
            log::warn!("cannot emit edm://state: {err}");
        }
    }

    fn metrics(&self, snapshot: &JobSnapshot) {
        if let Err(err) = self.0.emit("edm://metrics", snapshot) {
            log::warn!("cannot emit edm://metrics: {err}");
        }
    }

    fn queue(&self, rows: &[JobSnapshot]) {
        if let Err(err) = self.0.emit("edm://queue", rows) {
            log::warn!("cannot emit edm://queue: {err}");
        }
    }

    /// FR-09 desktop notification on terminal COMPLETED/FAILED. Best
    /// effort: a notification failure only logs, never fails the job. The
    /// synchronous D-Bus `show()` runs on its own thread so the manager
    /// lock (held by `persist_job`'s caller) is never held during it.
    fn job_finished(&self, snapshot: &JobSnapshot) {
        let verb = match snapshot.state.as_str() {
            "COMPLETED" => "completed",
            "FAILED" => "failed",
            _ => return,
        };
        let body = format!(
            "{} {} {}",
            snapshot.app_name,
            snapshot.operation.as_str(),
            verb
        );
        let handle = self.0.clone();
        std::thread::spawn(move || {
            if let Err(err) = handle
                .notification()
                .builder()
                .title("NoedM")
                .body(body)
                .show()
            {
                log::warn!("cannot show the job-finished notification: {err}");
            }
        });
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    install_log_capture();

    let app = tauri::Builder::default()
        // Registered before any other plugin, as the plugin's documentation
        // requires: the second process must be rejected before it can touch
        // the queue slot. A running window cannot be raised on Wayland, so the
        // plugin's callback only logs; the second launch exits.
        .plugin(tauri_plugin_single_instance::init(|_app, argv, cwd| {
            log::warn!(
                "edm is already running (cwd {cwd}, argv {argv:?}); \
                 this launch exits and leaves the queue slot to the first instance"
            );
        }))
        // WebKitGTK denies `navigator.clipboard.writeText`, so the webview
        // writes the diagnostics report through the Rust clipboard instead.
        // Capability: `clipboard-manager:allow-write-text` in
        // `capabilities/default.json`.
        .plugin(tauri_plugin_clipboard_manager::init())
        // Terminal job states notify through `TauriSink::job_finished`.
        // Capability: `notification:allow-notify` in `capabilities/default.json`.
        .plugin(tauri_plugin_notification::init())
        .on_window_event(handle_window_event)
        .setup(|app| {
            // Tauri decides dev vs production with the `custom-protocol`
            // feature, not with `debug_assertions` (see `tauri::is_dev`). A
            // plain `cargo build` therefore writes a dev-mode binary to
            // `target/debug/edm` that loads `build.devUrl` and embeds no
            // frontend: with no dev server the window stays black. Name the
            // mode so that failure is diagnosable from the log.
            if tauri::is_dev() {
                log::warn!(
                    "dev build: the frontend is loaded from build.devUrl; a black window \
                     means the dev server is not running. Use `pnpm tauri build` for a \
                     binary with the frontend embedded"
                );
            } else {
                log::info!("production build: the frontend is embedded from build.frontendDist");
            }
            let db = match open_database(app.handle()) {
                Ok(db) => db,
                Err(err) => {
                    log::error!("refusing to start: {err}");
                    eprintln!("edm: refusing to start: {err}");
                    return Err(err);
                }
            };
            let manager = Arc::new(tokio::sync::Mutex::new(JobManager::new_with_db(
                Arc::new(TauriSink(app.handle().clone())),
                db,
            )));
            let tray_available = Arc::new(std::sync::atomic::AtomicBool::new(false));
            app.manage(AppState {
                manager: Arc::clone(&manager),
                tray_available: Arc::clone(&tray_available),
            });
            // A tray failure (no StatusNotifier host, Wayland quirks) must
            // not abort startup: run tray-less and let the close policy
            // fall back to asking instead of hiding.
            match install_tray(app.handle()) {
                Ok(()) => {
                    tray_available.store(true, std::sync::atomic::Ordering::Relaxed);
                    log::info!("system tray icon installed");
                }
                Err(err) => {
                    log::warn!(
                        "system tray unavailable ({err}); continuing without it, \
                         close-to-tray will fall back to asking"
                    );
                }
            }
            tauri::async_runtime::spawn(crate::commands::queue::queue_driver(manager));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            crate::commands::jobs::detect_engine,
            crate::commands::jobs::list_games,
            crate::commands::jobs::check_updates,
            crate::commands::jobs::start_update,
            crate::commands::jobs::start_install,
            crate::commands::jobs::list_owned,
            crate::commands::jobs::engine_capabilities,
            crate::commands::jobs::list_cdns,
            crate::commands::jobs::job_status,
            crate::commands::jobs::pause_job,
            crate::commands::jobs::resume_job,
            crate::commands::jobs::cancel_job,
            crate::commands::jobs::set_bandwidth,
            crate::commands::jobs::start_verify,
            crate::commands::jobs::start_repair,
            crate::commands::jobs::get_prefs,
            crate::commands::jobs::set_prefs,
            crate::commands::history::list_history,
            crate::commands::history::delete_history,
            crate::commands::history::clear_history,
            crate::commands::queue::reorder_queue,
            crate::commands::queue::queue_auto_start,
            crate::commands::queue::set_queue_auto_start,
            crate::commands::diagnostics::export_diagnostics,
            crate::commands::queue::enqueue_update,
            crate::commands::queue::list_queue,
            crate::commands::queue::remove_queued,
            crate::commands::queue::reorder_queued,
            crate::commands::queue::prioritize_queued,
            crate::commands::queue::set_queue_paused,
            crate::commands::queue::queue_paused,
            crate::commands::close::close_hide_to_tray,
            crate::commands::close::close_quit_interrupt,
            crate::commands::close::close_quit_cancel,
            crate::commands::close::get_close_behavior,
            crate::commands::close::set_close_behavior,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|app_handle, event| match event {
        tauri::RunEvent::ExitRequested { .. } => shutdown_active_job(app_handle),
        tauri::RunEvent::WindowEvent {
            event: tauri::WindowEvent::Destroyed,
            ..
        } => shutdown_active_job(app_handle),
        _ => {}
    });
}

/// Open the app data database, migrate it and reconcile interrupted jobs.
///
/// A newer `user_version` is an error, not a warning: running against a
/// schema written by a newer build would corrupt it (ADR-007).
fn open_database(
    app_handle: &tauri::AppHandle,
) -> Result<Arc<Db>, Box<dyn std::error::Error>> {
    let data_dir = app_handle.path().app_data_dir()?;
    std::fs::create_dir_all(&data_dir)?;
    let db = Arc::new(Db::open(data_dir.join(DATABASE_FILE))?);
    migrations::migrate(&db)?;
    let report = recover(&db, &SystemProbe)?;
    log::info!(
        "startup recovery: {} orphan group(s) terminated, {} re-queued, {} failed, \
         {} paused ({} resumed via restart), {} waiting",
        report.orphans_terminated,
        report.requeued.len(),
        report.failed.len(),
        report.paused.len(),
        report.resumed_paused.len(),
        report.untouched_queued
    );
    Ok(db)
}

/// Interrupt the active job (resumable, not cancelled) and stop the relay.
/// Idempotent: the handles are taken out, so a second call does nothing.
pub(crate) fn shutdown_active_job(app_handle: &tauri::AppHandle) {
    let Some(state) = app_handle.try_state::<AppState>() else {
        return;
    };
    shutdown_manager(&state.manager);
}

/// Window close policy (FR-09): no active job, or behavior `quit`, closes
/// normally (the exit path above runs the shutdown ladder); `tray` hides to
/// the tray; `ask` prevents the close and emits `edm://close-requested` with
/// the active [`JobSnapshot`] for the frontend dialog.
///
/// Runs on the main thread, outside the tokio runtime, so the short
/// `blocking_lock` read matches what the exit path already does.
fn handle_window_event(window: &tauri::Window, event: &tauri::WindowEvent) {
    let tauri::WindowEvent::CloseRequested { api, .. } = event else {
        return;
    };
    if window.label() != "main" {
        return;
    }
    let app_handle = window.app_handle();
    let Some(state) = app_handle.try_state::<AppState>() else {
        return;
    };
    let (decision, snapshot) = {
        let guard = state.manager.blocking_lock();
        (
            decide_close(guard.has_active_job(), guard.close_behavior()),
            guard.job_status(),
        )
    };
    match decision {
        CloseDecision::Allow => {}
        // Hiding is only safe with a registered tray to bring the window
        // back from; without one, fall back to asking (never strand a
        // hidden window — a second launch exits via single-instance).
        CloseDecision::HideToTray if state.tray_available() => {
            api.prevent_close();
            if let Err(err) = window.hide() {
                log::warn!("cannot hide the window to the tray: {err}");
            }
        }
        CloseDecision::HideToTray | CloseDecision::AskFrontend => {
            if matches!(decision, CloseDecision::HideToTray) {
                log::warn!(
                    "close behavior is tray but no tray icon is registered; asking instead"
                );
            }
            api.prevent_close();
            if let Err(err) = app_handle.emit("edm://close-requested", &snapshot) {
                log::warn!("cannot emit edm://close-requested: {err}");
            }
        }
    }
}

/// Tray icon with Show/Quit (FR-09). Quit takes the interrupt path (resumable
/// shutdown ladder, then exit 0); a left click toggles the main window, so
/// the menu itself opens on right click.
fn install_tray(
    app_handle: &tauri::AppHandle,
) -> Result<(), Box<dyn std::error::Error>> {
    let show = MenuItem::with_id(app_handle, "show", "Show", true, None::<&str>)?;
    let quit = MenuItem::with_id(app_handle, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app_handle, &[&show, &quit])?;

    let mut builder = TrayIconBuilder::new()
        .menu(&menu)
        .tooltip("NoedM")
        .show_menu_on_left_click(false)
        .on_menu_event(|app_handle, event| match event.id().as_ref() {
            "show" => show_main_window(app_handle),
            // Off the menu/main thread: the shutdown ladder may block up
            // to EXIT_CLEANUP_TIMEOUT. Same path as close_quit_interrupt.
            "quit" => {
                let handle = app_handle.clone();
                std::thread::spawn(move || {
                    shutdown_active_job(&handle);
                    handle.exit(0);
                });
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_main_window(tray.app_handle());
            }
        });
    if let Some(icon) = app_handle.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app_handle)?;
    Ok(())
}

/// Unhide and focus the main window.
fn show_main_window(app_handle: &tauri::AppHandle) {
    let Some(window) = app_handle.get_webview_window("main") else {
        log::warn!("tray show: main window not found");
        return;
    };
    if let Err(err) = window.show() {
        log::warn!("cannot show the main window: {err}");
    }
    if let Err(err) = window.set_focus() {
        log::warn!("cannot focus the main window: {err}");
    }
}

/// Left-click on the tray icon: visible window hides, hidden one shows.
fn toggle_main_window(app_handle: &tauri::AppHandle) {
    let Some(window) = app_handle.get_webview_window("main") else {
        log::warn!("tray toggle: main window not found");
        return;
    };
    match window.is_visible() {
        Ok(true) => {
            if let Err(err) = window.hide() {
                log::warn!("cannot hide the main window: {err}");
            }
        }
        Ok(false) => show_main_window(app_handle),
        Err(err) => log::warn!("cannot read the main window visibility: {err}"),
    }
}
