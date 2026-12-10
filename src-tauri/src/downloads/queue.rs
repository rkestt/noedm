//! Persistent download queue over the `jobs` table: one execution slot
//! (FR-03), ordering by priority, and startup reconciliation of rows left by
//! a previous run (ARCHITECTURE.md §5, §8).
//!
//! The queue holds no in-memory list: SQLite is the queue. Every method is a
//! short transaction, so a second process cannot serve the same slot and a
//! crash cannot lose an entry. Spawning the engine needs the async command
//! layer, so [`Queue::next`] only *chooses* the next row; the caller
//! transitions it with [`Queue::mark_started`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::downloads::state::JobState;
use crate::persistence::db::{Db, PersistenceError, Result};
use crate::persistence::repo::{
    self, HistoryInsert, JobRow, NewJob, StateUpdate,
};

/// Retry limit for crash recovery: `attempt` above this fails the job.
pub const MAX_ATTEMPTS: i64 = 3;

/// Backoff before the next attempt after a transient failure: 15 s, 60 s,
/// 180 s for attempts 0, 1, 2 (and beyond, until the attempt limit bites).
pub fn backoff_for_attempt(attempt: i64) -> Duration {
    match attempt {
        i64::MIN..=0 => Duration::from_secs(15),
        1 => Duration::from_secs(60),
        _ => Duration::from_secs(180),
    }
}

/// Settings key for the global queue pause.
pub const QUEUE_PAUSED_KEY: &str = "queue.paused";

/// Settings key for driver auto-start of the next queued job (default on).
pub const QUEUE_AUTO_START_KEY: &str = "queue.auto_start";

/// Everything needed to create one queue entry.
#[derive(Debug, Clone)]
pub struct EnqueueSpec {
    pub app_name: String,
    pub display_name: Option<String>,
    /// `install | update | verify | repair`.
    pub operation: String,
    pub priority: i64,
    pub engine_path: PathBuf,
    pub config_dir: PathBuf,
    pub install_dir: Option<PathBuf>,
    /// Exactly what will be executed, persisted as JSON.
    pub argv: Vec<OsString>,
    pub limit_bytes_per_s: Option<u64>,
    /// Earliest claim time (Unix ms) for minimal scheduling (FR-07);
    /// `None` = due now.
    pub not_before: Option<i64>,
}

impl EnqueueSpec {
    /// A spec for one app, with the defaults Phase 2 uses.
    pub fn new(
        app_name: impl Into<String>,
        engine_path: impl Into<PathBuf>,
        config_dir: impl Into<PathBuf>,
        argv: Vec<OsString>,
    ) -> Self {
        Self {
            app_name: app_name.into(),
            display_name: None,
            operation: "update".to_string(),
            priority: 0,
            engine_path: engine_path.into(),
            config_dir: config_dir.into(),
            install_dir: None,
            argv,
            limit_bytes_per_s: None,
            not_before: None,
        }
    }
}

/// Extra columns written when a job reaches a terminal state.
#[derive(Debug, Clone, Default)]
pub struct TerminalDetail<'a> {
    /// §5 event name, e.g. `job_succeeded`.
    pub event: &'a str,
    pub error_class: Option<&'a str>,
    pub exit_code: Option<i32>,
    pub exit_signal: Option<i32>,
    pub bytes_total: Option<u64>,
    pub avg_bytes_per_s: Option<u64>,
    pub peak_bytes_per_s: Option<u64>,
}

/// Write a terminal state, its event and the history row in one transaction.
pub fn mark_terminal(
    db: &Db,
    update: &StateUpdate<'_>,
    history: &HistoryInsert<'_>,
) -> Result<()> {
    let mut conn = db.conn();
    let transaction = conn.transaction()?;
    repo::update_job_state_in(&transaction, history.job_id, update)?;
    repo::insert_history_in(&transaction, history)?;
    transaction.commit()?;
    Ok(())
}

/// Handle on the persistent queue.
#[derive(Clone)]
pub struct Queue {
    db: Arc<Db>,
}

impl Queue {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    /// Create a `QUEUED` job and return its id. Refused when the same app
    /// already has a `QUEUED` or active job (FR-03 dedupe).
    pub fn enqueue(&self, spec: &EnqueueSpec) -> Result<String> {
        if repo::has_queued_or_active_job_for_app(&self.db, &spec.app_name)? {
            return Err(PersistenceError::Other(format!(
                "app {} already has a queued or running job",
                spec.app_name
            )));
        }
        let id = crate::downloads::job::next_job_id();
        let argv_json = serde_json::to_string(
            &spec
                .argv
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
        )
        .map_err(|err| PersistenceError::Other(format!("cannot serialise argv: {err}")))?;
        let job = NewJob {
            id: id.clone(),
            app_name: spec.app_name.clone(),
            display_name: spec.display_name.clone(),
            operation: spec.operation.clone(),
            priority: spec.priority,
            engine_path: spec.engine_path.display().to_string(),
            config_dir: spec.config_dir.display().to_string(),
            install_dir: spec.install_dir.as_ref().map(|path| path.display().to_string()),
            argv_json,
            limit_bytes_per_s: spec.limit_bytes_per_s,
            not_before: spec.not_before,
            created_at: repo::now_ms(),
        };
        repo::insert_job(&self.db, &job)?;
        log::info!("queue: enqueued {id} for {}", spec.app_name);
        Ok(id)
    }

    /// Remove a waiting job: `QUEUED -> CANCELLED` via `job_cancelled` (§5),
    /// or a `PAUSED` row whose process is not the queue's business any more
    /// (direct `cancel_confirmed`, §5). Any other state is refused: a live
    /// job must go through the cancellation ladder.
    pub fn remove(&self, job_id: &str) -> Result<()> {
        let row = self
            .get(job_id)?
            .ok_or_else(|| PersistenceError::JobNotFound(job_id.to_string()))?;
        let (event, payload) = match row.state.as_str() {
            "QUEUED" => (
                "job_cancelled",
                r#"{"event":"job_cancelled","state":"CANCELLED"}"#,
            ),
            "PAUSED" => (
                "cancel_confirmed",
                r#"{"event":"cancel_confirmed","state":"CANCELLED"}"#,
            ),
            other => {
                return Err(PersistenceError::Other(format!(
                    "job {job_id} is {other}: only QUEUED or PAUSED jobs can be removed"
                )))
            }
        };
        let now = repo::now_ms();
        repo::update_job_state(
            &self.db,
            &row.id,
            &StateUpdate {
                state: "CANCELLED",
                finished_at: Some(now),
                event,
                payload: Some(payload),
                at: now,
                ..StateUpdate::default()
            },
        )?;
        log::info!("queue: removed {}", row.id);
        Ok(())
    }

    /// Set an explicit priority (higher runs first).
    pub fn reorder(&self, job_id: &str, priority: i64) -> Result<()> {
        let row = self.require_queued(job_id)?;
        let changed = repo::set_priority(&self.db, &row.id, priority)?;
        if changed == 0 {
            return Err(PersistenceError::JobNotFound(job_id.to_string()));
        }
        log::info!("queue: {} priority set to {priority}", row.id);
        Ok(())
    }

    /// Put one job ahead of every other waiting job.
    pub fn prioritize(&self, job_id: &str) -> Result<()> {
        let row = self.require_queued(job_id)?;
        let priority = repo::max_priority(&self.db)?.saturating_add(1);
        repo::set_priority(&self.db, &row.id, priority)?;
        log::info!("queue: {} prioritized to {priority}", row.id);
        Ok(())
    }

    /// The highest-priority `QUEUED` job that is due, and only while the
    /// slot is free. A row is due when both gates have passed —
    /// `max(next_attempt_at, not_before)` (FR-07) — so a future
    /// `next_attempt_at` or a future `not_before` is never served, while a
    /// later row that is due still is.
    pub fn next(&self) -> Result<Option<JobRow>> {
        if repo::has_active_job(&self.db)? {
            return Ok(None);
        }
        let now = repo::now_ms();
        let rows = repo::list_queue(&self.db)?;
        Ok(rows.into_iter().find(|row| {
            row.state == "QUEUED"
                && row.next_attempt_at.is_none_or(|due| due <= now)
                && row.not_before.is_none_or(|due| due <= now)
        }))
    }

    /// Move every due `RECOVERING` row back to `QUEUED` (attempt + 1), or to
    /// `FAILED` when its attempts are exhausted. Rows whose
    /// `next_attempt_at` is still in the future stay `RECOVERING`.
    /// Returns the re-queued ids.
    pub fn promote_due_recovering(&self) -> Result<Vec<String>> {
        let (requeued, _failed) = promote_due_recovering(&self.db, repo::now_ms())?;
        Ok(requeued)
    }

    /// Nothing to pause before the engine exists (§5: a `QUEUED` job has no
    /// process). Reported as an error, never a silent success.
    pub fn pause(&self, job_id: &str) -> Result<()> {
        let row = self
            .get(job_id)?
            .ok_or_else(|| PersistenceError::JobNotFound(job_id.to_string()))?;
        if row.state == "QUEUED" {
            return Err(PersistenceError::Other(format!(
                "job {job_id} is still QUEUED: nothing to pause before it starts"
            )));
        }
        Err(PersistenceError::Other(format!(
            "job {job_id} is {}: pause it through the running job, not the queue",
            row.state
        )))
    }

    /// Nothing to resume before the engine exists; see [`Queue::pause`].
    pub fn resume(&self, job_id: &str) -> Result<()> {
        let row = self
            .get(job_id)?
            .ok_or_else(|| PersistenceError::JobNotFound(job_id.to_string()))?;
        if row.state == "QUEUED" {
            return Err(PersistenceError::Other(format!(
                "job {job_id} is still QUEUED: nothing to resume before it starts"
            )));
        }
        Err(PersistenceError::Other(format!(
            "job {job_id} is {}: resume it through the running job, not the queue",
            row.state
        )))
    }

    /// `QUEUED -> PREPARING` with the `job_started` event.
    pub fn mark_started(&self, job_id: &str) -> Result<()> {
        let now = repo::now_ms();
        repo::update_job_state(
            &self.db,
            job_id,
            &StateUpdate {
                state: "PREPARING",
                started_at: Some(now),
                event: "job_started",
                payload: Some(r#"{"event":"job_started","state":"PREPARING"}"#),
                at: now,
                ..StateUpdate::default()
            },
        )
    }

    /// Record a terminal state, its event and the denormalised history row.
    pub fn mark_terminal(
        &self,
        job_id: &str,
        state: JobState,
        detail: &TerminalDetail<'_>,
    ) -> Result<()> {
        if !state.is_terminal() {
            return Err(PersistenceError::Other(format!(
                "{state} is not a terminal state"
            )));
        }
        let now = repo::now_ms();
        let state_text = state.to_string();
        let payload = format!("{{\"event\":\"{}\",\"state\":\"{}\"}}", detail.event, state_text);
        let update = StateUpdate {
            state: &state_text,
            finished_at: Some(now),
            exit_code: Some(detail.exit_code),
            exit_signal: Some(detail.exit_signal),
            error_class: Some(detail.error_class),
            event: detail.event,
            payload: Some(&payload),
            at: now,
            ..StateUpdate::default()
        };
        let history = HistoryInsert {
            job_id,
            finished_at: now,
            bytes_total: detail.bytes_total,
            avg_bytes_per_s: detail.avg_bytes_per_s,
            peak_bytes_per_s: detail.peak_bytes_per_s,
            final_state: &state_text,
            error_class: detail.error_class,
        };
        mark_terminal(&self.db, &update, &history)
    }

    /// One row, whatever its state.
    pub fn get(&self, job_id: &str) -> Result<Option<JobRow>> {
        repo::get_job(&self.db, job_id)
    }

    /// The queue as the UI shows it.
    pub fn list(&self) -> Result<Vec<JobRow>> {
        repo::list_queue(&self.db)
    }

    /// Atomically reorder waiting jobs: `ids` order is the run order
    /// (first runs next). One transaction; a bad id changes nothing.
    pub fn reorder_all(&self, ids: &[String]) -> Result<()> {
        repo::reorder_queue(&self.db, ids)?;
        log::info!("queue: reordered {} job(s)", ids.len());
        Ok(())
    }

    /// Is the whole queue paused?
    pub fn paused(&self) -> Result<bool> {
        crate::configuration::settings::queue_paused(&self.db)
    }

    /// Does the driver auto-start the next job? (Default `true`.)
    pub fn auto_start(&self) -> Result<bool> {
        crate::configuration::settings::queue_auto_start(&self.db)
    }

    /// Enable or disable driver auto-start; persists across restarts.
    /// Manual starts still work when disabled.
    pub fn set_auto_start(&self, enabled: bool) -> Result<()> {
        crate::configuration::settings::set_queue_auto_start(&self.db, enabled)?;
        log::info!(
            "queue: auto-start {}",
            if enabled { "enabled" } else { "disabled" }
        );
        Ok(())
    }

    /// Pause or resume the whole queue; persists across restarts.
    pub fn set_paused(&self, paused: bool) -> Result<()> {
        crate::configuration::settings::set_queue_paused(&self.db, paused)?;
        log::info!(
            "queue: {} by user",
            if paused { "paused" } else { "resumed" }
        );
        Ok(())
    }

    fn require_queued(&self, job_id: &str) -> Result<JobRow> {
        let row = self
            .get(job_id)?
            .ok_or_else(|| PersistenceError::JobNotFound(job_id.to_string()))?;
        if row.state == "QUEUED" {
            return Ok(row);
        }
        Err(PersistenceError::NotQueued(row.id.clone(), row.state.clone()))
    }
}

/// Where legendary keeps a job's resume file: `<config>/tmp/<app>.resume`.
pub fn resume_path(config_dir: &Path, app_name: &str) -> PathBuf {
    config_dir.join("tmp").join(format!("{app_name}.resume"))
}

// ---------------------------------------------------------------------------
// Startup recovery
// ---------------------------------------------------------------------------

/// Process facts recovery needs, injectable so tests never touch `/proc`.
pub trait ProcessProbe: Send + Sync {
    /// Is `pgid` alive *and* still the process the row recorded?
    fn alive(&self, pgid: i32, start_ticks: u64) -> bool;
    /// Terminate a group left over from a previous run (SIGCONT/TERM/KILL).
    fn terminate(&self, pgid: i32);
    /// Terminate `pgid` only if its leader still carries `start_ticks`,
    /// re-verified immediately before signalling. Defaults to [`Self::terminate`].
    fn terminate_verified(&self, pgid: i32, start_ticks: u64) {
        let _ = start_ticks;
        self.terminate(pgid);
    }
    /// A foreign legendary group using `config_dir`, as `(pgid, leader start
    /// ticks)`, for rows whose pgid was never persisted. Default: none.
    fn foreign_engine(&self, _config_dir: &Path) -> Option<(i32, u64)> {
        None
    }
}

/// The real system, reading `/proc` and signalling process groups.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemProbe;

impl ProcessProbe for SystemProbe {
    fn alive(&self, pgid: i32, start_ticks: u64) -> bool {
        if pgid <= 0 {
            return false;
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pgid}/stat")) else {
            return false;
        };
        proc_matches_group(&stat, pgid, start_ticks)
    }

    fn terminate(&self, pgid: i32) {
        crate::downloads::supervisor::cleanup_group(pgid);
    }

    fn terminate_verified(&self, pgid: i32, start_ticks: u64) {
        crate::downloads::supervisor::cleanup_group_verified(pgid, start_ticks);
    }

    fn foreign_engine(&self, config_dir: &Path) -> Option<(i32, u64)> {
        let pid = crate::downloads::preflight::foreign_engine_pid(config_dir)? as i32;
        let (pgid, _) = crate::downloads::supervisor::group_and_start_ticks(pid)?;
        if pgid <= 0 {
            return None;
        }
        let leader_start =
            crate::downloads::supervisor::group_leader_start_ticks(pgid)?;
        Some((pgid, leader_start))
    }
}

/// True when `/proc/<pgid>/stat` reports group `pgid` and start time
/// `start_ticks` (field 22), i.e. the recorded process was not reused.
fn proc_matches_group(stat: &str, pgid: i32, start_ticks: u64) -> bool {
    let Some(close) = stat.rfind(')') else {
        return false;
    };
    let mut tokens = stat[close + 1..].split_whitespace();
    let _state = tokens.next();
    let _ppid = tokens.next();
    let Some(pgrp) = tokens.next().and_then(|token| token.parse::<i32>().ok()) else {
        return false;
    };
    let ticks = tokens
        .nth(16)
        .and_then(|token| token.parse::<u64>().ok());
    pgrp == pgid && ticks == Some(start_ticks)
}

/// What startup reconciliation found and did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RecoveryReport {
    /// Orphan process groups found alive and terminated.
    pub orphans_terminated: usize,
    /// Active rows moved to `RECOVERING`.
    pub recovered: Vec<String>,
    /// `RECOVERING` rows put back in the queue with an incremented attempt.
    pub requeued: Vec<String>,
    /// `RECOVERING` rows that ran out of attempts.
    pub failed: Vec<String>,
    /// `PAUSED` rows still live, left exactly as they were.
    pub paused: Vec<String>,
    /// `PAUSED` rows whose process was gone: `PAUSED -> QUEUED` via
    /// `resume_restart`, attempt unchanged.
    pub resumed_paused: Vec<String>,
    /// `QUEUED` rows left waiting.
    pub untouched_queued: usize,
}

/// Terminate a leftover group of `row` when one is provably alive.
/// Returns true when a group was found alive (and terminated).
fn terminate_leftover(row: &JobRow, probe: &dyn ProcessProbe) -> bool {
    if let (Some(pgid), Some(start_ticks)) = (row.pgid, row.child_start_ticks) {
        if probe.alive(pgid, start_ticks) {
            log::warn!(
                "recovery: engine group {pgid} of job {} survived the last run; terminating",
                row.id
            );
            probe.terminate_verified(pgid, start_ticks);
            return true;
        }
        return false;
    }
    // pgid was never persisted (crash between spawn and recording): a
    // foreign legendary on the same config is the leftover group.
    if row.pgid.is_none() {
        if let Some((pgid, start_ticks)) =
            probe.foreign_engine(Path::new(&row.config_dir))
        {
            log::warn!(
                "recovery: foreign engine group {pgid} uses the config of job {}; terminating",
                row.id
            );
            probe.terminate_verified(pgid, start_ticks);
            return true;
        }
    }
    false
}

/// Promote due `RECOVERING` rows: `QUEUED` with attempt + 1 while attempts
/// remain (the resume file is *not* consulted: legendary's resume is
/// per-file, so an early-killed job with no resume file still re-runs the
/// same argv safely), otherwise `FAILED` with `retry_exhausted`. Future-due
/// rows stay `RECOVERING`. Returns `(requeued, failed)` ids.
fn promote_due_recovering(db: &Db, now: i64) -> Result<(Vec<String>, Vec<String>)> {
    let mut requeued = Vec::new();
    let mut failed = Vec::new();
    for row in repo::list_jobs_in_state(db, "RECOVERING")? {
        if row.next_attempt_at.is_some_and(|due| due > now) {
            continue;
        }
        if row.attempt < MAX_ATTEMPTS {
            let attempt = row.attempt + 1;
            let payload = format!(
                "{{\"event\":\"recovery_resumed\",\"state\":\"QUEUED\",\"attempt\":{attempt}}}"
            );
            repo::update_job_state(
                db,
                &row.id,
                &StateUpdate {
                    state: "QUEUED",
                    attempt: Some(attempt),
                    next_attempt_at: Some(None),
                    event: "recovery_resumed",
                    payload: Some(&payload),
                    at: now,
                    ..StateUpdate::default()
                },
            )?;
            log::info!("recovery: job {} requeued (attempt {attempt})", row.id);
            requeued.push(row.id);
        } else {
            let payload =
                "{\"event\":\"retry_exhausted\",\"state\":\"FAILED\",\"class\":\"retry_exhausted\"}"
                    .to_string();
            let update = StateUpdate {
                state: "FAILED",
                finished_at: Some(now),
                error_class: Some(Some("retry_exhausted")),
                event: "retry_exhausted",
                payload: Some(&payload),
                at: now,
                ..StateUpdate::default()
            };
            let history = HistoryInsert {
                job_id: &row.id,
                finished_at: now,
                bytes_total: None,
                avg_bytes_per_s: None,
                peak_bytes_per_s: None,
                final_state: "FAILED",
                error_class: Some("retry_exhausted"),
            };
            mark_terminal(db, &update, &history)?;
            log::warn!("recovery: job {} failed (retry_exhausted)", row.id);
            failed.push(row.id);
        }
    }
    Ok((requeued, failed))
}

/// Reconcile every non-terminal row at startup (§5, §8).
///
/// - an active row whose recorded process group is alive with the same start
///   time is an orphan: the group is terminated, then the row moves to
///   `RECOVERING` via `startup_gap`; a row with no recorded pgid but a
///   foreign legendary on the same config gets that group terminated the
///   same way (start ticks re-verified immediately before signalling);
/// - a `PAUSED` row whose process is gone (no live pgid match) goes
///   `PAUSED -> QUEUED` via `resume_restart`, attempt unchanged, so the
///   queue driver re-runs the persisted argv; a still-live `PAUSED` row is
///   left untouched;
/// - a due row in `RECOVERING` goes back to `QUEUED` with `attempt + 1`
///   regardless of any resume file, bounded by [`MAX_ATTEMPTS`]; only the
///   attempt limit fails it (`retry_exhausted`);
/// - `QUEUED` rows simply keep waiting.
pub fn recover(db: &Db, probe: &dyn ProcessProbe) -> Result<RecoveryReport> {
    let mut report = RecoveryReport::default();

    for row in repo::list_non_terminal_jobs(db)? {
        match row.state.as_str() {
            "QUEUED" => report.untouched_queued += 1,
            "PAUSED" => {
                let live = row.pgid.is_some_and(|pgid| {
                    row.child_start_ticks
                        .is_some_and(|ticks| probe.alive(pgid, ticks))
                });
                if live {
                    report.paused.push(row.id);
                    continue;
                }
                // Process gone (or an unrecorded leftover group): clear any
                // foreign group first, then requeue via resume_restart.
                if terminate_leftover(&row, probe) {
                    report.orphans_terminated += 1;
                }
                let now = repo::now_ms();
                repo::update_job_state(
                    db,
                    &row.id,
                    &StateUpdate {
                        state: "QUEUED",
                        next_attempt_at: Some(None),
                        event: "resume_restart",
                        payload: Some(
                            r#"{"event":"resume_restart","state":"QUEUED"}"#,
                        ),
                        at: now,
                        ..StateUpdate::default()
                    },
                )?;
                log::info!(
                    "recovery: paused job {} has no live process; requeued via resume_restart",
                    row.id
                );
                report.resumed_paused.push(row.id);
            }
            "RECOVERING" => {
                if terminate_leftover(&row, probe) {
                    report.orphans_terminated += 1;
                }
            }
            _ => {
                if terminate_leftover(&row, probe) {
                    report.orphans_terminated += 1;
                }
                let now = repo::now_ms();
                let payload = format!(
                    "{{\"event\":\"startup_gap\",\"state\":\"RECOVERING\",\"from\":\"{}\"}}",
                    row.state
                );
                repo::update_job_state(
                    db,
                    &row.id,
                    &StateUpdate {
                        state: "RECOVERING",
                        event: "startup_gap",
                        payload: Some(&payload),
                        at: now,
                        ..StateUpdate::default()
                    },
                )?;
                report.recovered.push(row.id);
            }
        }
    }

    let (requeued, failed) = promote_due_recovering(db, repo::now_ms())?;
    report.requeued = requeued;
    report.failed = failed;

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence::migrations::migrate;
    use std::sync::Mutex;

    struct Fixture {
        _dir: tempfile::TempDir,
        db: Arc<Db>,
        config_dir: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let db = Arc::new(Db::open(dir.path().join("edm.sqlite3")).expect("open"));
            migrate(&db).expect("migrate");
            let config_dir = dir.path().join("legendary");
            std::fs::create_dir_all(config_dir.join("tmp")).expect("config dir");
            Self {
                _dir: dir,
                db,
                config_dir,
            }
        }

        fn queue(&self) -> Queue {
            Queue::new(Arc::clone(&self.db))
        }

        fn spec(&self, app: &str, priority: i64) -> EnqueueSpec {
            let mut spec = EnqueueSpec::new(
                app,
                "/usr/bin/legendary",
                &self.config_dir,
                vec![OsString::from("update"), OsString::from(app)],
            );
            spec.priority = priority;
            spec
        }

        fn add_resume_file(&self, app: &str) {
            std::fs::write(resume_path(&self.config_dir, app), b"{\"chunks\":[]}")
                .expect("resume file");
        }

        fn set_state(&self, id: &str, state: &str) {
            repo::update_job_state(
                &self.db,
                id,
                &StateUpdate {
                    state,
                    event: "test",
                    at: repo::now_ms(),
                    ..StateUpdate::default()
                },
            )
            .expect("state");
        }

        fn set_process(&self, id: &str, pgid: i32, ticks: u64) {
            repo::set_job_pgid(&self.db, id, pgid, ticks).expect("pgid");
        }
    }

    /// Records what recovery asked it to do; answers `alive` from a map.
    #[derive(Default)]
    struct FakeProbe {
        alive: bool,
        terminated: Mutex<Vec<i32>>,
        verified: Mutex<Vec<(i32, u64)>>,
        foreign: Option<(i32, u64)>,
    }

    impl ProcessProbe for FakeProbe {
        fn alive(&self, _pgid: i32, _start_ticks: u64) -> bool {
            self.alive
        }
        fn terminate(&self, pgid: i32) {
            self.terminated.lock().expect("lock").push(pgid);
        }
        fn terminate_verified(&self, pgid: i32, start_ticks: u64) {
            self.terminated.lock().expect("lock").push(pgid);
            self.verified
                .lock()
                .expect("lock")
                .push((pgid, start_ticks));
        }
        fn foreign_engine(&self, _config_dir: &Path) -> Option<(i32, u64)> {
            self.foreign
        }
    }

    #[test]
    fn next_serves_the_highest_priority_waiting_job() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let low = queue.enqueue(&fixture.spec("Low", 0)).expect("enqueue");
        let high = queue.enqueue(&fixture.spec("High", 7)).expect("enqueue");
        assert_eq!(
            queue.next().expect("next").expect("some").id,
            high,
            "priority wins over insertion order"
        );
        queue.remove(&high).expect("remove");
        assert_eq!(queue.next().expect("next").expect("some").id, low);
    }

    #[test]
    fn an_active_job_holds_the_only_slot() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let first = queue.enqueue(&fixture.spec("First", 0)).expect("enqueue");
        queue.enqueue(&fixture.spec("Second", 9)).expect("enqueue");
        queue.mark_started(&first).expect("start");
        assert!(
            queue.next().expect("next").is_none(),
            "a started job must leave no slot free"
        );
        // A terminal job frees the slot again.
        queue
            .mark_terminal(
                &first,
                JobState::Completed,
                &TerminalDetail {
                    event: "job_succeeded",
                    ..TerminalDetail::default()
                },
            )
            .expect("terminal");
        assert_eq!(
            queue.next().expect("next").expect("some").app_name,
            "Second"
        );
    }

    #[test]
    fn remove_cancels_a_queued_job_and_terminal_rows_leave_the_queue() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let id = queue.enqueue(&fixture.spec("Fortnite", 0)).expect("enqueue");
        queue.remove(&id).expect("remove");
        let row = queue.get(&id).expect("get").expect("present");
        assert_eq!(row.state, "CANCELLED");
        assert!(row.finished_at.is_some());
        assert!(queue.list().expect("list").is_empty());
        // Removing twice is an error: it is no longer QUEUED.
        assert!(queue.remove(&id).is_err());
    }

    #[test]
    fn reorder_and_prioritize_change_the_order() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let first = queue.enqueue(&fixture.spec("First", 0)).expect("enqueue");
        let second = queue.enqueue(&fixture.spec("Second", 1)).expect("enqueue");
        queue.reorder(&first, 5).expect("reorder");
        assert_eq!(queue.next().expect("next").expect("some").id, first);
        queue.prioritize(&second).expect("prioritize");
        assert_eq!(queue.next().expect("next").expect("some").id, second);
        let second_row = queue.get(&second).expect("get").expect("present");
        let first_row = queue.get(&first).expect("get").expect("present");
        assert!(second_row.priority > first_row.priority);
    }

    #[test]
    fn enqueue_is_refused_for_an_app_that_already_has_a_waiting_job() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let first = queue.enqueue(&fixture.spec("Fortnite", 0)).expect("first");
        let dup = queue.enqueue(&fixture.spec("Fortnite", 5)).expect_err("dedupe");
        assert!(
            dup.to_string().contains("already has a queued or running job"),
            "{dup}"
        );
        // A different app is fine, and the app frees up once terminal.
        queue.enqueue(&fixture.spec("Other", 0)).expect("other app");
        queue.remove(&first).expect("remove first");
        queue
            .enqueue(&fixture.spec("Fortnite", 0))
            .expect("app free after terminal");
    }

    #[test]
    fn reorder_all_assigns_the_order_atomically() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let a = queue.enqueue(&fixture.spec("A", 0)).expect("a");
        let b = queue.enqueue(&fixture.spec("B", 0)).expect("b");
        let c = queue.enqueue(&fixture.spec("C", 0)).expect("c");

        queue.reorder_all(&[c.clone(), a.clone(), b.clone()]).expect("reorder");
        let ids: Vec<String> = queue
            .list()
            .expect("list")
            .into_iter()
            .map(|row| row.id)
            .collect();
        assert_eq!(ids, vec![c.clone(), a.clone(), b.clone()]);
        assert_eq!(queue.next().expect("next").expect("some").id, c);

        // One unknown id aborts the whole reorder: nothing changes.
        let before: Vec<i64> = queue
            .list()
            .expect("list")
            .into_iter()
            .map(|row| row.priority)
            .collect();
        assert!(queue
            .reorder_all(&[b.clone(), "job-missing".to_string()])
            .is_err());
        let after: Vec<i64> = queue
            .list()
            .expect("list")
            .into_iter()
            .map(|row| row.priority)
            .collect();
        assert_eq!(before, after, "a failed reorder changes nothing");
    }

    #[test]
    fn queue_auto_start_setting_persists() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        assert!(queue.auto_start().expect("default on"));
        queue.set_auto_start(false).expect("disable");
        assert!(!fixture.queue().auto_start().expect("persisted off"));
        queue.set_auto_start(true).expect("enable");
        assert!(fixture.queue().auto_start().expect("persisted on"));
    }

    #[test]
    fn pause_and_resume_are_errors_before_a_job_starts() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let id = queue.enqueue(&fixture.spec("Fortnite", 0)).expect("enqueue");
        let pause = queue.pause(&id).expect_err("queued pause must fail");
        assert!(pause.to_string().contains("still QUEUED"), "{pause}");
        let resume = queue.resume(&id).expect_err("queued resume must fail");
        assert!(resume.to_string().contains("still QUEUED"), "{resume}");
        let row = queue.get(&id).expect("get").expect("present");
        assert_eq!(row.state, "QUEUED", "a refused pause changes nothing");
    }

    #[test]
    fn queue_pause_setting_persists() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        assert!(!queue.paused().expect("paused"));
        queue.set_paused(true).expect("pause");
        assert!(fixture.queue().paused().expect("paused"));
        queue.set_paused(false).expect("resume");
        assert!(!fixture.queue().paused().expect("paused"));
    }

    #[test]
    fn recovery_terminates_a_live_orphan_group_then_requeues() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let id = queue.enqueue(&fixture.spec("Fortnite", 0)).expect("enqueue");
        queue.mark_started(&id).expect("start");
        fixture.set_state(&id, "DOWNLOADING");
        fixture.set_process(&id, 4_242, 111);
        fixture.add_resume_file("Fortnite");

        let probe = FakeProbe {
            alive: true,
            ..FakeProbe::default()
        };
        let report = recover(&fixture.db, &probe).expect("recover");
        assert_eq!(report.orphans_terminated, 1);
        assert_eq!(
            probe.terminated.lock().expect("lock").as_slice(),
            &[4_242],
            "the orphan group was terminated"
        );
        assert_eq!(report.recovered, vec![id.clone()]);
        assert_eq!(report.requeued, vec![id.clone()]);
        let row = queue.get(&id).expect("get").expect("present");
        assert_eq!(row.state, "QUEUED");
        assert_eq!(row.attempt, 1);
    }

    #[test]
    fn recovery_requeues_a_preparing_row_without_any_resume_file() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let id = queue.enqueue(&fixture.spec("Fortnite", 0)).expect("enqueue");
        queue.mark_started(&id).expect("start");
        // State stays PREPARING and there is no resume file: killed early,
        // before legendary wrote one. Re-running the same argv is safe.
        assert!(!resume_path(&fixture.config_dir, "Fortnite").exists());

        let probe = FakeProbe::default();
        let report = recover(&fixture.db, &probe).expect("recover");
        assert_eq!(report.orphans_terminated, 0, "a dead pgid is not signalled");
        assert_eq!(report.recovered, vec![id.clone()]);
        assert_eq!(report.requeued, vec![id.clone()]);
        assert!(report.failed.is_empty());
        let row = queue.get(&id).expect("get").expect("present");
        assert_eq!(row.state, "QUEUED");
        assert_eq!(row.attempt, 1);
        assert_eq!(row.error_class, None);
    }

    #[test]
    fn recovery_terminates_a_foreign_group_when_pgid_was_never_recorded() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let id = queue.enqueue(&fixture.spec("Fortnite", 0)).expect("enqueue");
        queue.mark_started(&id).expect("start");
        // No pgid recorded (crash between spawn and recording).

        let probe = FakeProbe {
            foreign: Some((7_777, 123)),
            ..FakeProbe::default()
        };
        let report = recover(&fixture.db, &probe).expect("recover");
        assert_eq!(report.orphans_terminated, 1);
        assert_eq!(
            probe.verified.lock().expect("lock").as_slice(),
            &[(7_777, 123)],
            "the foreign group was terminated with verified start ticks"
        );
        assert_eq!(report.requeued, vec![id.clone()]);
        assert_eq!(queue.get(&id).expect("get").expect("present").state, "QUEUED");
    }

    #[test]
    fn recovery_stops_requeueing_at_the_attempt_limit() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let id = queue.enqueue(&fixture.spec("Fortnite", 0)).expect("enqueue");
        queue.mark_started(&id).expect("start");
        fixture.set_state(&id, "DOWNLOADING");
        fixture.set_process(&id, 4_244, 333);
        fixture.add_resume_file("Fortnite");
        repo::update_job_state(
            &fixture.db,
            &id,
            &StateUpdate {
                state: "RECOVERING",
                attempt: Some(MAX_ATTEMPTS),
                event: "transient_failed",
                at: repo::now_ms(),
                ..StateUpdate::default()
            },
        )
        .expect("exhausted attempts");

        let report = recover(&fixture.db, &FakeProbe::default()).expect("recover");
        assert!(report.requeued.is_empty());
        assert_eq!(report.failed, vec![id.clone()]);
        let row = queue.get(&id).expect("get").expect("present");
        assert_eq!(row.state, "FAILED");
        assert_eq!(row.error_class.as_deref(), Some("retry_exhausted"));
    }

    #[test]
    fn recovery_requeues_a_paused_row_whose_process_is_gone() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let paused = queue.enqueue(&fixture.spec("Paused", 0)).expect("enqueue");
        queue.mark_started(&paused).expect("start");
        fixture.set_state(&paused, "PAUSING");
        fixture.set_state(&paused, "PAUSED");
        let queued = queue.enqueue(&fixture.spec("Waiting", 0)).expect("enqueue");

        let report = recover(&fixture.db, &FakeProbe::default()).expect("recover");
        assert_eq!(report.resumed_paused, vec![paused.clone()]);
        assert!(report.paused.is_empty());
        assert_eq!(report.untouched_queued, 1);
        assert!(report.recovered.is_empty());
        let row = queue.get(&paused).expect("get").expect("present");
        assert_eq!(row.state, "QUEUED", "resume_restart re-runs the argv");
        assert_eq!(row.attempt, 0, "resume_restart leaves the attempt unchanged");
        assert_eq!(
            queue.get(&queued).expect("get").expect("present").state,
            "QUEUED"
        );
    }

    #[test]
    fn recovery_leaves_a_still_live_paused_row_paused() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let paused = queue.enqueue(&fixture.spec("Paused", 0)).expect("enqueue");
        queue.mark_started(&paused).expect("start");
        fixture.set_state(&paused, "PAUSED");
        fixture.set_process(&paused, 5_555, 999);

        let probe = FakeProbe {
            alive: true,
            ..FakeProbe::default()
        };
        let report = recover(&fixture.db, &probe).expect("recover");
        assert_eq!(report.paused, vec![paused.clone()]);
        assert!(report.resumed_paused.is_empty());
        assert_eq!(report.orphans_terminated, 0, "a live paused group is not killed");
        assert_eq!(
            queue.get(&paused).expect("get").expect("present").state,
            "PAUSED"
        );
    }

    #[test]
    fn queue_remove_also_cancels_a_paused_row() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let id = queue.enqueue(&fixture.spec("Fortnite", 0)).expect("enqueue");
        queue.mark_started(&id).expect("start");
        fixture.set_state(&id, "PAUSED");
        queue.remove(&id).expect("remove a paused row");
        let row = queue.get(&id).expect("get").expect("present");
        assert_eq!(row.state, "CANCELLED");
        assert!(row.finished_at.is_some());
    }

    #[test]
    fn next_respects_next_attempt_at_and_promotion_requeues_when_due() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let early = queue.enqueue(&fixture.spec("Early", 0)).expect("enqueue");
        let later = queue.enqueue(&fixture.spec("Later", 9)).expect("enqueue");
        let now = repo::now_ms();
        repo::update_job_state(
            &fixture.db,
            &later,
            &StateUpdate {
                state: "QUEUED",
                next_attempt_at: Some(Some(now + 60_000)),
                event: "test",
                payload: Some(r#"{"event":"test"}"#),
                at: now,
                ..StateUpdate::default()
            },
        )
        .expect("schedule later");
        assert_eq!(
            queue.next().expect("next").expect("some").id,
            early,
            "a not-yet-due row is never served, whatever its priority"
        );

        // A due RECOVERING row promotes with attempt + 1; a future one waits.
        let recovering = queue.enqueue(&fixture.spec("Retry", 0)).expect("enqueue");
        repo::update_job_state(
            &fixture.db,
            &recovering,
            &StateUpdate {
                state: "RECOVERING",
                next_attempt_at: Some(Some(now + 60_000)),
                event: "transient_failed",
                at: now,
                ..StateUpdate::default()
            },
        )
        .expect("recovering future");
        assert!(
            queue.promote_due_recovering().expect("promote").is_empty(),
            "future-due RECOVERING rows stay put"
        );
        repo::update_job_state(
            &fixture.db,
            &recovering,
            &StateUpdate {
                state: "RECOVERING",
                next_attempt_at: Some(Some(now - 1_000)),
                event: "test",
                at: now,
                ..StateUpdate::default()
            },
        )
        .expect("recovering due");
        assert_eq!(
            queue.promote_due_recovering().expect("promote"),
            vec![recovering.clone()]
        );
        let row = queue.get(&recovering).expect("get").expect("present");
        assert_eq!(row.state, "QUEUED");
        assert_eq!(row.attempt, 1);
        assert_eq!(row.next_attempt_at, None, "promotion clears the schedule");
    }

    #[test]
    fn enqueue_refuses_a_second_job_for_the_same_app() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let first = queue.enqueue(&fixture.spec("Fortnite", 0)).expect("enqueue");
        let dup = queue.enqueue(&fixture.spec("Fortnite", 5)).expect_err("dup refused");
        assert!(
            dup.to_string().contains("already has a queued or running job"),
            "{dup}"
        );
        // Case does not matter; a different app is fine.
        assert!(queue.enqueue(&fixture.spec("fortnite", 0)).is_err());
        queue.enqueue(&fixture.spec("Other", 0)).expect("other app");
        // Once the first job is terminal the app can be enqueued again.
        queue.remove(&first).expect("remove");
        queue.enqueue(&fixture.spec("Fortnite", 0)).expect("again after removal");
    }

    #[test]
    fn reorder_all_applies_the_list_order_and_rolls_back_on_a_bad_id() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        let a = queue.enqueue(&fixture.spec("A", 0)).expect("a");
        let b = queue.enqueue(&fixture.spec("B", 0)).expect("b");
        let c = queue.enqueue(&fixture.spec("C", 0)).expect("c");

        queue.reorder_all(&[c.clone(), a.clone(), b.clone()]).expect("reorder");
        let order: Vec<String> = queue
            .list()
            .expect("list")
            .into_iter()
            .map(|row| row.id)
            .collect();
        assert_eq!(order, vec![c.clone(), a.clone(), b.clone()]);
        assert_eq!(queue.next().expect("next").expect("some").id, c);

        // A missing id must change nothing (atomicity).
        let before: Vec<i64> = queue
            .list()
            .expect("list")
            .into_iter()
            .map(|row| row.priority)
            .collect();
        assert!(queue.reorder_all(&[b.clone(), "job-missing".to_string()]).is_err());
        let after: Vec<i64> = queue
            .list()
            .expect("list")
            .into_iter()
            .map(|row| row.priority)
            .collect();
        assert_eq!(before, after, "failed reorder left priorities untouched");
        // Non-QUEUED ids are refused too.
        queue.remove(&b).expect("remove b");
        assert!(queue.reorder_all(&[b.clone(), a.clone()]).is_err());
    }

    #[test]
    fn queue_auto_start_setting_persists_and_defaults_on() {
        let fixture = Fixture::new();
        let queue = fixture.queue();
        assert!(queue.auto_start().expect("default on"));
        queue.set_auto_start(false).expect("disable");
        assert!(!fixture.queue().auto_start().expect("still off"));
        queue.set_auto_start(true).expect("enable");
        assert!(fixture.queue().auto_start().expect("on again"));
    }

    #[test]
    fn proc_stat_matching_guards_against_pid_reuse() {
        // Fields: pid (comm) state ppid pgrp session ... starttime (22nd).
        let stat = "4242 (legendary) S 1 4242 4242 0 -1 4194560 0 0 0 0 0 0 0 0 20 0 1 0 987654 0";
        assert!(proc_matches_group(stat, 4_242, 987_654));
        assert!(!proc_matches_group(stat, 4_242, 111_111), "reused pid");
        assert!(!proc_matches_group(stat, 9_999, 987_654), "other group");
    }
}
