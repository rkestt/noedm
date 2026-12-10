//! Forward-only schema migrations, versioned with `PRAGMA user_version`.
//!
//! A database written by a newer build is refused instead of opened: a
//! forward migration from an unknown version cannot be written safely
//! (ADR-007). Applied at startup, inside one transaction, so a crash either
//! leaves the previous version or the next one, never a half schema.

use crate::persistence::db::{Db, PersistenceError, Result};

/// Schema version this build writes and understands.
pub const SCHEMA_VERSION: i64 = 3;

/// Version 3: minimal scheduling (FR-07). `jobs.not_before` (Unix ms) is the
/// earliest moment a `QUEUED` row may be claimed; `NULL` means no gate (due
/// now). It is set once at enqueue and never cleared by transitions.
const V3: &str = "ALTER TABLE jobs ADD COLUMN not_before INTEGER;\n";

/// Version 2: retry scheduling. `jobs.next_attempt_at` (Unix ms) is when a
/// `RECOVERING` row becomes due to be re-queued; `NULL` means due now.
const V2: &str = "ALTER TABLE jobs ADD COLUMN next_attempt_at INTEGER;\n";

/// Version 1: exactly the tables of ARCHITECTURE.md §8.
///
/// One deliberate tightening of that document, because the two statements in
/// it cannot both hold: §8 shows the partial unique index over *every*
/// non-terminal state, while the same section describes a persistent queue of
/// waiting jobs. A waiting job is non-terminal (`QUEUED`), so the literal
/// index would allow exactly one job in the database. The index therefore
/// covers the states that own the single execution slot; `QUEUED` and
/// `RECOVERING` hold no process and may be many. See `ACTIVE_STATES_SQL`.
const V1: &str = r#"
CREATE TABLE jobs (
  id TEXT PRIMARY KEY,
  app_name TEXT NOT NULL,
  display_name TEXT,
  operation TEXT NOT NULL,
  state TEXT NOT NULL
        CHECK (state IN ('QUEUED','PREPARING','ANALYZING','DOWNLOADING','PATCHING',
                         'VERIFYING','PAUSING','PAUSED','COMPLETED','FAILED',
                         'CANCELLED','RECOVERING')),
  state_before_pause TEXT,
  attempt INTEGER NOT NULL DEFAULT 0,
  priority INTEGER NOT NULL DEFAULT 0,
  engine_path TEXT NOT NULL,
  config_dir TEXT NOT NULL,
  install_dir TEXT,
  argv_json TEXT NOT NULL,
  pgid INTEGER,
  child_start_ticks INTEGER,
  limit_bytes_per_s INTEGER,
  created_at INTEGER NOT NULL,
  started_at INTEGER,
  finished_at INTEGER,
  exit_code INTEGER,
  exit_signal INTEGER,
  error_class TEXT,
  interrupt_reason TEXT
);

-- One active job, enforced by the database (FR-03, ADR-010).
CREATE UNIQUE INDEX jobs_single_active ON jobs((1))
  WHERE state IN ('PREPARING','ANALYZING','DOWNLOADING','PATCHING','VERIFYING',
                  'PAUSING','PAUSED');

CREATE TABLE job_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
  at INTEGER NOT NULL,
  kind TEXT NOT NULL,
  payload TEXT
);
CREATE INDEX job_events_job ON job_events(job_id, at);

CREATE TABLE history (
  job_id TEXT PRIMARY KEY, app_name TEXT NOT NULL, operation TEXT NOT NULL,
  started_at INTEGER NOT NULL, finished_at INTEGER,
  bytes_total INTEGER, avg_bytes_per_s INTEGER, peak_bytes_per_s INTEGER,
  final_state TEXT NOT NULL, error_class TEXT
);

CREATE TABLE settings (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);
"#;

/// Apply every migration the file is missing. Idempotent.
pub fn migrate(db: &Db) -> Result<()> {
    let mut conn = db.conn();
    let current: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if current > SCHEMA_VERSION {
        return Err(PersistenceError::NewerSchema {
            found: current,
            supported: SCHEMA_VERSION,
        });
    }
    if current == SCHEMA_VERSION {
        return Ok(());
    }
    let transaction = conn.transaction()?;
    if current < 1 {
        transaction.execute_batch(V1)?;
    }
    if current < 2 {
        transaction.execute_batch(V2)?;
    }
    if current < 3 {
        transaction.execute_batch(V3)?;
    }
    // `user_version` accepts a literal only; the value is a compile-time
    // constant, never user input.
    transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    transaction.commit()?;
    log::info!("database migrated from schema {current} to {SCHEMA_VERSION}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_temp() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Db::open(dir.path().join("edm.sqlite3")).expect("open");
        (dir, db)
    }

    fn user_version(db: &Db) -> i64 {
        db.conn()
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("user_version")
    }

    fn table_exists(db: &Db, name: &str) -> bool {
        let count: i64 = db
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                [name],
                |row| row.get(0),
            )
            .expect("sqlite_master");
        count == 1
    }

    #[test]
    fn migration_creates_the_v1_schema_and_is_idempotent() {
        let (_dir, db) = open_temp();
        migrate(&db).expect("first migration");
        assert_eq!(user_version(&db), SCHEMA_VERSION);
        for table in ["jobs", "job_events", "history", "settings"] {
            assert!(table_exists(&db, table), "{table} missing");
        }
        // Running it again must not fail or change the version.
        migrate(&db).expect("second migration is a no-op");
        assert_eq!(user_version(&db), SCHEMA_VERSION);
    }

    #[test]
    fn migration_survives_reopening_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("edm.sqlite3");
        {
            let db = Db::open(&path).expect("open");
            migrate(&db).expect("migrate");
        }
        let db = Db::open(&path).expect("reopen");
        migrate(&db).expect("migrate again after reopen");
        assert_eq!(user_version(&db), SCHEMA_VERSION);
    }

    #[test]
    fn migration_upgrades_a_v1_database_and_keeps_its_rows() {
        let (_dir, db) = open_temp();
        db.conn().execute_batch(V1).expect("v1 schema");
        db.conn()
            .pragma_update(None, "user_version", 1)
            .expect("pin v1");
        db.conn()
            .execute(
                "INSERT INTO jobs (id, app_name, operation, state, engine_path, \
                 config_dir, argv_json, created_at) \
                 VALUES ('job-1', 'Fortnite', 'update', 'QUEUED', '/bin/legendary', \
                 '/cfg', '[]', 42)",
                [],
            )
            .expect("v1 row");
        migrate(&db).expect("v1 -> v3");
        assert_eq!(user_version(&db), 3);
        let columns: Vec<String> = {
            let conn = db.conn();
            let mut statement = conn.prepare("PRAGMA table_info(jobs)").expect("pragma");
            let rows = statement
                .query_map([], |row| row.get::<_, String>(1))
                .expect("columns");
            rows.flatten().collect()
        };
        assert!(
            columns.iter().any(|name| name == "next_attempt_at"),
            "next_attempt_at missing: {columns:?}"
        );
        let app: String = db
            .conn()
            .query_row("SELECT app_name FROM jobs WHERE id = 'job-1'", [], |row| row.get(0))
            .expect("row survived");
        assert_eq!(app, "Fortnite");
        db.conn()
            .execute("UPDATE jobs SET next_attempt_at = 99 WHERE id = 'job-1'", [])
            .expect("v2 column writable");
        db.conn()
            .execute("UPDATE jobs SET not_before = 123 WHERE id = 'job-1'", [])
            .expect("v3 column writable");
    }

    #[test]
    fn migration_upgrades_a_v2_database_adding_not_before() {
        let (_dir, db) = open_temp();
        db.conn().execute_batch(V1).expect("v1 schema");
        db.conn().execute_batch(V2).expect("v2 column");
        db.conn()
            .pragma_update(None, "user_version", 2)
            .expect("pin v2");
        db.conn()
            .execute(
                "INSERT INTO jobs (id, app_name, operation, state, engine_path, \
                 config_dir, argv_json, created_at, next_attempt_at) \
                 VALUES ('job-2', 'Heron', 'update', 'QUEUED', '/bin/legendary', \
                 '/cfg', '[]', 7, 555)",
                [],
            )
            .expect("v2 row");

        migrate(&db).expect("v2 -> v3");
        assert_eq!(user_version(&db), 3);
        let (next_attempt_at, not_before): (i64, Option<i64>) = db
            .conn()
            .query_row(
                "SELECT next_attempt_at, not_before FROM jobs WHERE id = 'job-2'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("row survived");
        assert_eq!(next_attempt_at, 555, "v2 scheduling data kept");
        assert_eq!(not_before, None, "new rows are ungated until set");
        db.conn()
            .execute("UPDATE jobs SET not_before = 999 WHERE id = 'job-2'", [])
            .expect("v3 column writable");
        migrate(&db).expect("v3 -> v3 is a no-op");
        assert_eq!(user_version(&db), SCHEMA_VERSION);
    }

    #[test]
    fn a_newer_user_version_refuses_to_start() {
        let (_dir, db) = open_temp();
        migrate(&db).expect("migrate");
        db.conn()
            .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .expect("bump version");
        let error = migrate(&db).expect_err("a newer schema must be refused");
        match error {
            PersistenceError::NewerSchema { found, supported } => {
                assert_eq!(found, SCHEMA_VERSION + 1);
                assert_eq!(supported, SCHEMA_VERSION);
            }
            other => panic!("unexpected error: {other}"),
        }
        assert_eq!(user_version(&db), SCHEMA_VERSION + 1, "version untouched");
    }
}
