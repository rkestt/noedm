//! Persistence: SQLite connection (WAL, pragmas), forward-only migrations and
//! typed repositories over the job, event, history and settings tables.
//!
//! Nothing here touches engine state: legendary's `installed.json`, `user.json`
//! and resume file stay read-only snapshots (ADR-007).

pub mod db;
pub mod migrations;
pub mod repo;

pub use db::{Db, PersistenceError};
