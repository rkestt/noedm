//! Typed configuration layered over the settings table, plus feature flags.
//!
//! Settings are JSON text in SQLite (§8). Only the keys Phase 2 needs are
//! typed here; anything unset falls back to the documented default and is
//! never invented at runtime.

pub mod settings;
