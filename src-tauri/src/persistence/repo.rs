//! Typed repository functions over the v1 schema. No ORM: every query is
//! written out, so the SQL and the type mapping stay in one place each.
//!
//! Two invariants are owned here:
//! - a job's state and the event that explains it are written in one
//!   transaction (`update_job_state`), so `job_events` can never disagree
//!   with `jobs`;
//! - the database, not the caller, is the last line of defence for the single
//!   active job and for the `state` domain (CHECK constraint).

use std::ffi::OsString;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, OptionalExtension, Row, Transaction};

use crate::persistence::db::{Db, PersistenceError, Result, ACTIVE_STATES_SQL, TERMINAL_STATES_SQL};

/// Columns of `jobs`, in the order [`JobRow`] reads them.
const JOB_COLUMNS: &str = "id, app_name, display_name, operation, state, state_before_pause, \
     attempt, priority, engine_path, config_dir, install_dir, argv_json, pgid, \
     child_start_ticks, limit_bytes_per_s, created_at, started_at, finished_at, \
     exit_code, exit_signal, error_class, interrupt_reason, next_attempt_at, not_before";

/// Wall clock in Unix milliseconds, the only timestamp format in the schema.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

/// A job to create. The queue always creates it in `QUEUED`.
#[derive(Debug, Clone)]
pub struct NewJob {
    pub id: String,
    pub app_name: String,
    pub display_name: Option<String>,
    /// `install | update | verify | repair`, as the engine subcommand.
    pub operation: String,
    pub priority: i64,
    pub engine_path: String,
    pub config_dir: String,
    pub install_dir: Option<String>,
    pub argv_json: String,
    pub limit_bytes_per_s: Option<u64>,
    /// Earliest claim time (Unix ms); `None` = due now (FR-07).
    pub not_before: Option<i64>,
    pub created_at: i64,
}

/// One row of `jobs`, decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRow {
    pub id: String,
    pub app_name: String,
    pub display_name: Option<String>,
    pub operation: String,
    pub state: String,
    pub state_before_pause: Option<String>,
    pub attempt: i64,
    pub priority: i64,
    pub engine_path: String,
    pub config_dir: String,
    pub install_dir: Option<String>,
    pub argv_json: String,
    pub pgid: Option<i32>,
    pub child_start_ticks: Option<u64>,
    pub limit_bytes_per_s: Option<u64>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub exit_code: Option<i32>,
    pub exit_signal: Option<i32>,
    pub error_class: Option<String>,
    pub interrupt_reason: Option<String>,
    /// Unix ms when a `RECOVERING` row is due to be re-queued; `None` = due.
    pub next_attempt_at: Option<i64>,
    /// Unix ms before which a `QUEUED` row must not be claimed (FR-07);
    /// `None` = no gate.
    pub not_before: Option<i64>,
}

impl JobRow {
    /// The exact argv that was executed, as strings (it goes back into a
    /// spawn as an array, never through a shell).
    pub fn argv(&self) -> Vec<OsString> {
        serde_json::from_str::<Vec<String>>(&self.argv_json)
            .unwrap_or_default()
            .into_iter()
            .map(OsString::from)
            .collect()
    }

    /// True for `COMPLETED`, `FAILED`, `CANCELLED`.
    pub fn is_terminal(&self) -> bool {
        matches!(self.state.as_str(), "COMPLETED" | "FAILED" | "CANCELLED")
    }

    /// True when the row owns the single execution slot.
    pub fn is_active(&self) -> bool {
        jobs::ACTIVE_STATES
            .iter()
            .any(|state| state.eq_ignore_ascii_case(&self.state))
    }
}

/// Named predicates shared with the queue and migration tests.
pub mod jobs {
    /// Slot-owning states, mirrored from [`crate::persistence::db::ACTIVE_STATES_SQL`].
    pub const ACTIVE_STATES: &[&str] = &[
        "PREPARING",
        "ANALYZING",
        "DOWNLOADING",
        "PATCHING",
        "VERIFYING",
        "PAUSING",
        "PAUSED",
    ];
}

/// One state change plus the event that explains it.
#[derive(Debug, Clone, Default)]
pub struct StateUpdate<'a> {
    pub state: &'a str,
    pub state_before_pause: Option<&'a str>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub attempt: Option<i64>,
    /// Tri-state like `next_attempt_at`: `Some(None)` clears the column.
    pub exit_code: Option<Option<i32>>,
    pub exit_signal: Option<Option<i32>>,
    pub error_class: Option<Option<&'a str>>,
    pub interrupt_reason: Option<&'a str>,
    /// Tri-state: `None` keeps the column, `Some(None)` clears it to NULL,
    /// `Some(Some(at))` sets it.
    pub next_attempt_at: Option<Option<i64>>,
    /// Event name, e.g. `job_started`.
    pub event: &'a str,
    /// JSON payload for `job_events`, secrets redacted by the caller.
    pub payload: Option<&'a str>,
    pub at: i64,
}

/// Insert a queued job and its `job_enqueued` event in one transaction.
pub fn insert_job(db: &Db, job: &NewJob) -> Result<()> {
    let mut conn = db.conn();
    let transaction = conn.transaction()?;
    transaction.execute(
        "INSERT INTO jobs (id, app_name, display_name, operation, state, attempt, priority,
                           engine_path, config_dir, install_dir, argv_json, limit_bytes_per_s,
                           created_at, not_before)
         VALUES (?1, ?2, ?3, ?4, 'QUEUED', 0, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            &job.id,
            &job.app_name,
            &job.display_name,
            &job.operation,
            job.priority,
            &job.engine_path,
            &job.config_dir,
            &job.install_dir,
            &job.argv_json,
            job.limit_bytes_per_s.map(|value| value as i64),
            job.created_at,
            job.not_before,
        ],
    )?;
    insert_event(&transaction, &job.id, job.created_at, "transition", Some("{\"event\":\"job_enqueued\",\"state\":\"QUEUED\"}"))?;
    transaction.commit()?;
    Ok(())
}

fn insert_event(
    transaction: &Transaction<'_>,
    job_id: &str,
    at: i64,
    kind: &str,
    payload: Option<&str>,
) -> Result<()> {
    transaction.execute(
        "INSERT INTO job_events (job_id, at, kind, payload) VALUES (?1, ?2, ?3, ?4)",
        params![job_id, at, kind, payload],
    )?;
    Ok(())
}

/// Write a job's new state **and** its event in one transaction.
///
/// Optional columns are only overwritten when a value is given; clearing a
/// column back to NULL is not part of the lifecycle (a job's `started_at`,
/// `error_class` and `interrupt_reason` are write-once in practice).
pub fn update_job_state(db: &Db, job_id: &str, update: &StateUpdate<'_>) -> Result<()> {
    let mut conn = db.conn();
    let transaction = conn.transaction()?;
    update_job_state_in(&transaction, job_id, update)?;
    transaction.commit()?;
    Ok(())
}

/// Same as [`update_job_state`], for callers that already hold a transaction.
pub fn update_job_state_in(
    transaction: &Transaction<'_>,
    job_id: &str,
    update: &StateUpdate<'_>,
) -> Result<()> {
    let changed = transaction.execute(
        "UPDATE jobs SET
             state = ?1,
             state_before_pause = COALESCE(?2, state_before_pause),
             started_at = COALESCE(?3, started_at),
             finished_at = COALESCE(?4, finished_at),
             attempt = COALESCE(?5, attempt),
             exit_code = CASE WHEN ?6 THEN ?7 ELSE exit_code END,
             exit_signal = CASE WHEN ?8 THEN ?9 ELSE exit_signal END,
             error_class = CASE WHEN ?10 THEN ?11 ELSE error_class END,
             interrupt_reason = COALESCE(?12, interrupt_reason),
             next_attempt_at = CASE WHEN ?13 THEN ?14 ELSE next_attempt_at END
         WHERE id = ?15",
        params![
            update.state,
            update.state_before_pause,
            update.started_at,
            update.finished_at,
            update.attempt,
            update.exit_code.is_some() as i32,
            update.exit_code.flatten(),
            update.exit_signal.is_some() as i32,
            update.exit_signal.flatten(),
            update.error_class.is_some() as i32,
            update.error_class.flatten(),
            update.interrupt_reason,
            update.next_attempt_at.is_some() as i32,
            update.next_attempt_at.flatten(),
            job_id,
        ],
    )?;
    if changed == 0 {
        return Err(PersistenceError::JobNotFound(job_id.to_string()));
    }
    insert_event(transaction, job_id, update.at, "transition", update.payload)?;
    Ok(())
}

/// Record the process group and its start time (pid-reuse guard, §3).
pub fn set_job_pgid(db: &Db, job_id: &str, pgid: i32, start_ticks: u64) -> Result<()> {
    let changed = db.conn().execute(
        "UPDATE jobs SET pgid = ?1, child_start_ticks = ?2 WHERE id = ?3",
        params![pgid, start_ticks as i64, job_id],
    )?;
    if changed == 0 {
        return Err(PersistenceError::JobNotFound(job_id.to_string()));
    }
    Ok(())
}

/// Record why a job was left non-terminal (`app_quit`), without a transition.
pub fn set_interrupt_reason(db: &Db, job_id: &str, reason: &str) -> Result<()> {
    db.conn().execute(
        "UPDATE jobs SET interrupt_reason = ?1 WHERE id = ?2",
        params![reason, job_id],
    )?;
    Ok(())
}

/// Every job that can still move, newest last.
pub fn list_non_terminal_jobs(db: &Db) -> Result<Vec<JobRow>> {
    query_jobs(
        db,
        &format!(
            "SELECT {JOB_COLUMNS} FROM jobs WHERE state NOT IN {TERMINAL_STATES_SQL} \
             ORDER BY created_at ASC, id ASC"
        ),
        [],
    )
}

/// The queue as the UI sees it: waiting, active and paused rows, in the order
/// the queue would serve them.
pub fn list_queue(db: &Db) -> Result<Vec<JobRow>> {
    query_jobs(
        db,
        &format!(
            "SELECT {JOB_COLUMNS} FROM jobs WHERE state NOT IN {TERMINAL_STATES_SQL} \
             ORDER BY priority DESC, created_at ASC, id ASC"
        ),
        [],
    )
}

/// Rows in exactly one state.
pub fn list_jobs_in_state(db: &Db, state: &str) -> Result<Vec<JobRow>> {
    query_jobs(
        db,
        &format!("SELECT {JOB_COLUMNS} FROM jobs WHERE state = ?1 ORDER BY created_at ASC, id ASC"),
        [state],
    )
}

/// One row by id.
pub fn get_job(db: &Db, job_id: &str) -> Result<Option<JobRow>> {
    let conn = db.conn();
    let mut statement = conn.prepare(&format!("SELECT {JOB_COLUMNS} FROM jobs WHERE id = ?1"))?;
    let row = statement
        .query_row([job_id], job_from_row)
        .optional()?;
    Ok(row)
}

/// Is any job holding the single execution slot?
pub fn has_active_job(db: &Db) -> Result<bool> {
    let count: i64 = db.conn().query_row(
        &format!("SELECT COUNT(*) FROM jobs WHERE state IN {ACTIVE_STATES_SQL}"),
        [],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// Change the priority of one row.
pub fn set_priority(db: &Db, job_id: &str, priority: i64) -> Result<usize> {
    Ok(db.conn().execute(
        "UPDATE jobs SET priority = ?1 WHERE id = ?2",
        params![priority, job_id],
    )?)
}

/// Highest priority currently in the table, for "bump above all".
pub fn max_priority(db: &Db) -> Result<i64> {
    let value: Option<i64> = db
        .conn()
        .query_row(
            &format!(
                "SELECT MAX(priority) FROM jobs WHERE state NOT IN {TERMINAL_STATES_SQL}"
            ),
            [],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    Ok(value.unwrap_or(0))
}

fn query_jobs<P: rusqlite::Params>(db: &Db, sql: &str, params: P) -> Result<Vec<JobRow>> {
    let conn = db.conn();
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map(params, job_from_row)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn job_from_row(row: &Row<'_>) -> rusqlite::Result<JobRow> {
    Ok(JobRow {
        id: row.get(0)?,
        app_name: row.get(1)?,
        display_name: row.get(2)?,
        operation: row.get(3)?,
        state: row.get(4)?,
        state_before_pause: row.get(5)?,
        attempt: row.get(6)?,
        priority: row.get(7)?,
        engine_path: row.get(8)?,
        config_dir: row.get(9)?,
        install_dir: row.get(10)?,
        argv_json: row.get(11)?,
        pgid: row.get(12)?,
        child_start_ticks: row.get::<_, Option<i64>>(13)?.map(|ticks| ticks as u64),
        limit_bytes_per_s: row.get::<_, Option<i64>>(14)?.map(|limit| limit as u64),
        created_at: row.get(15)?,
        started_at: row.get(16)?,
        finished_at: row.get(17)?,
        exit_code: row.get(18)?,
        exit_signal: row.get(19)?,
        error_class: row.get(20)?,
        interrupt_reason: row.get(21)?,
        next_attempt_at: row.get(22)?,
        not_before: row.get(23)?,
    })
}

/// One denormalised history row, written when a job becomes terminal.
#[derive(Debug, Clone)]
pub struct HistoryInsert<'a> {
    pub job_id: &'a str,
    pub finished_at: i64,
    pub bytes_total: Option<u64>,
    pub avg_bytes_per_s: Option<u64>,
    pub peak_bytes_per_s: Option<u64>,
    pub final_state: &'a str,
    pub error_class: Option<&'a str>,
}

/// Copy the job's identity fields into `history`, so the row survives pruning.
pub fn insert_history(db: &Db, history: &HistoryInsert<'_>) -> Result<()> {
    let mut conn = db.conn();
    let transaction = conn.transaction()?;
    insert_history_in(&transaction, history)?;
    transaction.commit()?;
    Ok(())
}

/// Same as [`insert_history`], inside an existing transaction.
pub fn insert_history_in(transaction: &Transaction<'_>, history: &HistoryInsert<'_>) -> Result<()> {
    let changed = transaction.execute(
        "INSERT INTO history (job_id, app_name, operation, started_at, finished_at,
                              bytes_total, avg_bytes_per_s, peak_bytes_per_s,
                              final_state, error_class)
         SELECT id, app_name, operation, COALESCE(started_at, created_at), ?2, ?3, ?4, ?5, ?6, ?7
           FROM jobs WHERE id = ?1
         ON CONFLICT(job_id) DO UPDATE SET
             finished_at = excluded.finished_at,
             bytes_total = excluded.bytes_total,
             avg_bytes_per_s = excluded.avg_bytes_per_s,
             peak_bytes_per_s = excluded.peak_bytes_per_s,
             final_state = excluded.final_state,
             error_class = excluded.error_class",
        params![
            history.job_id,
            history.finished_at,
            history.bytes_total.map(|value| value as i64),
            history.avg_bytes_per_s.map(|value| value as i64),
            history.peak_bytes_per_s.map(|value| value as i64),
            history.final_state,
            history.error_class,
        ],
    )?;
    if changed == 0 {
        return Err(PersistenceError::JobNotFound(history.job_id.to_string()));
    }
    Ok(())
}

/// Remove one history row; `true` when it existed.
pub fn delete_history(db: &Db, job_id: &str) -> Result<bool> {
    let removed = db
        .conn()
        .execute("DELETE FROM history WHERE job_id = ?1", [job_id])?;
    Ok(removed > 0)
}

/// One row of `history`, decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRecord {
    pub job_id: String,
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

/// Every history row, newest first (FR-08).
pub fn list_history(db: &Db) -> Result<Vec<HistoryRecord>> {
    let conn = db.conn();
    let mut statement = conn.prepare(
        "SELECT job_id, app_name, operation, started_at, finished_at, bytes_total, \
         avg_bytes_per_s, peak_bytes_per_s, final_state, error_class \
         FROM history ORDER BY COALESCE(finished_at, started_at) DESC, started_at DESC, job_id ASC",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(HistoryRecord {
            job_id: row.get(0)?,
            app_name: row.get(1)?,
            operation: row.get(2)?,
            started_at: row.get(3)?,
            finished_at: row.get(4)?,
            bytes_total: row.get::<_, Option<i64>>(5)?.map(|value| value as u64),
            avg_bytes_per_s: row.get::<_, Option<i64>>(6)?.map(|value| value as u64),
            peak_bytes_per_s: row.get::<_, Option<i64>>(7)?.map(|value| value as u64),
            final_state: row.get(8)?,
            error_class: row.get(9)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Remove every history row; returns how many were removed.
pub fn clear_history(db: &Db) -> Result<usize> {
    Ok(db.conn().execute("DELETE FROM history", [])?)
}

/// Does `app_name` already have a `QUEUED` or active (slot-holding) job?
pub fn has_queued_or_active_job_for_app(db: &Db, app_name: &str) -> Result<bool> {
    let count: i64 = db.conn().query_row(
        &format!(
            "SELECT COUNT(*) FROM jobs WHERE lower(app_name) = lower(?1) \
             AND (state = 'QUEUED' OR state IN {ACTIVE_STATES_SQL})"
        ),
        [app_name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// Assign queue priorities in one transaction so the queue order is exactly
/// `ids` (first runs next: higher priority is served first). Every id must
/// name a `QUEUED` job and appear once; any violation aborts the whole
/// reorder with no change (FR-03).
pub fn reorder_queue(db: &Db, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut conn = db.conn();
    let transaction = conn.transaction()?;
    for id in ids {
        let state: Option<String> = transaction
            .query_row("SELECT state FROM jobs WHERE id = ?1", [id], |row| row.get(0))
            .optional()?;
        match state {
            Some(state) if state == "QUEUED" => {}
            Some(state) => {
                return Err(PersistenceError::Other(format!(
                    "job {id} is {state}: only QUEUED jobs can be reordered"
                )));
            }
            None => return Err(PersistenceError::JobNotFound(id.clone())),
        }
    }
    let max_priority: i64 = transaction.query_row(
        "SELECT COALESCE(MAX(priority), 0) FROM jobs WHERE state = 'QUEUED'",
        [],
        |row| row.get(0),
    )?;
    let count = ids.len() as i64;
    for (index, id) in ids.iter().enumerate() {
        transaction.execute(
            "UPDATE jobs SET priority = ?1 WHERE id = ?2",
            params![max_priority + (count - index as i64), id],
        )?;
    }
    transaction.commit()?;
    Ok(())
}

/// Does `app_name` already own a non-terminal (queued or active) job?
pub fn has_non_terminal_for_app(db: &Db, app_name: &str) -> Result<bool> {
    let count: i64 = db.conn().query_row(
        &format!(
            "SELECT COUNT(*) FROM jobs WHERE app_name = ?1 COLLATE NOCASE \
             AND state NOT IN {TERMINAL_STATES_SQL}"
        ),
        [app_name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// Assign priorities to `ids` in one transaction, so the list order is the
/// run order (first id runs next: higher priority is served first).
///
/// Every id must name a `QUEUED` job and appear once; any violation rolls
/// the whole transaction back, leaving every priority untouched.
pub fn reorder_priorities(db: &Db, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut seen = std::collections::HashSet::new();
    for id in ids {
        if !seen.insert(id.as_str()) {
            return Err(PersistenceError::Other(format!(
                "job {id} appears more than once in the new queue order"
            )));
        }
    }
    let mut conn = db.conn();
    let transaction = conn.transaction()?;
    for id in ids {
        let state: Option<String> = transaction
            .query_row("SELECT state FROM jobs WHERE id = ?1", [id], |row| row.get(0))
            .optional()?;
        match state.as_deref() {
            None => return Err(PersistenceError::JobNotFound(id.clone())),
            Some("QUEUED") => {}
            Some(other) => {
                return Err(PersistenceError::Other(format!(
                    "job {id} is {other}: only QUEUED jobs can be reordered"
                )))
            }
        }
    }
    let base: i64 = transaction.query_row(
        &format!("SELECT COALESCE(MAX(priority), 0) FROM jobs WHERE state NOT IN {TERMINAL_STATES_SQL}"),
        [],
        |row| row.get::<_, Option<i64>>(0),
    )?.unwrap_or(0);
    let count = ids.len() as i64;
    for (index, id) in ids.iter().enumerate() {
        let priority = base + (count - index as i64);
        transaction.execute(
            "UPDATE jobs SET priority = ?1 WHERE id = ?2",
            params![priority, id],
        )?;
    }
    transaction.commit()?;
    Ok(())
}

/// Read a setting's JSON text.
pub fn get_setting(db: &Db, key: &str) -> Result<Option<String>> {
    let conn = db.conn();
    let mut statement = conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
    let value = statement
        .query_row([key], |row| row.get::<_, String>(0))
        .optional()?;
    Ok(value)
}

/// Write a setting's JSON text, replacing any previous value.
pub fn set_setting(db: &Db, key: &str, value: &str) -> Result<()> {
    db.conn().execute(
        "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        params![key, value, now_ms()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persistence::migrations::migrate;

    fn temp_db() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Db::open(dir.path().join("edm.sqlite3")).expect("open");
        migrate(&db).expect("migrate");
        (dir, db)
    }

    fn new_job(id: &str, state_priority: i64) -> NewJob {
        NewJob {
            id: id.to_string(),
            app_name: "Fortnite".to_string(),
            display_name: Some("Fortnite".to_string()),
            operation: "update".to_string(),
            priority: state_priority,
            engine_path: "/usr/bin/legendary".to_string(),
            config_dir: "/tmp/legendary".to_string(),
            install_dir: None,
            argv_json: r#"["update","Fortnite","-y"]"#.to_string(),
            limit_bytes_per_s: Some(5_000_000),
            not_before: None,
            created_at: now_ms(),
        }
    }

    fn set_state(db: &Db, id: &str, state: &str) {
        let update = StateUpdate {
            state,
            event: "test",
            at: now_ms(),
            ..StateUpdate::default()
        };
        update_job_state(db, id, &update).expect("state update");
    }

    fn event_count(db: &Db, job_id: &str) -> i64 {
        db.conn()
            .query_row(
                "SELECT COUNT(*) FROM job_events WHERE job_id = ?1",
                [job_id],
                |row| row.get(0),
            )
            .expect("count events")
    }

    #[test]
    fn insert_job_writes_the_row_and_the_enqueued_event() {
        let (_dir, db) = temp_db();
        insert_job(&db, &new_job("job-1", 0)).expect("insert");
        let row = get_job(&db, "job-1").expect("get").expect("present");
        assert_eq!(row.state, "QUEUED");
        assert_eq!(row.attempt, 0);
        assert_eq!(row.limit_bytes_per_s, Some(5_000_000));
        assert_eq!(row.argv(), vec![
            OsString::from("update"),
            OsString::from("Fortnite"),
            OsString::from("-y")
        ]);
        assert_eq!(event_count(&db, "job-1"), 1);
        let kind: String = db
            .conn()
            .query_row(
                "SELECT kind FROM job_events WHERE job_id = ?1",
                ["job-1"],
                |row| row.get(0),
            )
            .expect("event kind");
        assert_eq!(kind, "transition");
    }

    #[test]
    fn state_check_constraint_rejects_an_unknown_state() {
        let (_dir, db) = temp_db();
        insert_job(&db, &new_job("job-1", 0)).expect("insert");
        let error = db.conn().execute(
            "UPDATE jobs SET state = 'BOGUS' WHERE id = 'job-1'",
            [],
        );
        assert!(error.is_err(), "the CHECK must reject a bad state");
        let row = get_job(&db, "job-1").expect("get").expect("present");
        assert_eq!(row.state, "QUEUED", "the rejected write changed nothing");
    }

    #[test]
    fn the_partial_index_rejects_a_second_active_job_but_not_a_second_queued_one() {
        let (_dir, db) = temp_db();
        insert_job(&db, &new_job("job-1", 0)).expect("insert");
        insert_job(&db, &new_job("job-2", 0)).expect("two QUEUED jobs coexist");
        set_state(&db, "job-1", "DOWNLOADING");
        assert!(
            update_job_state(
                &db,
                "job-2",
                &StateUpdate {
                    state: "PREPARING",
                    event: "job_started",
                    at: now_ms(),
                    ..StateUpdate::default()
                }
            )
            .is_err(),
            "a second active job must be refused by the database"
        );
        let row = get_job(&db, "job-2").expect("get").expect("present");
        assert_eq!(row.state, "QUEUED");
        assert!(has_active_job(&db).expect("query"));
    }

    #[test]
    fn state_and_event_are_written_in_one_transaction() {
        let (_dir, db) = temp_db();
        insert_job(&db, &new_job("job-1", 0)).expect("insert");
        update_job_state(
            &db,
            "job-1",
            &StateUpdate {
                state: "PREPARING",
                started_at: Some(42),
                event: "job_started",
                payload: Some(r#"{"event":"job_started"}"#),
                at: 42,
                ..StateUpdate::default()
            },
        )
        .expect("update");
        let row = get_job(&db, "job-1").expect("get").expect("present");
        assert_eq!(row.state, "PREPARING");
        assert_eq!(row.started_at, Some(42));
        assert_eq!(event_count(&db, "job-1"), 2, "enqueued + started");

        // The event insert and the update share a transaction: an update that
        // matches no row must not leave an event behind.
        let error = update_job_state(
            &db,
            "job-missing",
            &StateUpdate {
                state: "DOWNLOADING",
                event: "download_started",
                at: 43,
                ..StateUpdate::default()
            },
        );
        assert!(matches!(error, Err(PersistenceError::JobNotFound(_))));
        let total: i64 = db
            .conn()
            .query_row("SELECT COUNT(*) FROM job_events", [], |row| row.get(0))
            .expect("count");
        assert_eq!(total, 2, "the rolled-back event was not written");
    }

    #[test]
    fn queue_listing_orders_by_priority_then_created_at() {
        let (_dir, db) = temp_db();
        let mut low = new_job("job-low", 0);
        low.created_at = 1_000;
        let mut high = new_job("job-high", 5);
        high.created_at = 2_000;
        let mut same = new_job("job-same", 5);
        same.created_at = 1_500;
        insert_job(&db, &low).expect("insert");
        insert_job(&db, &high).expect("insert");
        insert_job(&db, &same).expect("insert");

        let ids: Vec<String> = list_queue(&db)
            .expect("queue")
            .into_iter()
            .map(|row| row.id)
            .collect();
        assert_eq!(ids, vec!["job-same", "job-high", "job-low"]);
        assert_eq!(max_priority(&db).expect("max"), 5);

        set_priority(&db, "job-low", 9).expect("reorder");
        let ids: Vec<String> = list_queue(&db)
            .expect("queue")
            .into_iter()
            .map(|row| row.id)
            .collect();
        assert_eq!(ids, vec!["job-low", "job-same", "job-high"]);
    }

    #[test]
    fn terminal_jobs_leave_the_queue_and_history_survives_them() {
        let (_dir, db) = temp_db();
        let job = new_job("job-1", 0);
        let created_at = job.created_at;
        insert_job(&db, &job).expect("insert");
        update_job_state(
            &db,
            "job-1",
            &StateUpdate {
                state: "COMPLETED",
                finished_at: Some(99),
                event: "job_succeeded",
                at: 99,
                ..StateUpdate::default()
            },
        )
        .expect("complete");
        assert!(list_queue(&db).expect("queue").is_empty());
        assert!(list_non_terminal_jobs(&db).expect("rows").is_empty());

        insert_history(
            &db,
            &HistoryInsert {
                job_id: "job-1",
                finished_at: 99,
                bytes_total: Some(1_024),
                avg_bytes_per_s: Some(64),
                peak_bytes_per_s: Some(128),
                final_state: "COMPLETED",
                error_class: None,
            },
        )
        .expect("history");
        let (started, final_state): (i64, String) = db
            .conn()
            .query_row(
                "SELECT started_at, final_state FROM history WHERE job_id = 'job-1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("history row");
        assert_eq!(started, created_at, "history borrows the job's start time");
        assert_eq!(final_state, "COMPLETED");

        // Deleting the job prunes events; history stays because it is a copy.
        db.conn()
            .execute("DELETE FROM jobs WHERE id = 'job-1'", [])
            .expect("prune");
        assert_eq!(event_count(&db, "job-1"), 0);
        let left: i64 = db
            .conn()
            .query_row("SELECT COUNT(*) FROM history", [], |row| row.get(0))
            .expect("history count");
        assert_eq!(left, 1);
        assert!(delete_history(&db, "job-1").expect("delete"));
        assert!(!delete_history(&db, "job-1").expect("delete again"));
    }

    fn insert_history_row(db: &Db, job_id: &str, app: &str, finished_at: i64) {
        let job = NewJob {
            id: job_id.to_string(),
            app_name: app.to_string(),
            display_name: None,
            operation: "update".to_string(),
            priority: 0,
            engine_path: "/usr/bin/legendary".to_string(),
            config_dir: "/tmp/legendary".to_string(),
            install_dir: None,
            argv_json: "[]".to_string(),
            limit_bytes_per_s: None,
            not_before: None,
            created_at: finished_at - 10,
        };
        insert_job(db, &job).expect("insert job");
        insert_history(
            db,
            &HistoryInsert {
                job_id,
                finished_at,
                bytes_total: Some(1_000),
                avg_bytes_per_s: Some(50),
                peak_bytes_per_s: Some(80),
                final_state: "COMPLETED",
                error_class: None,
            },
        )
        .expect("insert history");
    }

    #[test]
    fn history_lists_newest_first_and_supports_delete_and_clear() {
        let (_dir, db) = temp_db();
        insert_history_row(&db, "job-old", "OldGame", 100);
        insert_history_row(&db, "job-new", "NewGame", 300);
        insert_history_row(&db, "job-mid", "MidGame", 200);

        let rows = list_history(&db).expect("list history");
        let ids: Vec<&str> = rows.iter().map(|row| row.job_id.as_str()).collect();
        assert_eq!(ids, vec!["job-new", "job-mid", "job-old"], "newest first");
        let newest = &rows[0];
        assert_eq!(newest.app_name, "NewGame");
        assert_eq!(newest.operation, "update");
        assert_eq!(newest.finished_at, Some(300));
        assert_eq!(newest.bytes_total, Some(1_000));
        assert_eq!(newest.avg_bytes_per_s, Some(50));
        assert_eq!(newest.peak_bytes_per_s, Some(80));
        assert_eq!(newest.final_state, "COMPLETED");
        assert_eq!(newest.error_class, None);
        assert_eq!(newest.started_at, 290, "started falls back to created_at");

        assert!(delete_history(&db, "job-mid").expect("delete one"));
        let rows = list_history(&db).expect("list after delete");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].job_id, "job-old");

        assert_eq!(clear_history(&db).expect("clear"), 2);
        assert!(list_history(&db).expect("list after clear").is_empty());
        assert_eq!(clear_history(&db).expect("clear empty"), 0);
    }

    #[test]
    fn settings_round_trip_and_overwrite() {
        let (_dir, db) = temp_db();
        assert_eq!(get_setting(&db, "queue.paused").expect("read"), None);
        set_setting(&db, "queue.paused", "true").expect("write");
        assert_eq!(
            get_setting(&db, "queue.paused").expect("read"),
            Some("true".to_string())
        );
        set_setting(&db, "queue.paused", "false").expect("overwrite");
        assert_eq!(
            get_setting(&db, "queue.paused").expect("read"),
            Some("false".to_string())
        );
    }

    #[test]
    fn pgid_and_interrupt_reason_are_recorded() {
        let (_dir, db) = temp_db();
        insert_job(&db, &new_job("job-1", 0)).expect("insert");
        set_job_pgid(&db, "job-1", 4242, 987_654).expect("pgid");
        set_interrupt_reason(&db, "job-1", "app_quit").expect("reason");
        let row = get_job(&db, "job-1").expect("get").expect("present");
        assert_eq!(row.pgid, Some(4242));
        assert_eq!(row.child_start_ticks, Some(987_654));
        assert_eq!(row.interrupt_reason.as_deref(), Some("app_quit"));
    }
}
