//! SQLite connection with the pragmas ARCHITECTURE.md §8 requires.
//!
//! One connection, serialised behind a mutex: the queue and the job manager
//! are the only writers, they run on different threads, and SQLite's own
//! writer lock is not a substitute for a single in-process handle. WAL plus
//! `busy_timeout(5000)` keeps a concurrent reader (diagnostics, tests) from
//! failing on a write in flight; `foreign_keys` is per connection and must be
//! set every time the file is opened.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::Connection;

/// Everything `edm` can fail with while talking to its own database.
#[derive(Debug, thiserror::Error)]
pub enum PersistenceError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error(
        "database schema version {found} is newer than this build supports ({supported}); \
         refusing to start rather than corrupt it"
    )]
    NewerSchema { found: i64, supported: i64 },
    #[error("job {0} not found")]
    JobNotFound(String),
    #[error("job {0} is {1}; only QUEUED jobs can be changed")]
    NotQueued(String, String),
    #[error("{0}")]
    Other(String),
}

/// Result alias for the persistence layer.
pub type Result<T> = std::result::Result<T, PersistenceError>;

/// States that hold the single execution slot (FR-03, ADR-010).
///
/// `QUEUED` and `RECOVERING` are deliberately excluded: a queue of many
/// waiting jobs must be representable. `PAUSED` holds the slot because its
/// engine group may still exist and the job resumes from where it stopped.
pub const ACTIVE_STATES_SQL: &str =
    "('PREPARING','ANALYZING','DOWNLOADING','PATCHING','VERIFYING','PAUSING','PAUSED')";

/// States from which a job cannot move again (§5).
pub const TERMINAL_STATES_SQL: &str = "('COMPLETED','FAILED','CANCELLED')";

/// One open database file.
pub struct Db {
    conn: Mutex<Connection>,
    path: PathBuf,
}

impl Db {
    /// Open (or create) the database at `path` and apply the pragmas.
    ///
    /// Parent directories are created; the caller owns the path choice (the
    /// app data directory in production, any temp path in tests).
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(&path)?;
        configure(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            path,
        })
    }

    /// The file this handle points at.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Borrow the connection. The guard serialises every query in the process.
    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl std::fmt::Debug for Db {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Db")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

fn configure(conn: &Connection) -> Result<()> {
    // A write in flight elsewhere waits instead of failing with SQLITE_BUSY.
    conn.busy_timeout(Duration::from_millis(5_000))?;
    // Returns the new mode; rusqlite consumes the result row.
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Db::open(dir.path().join("edm.sqlite3")).expect("open");
        (dir, db)
    }

    #[test]
    fn pragmas_are_applied_on_open() {
        let (_dir, db) = temp_db();
        let conn = db.conn();
        let journal: String = conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .expect("journal_mode");
        assert_eq!(journal.to_lowercase(), "wal");
        let foreign_keys: i64 = conn
            .pragma_query_value(None, "foreign_keys", |row| row.get(0))
            .expect("foreign_keys");
        assert_eq!(foreign_keys, 1);
        let synchronous: i64 = conn
            .pragma_query_value(None, "synchronous", |row| row.get(0))
            .expect("synchronous");
        assert_eq!(synchronous, 1, "NORMAL is 1");
    }

    #[test]
    fn open_creates_missing_parent_directories() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("deeper").join("edm.sqlite3");
        let db = Db::open(&path).expect("open creates parents");
        assert_eq!(db.path(), path);
        assert!(path.exists());
    }
}
