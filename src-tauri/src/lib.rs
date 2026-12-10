//! `edm` — Epic Download Manager core.
//!
//! The module layout mirrors `docs/ARCHITECTURE.md` §12. Everything below
//! `app` is engine- and UI-agnostic; `app` holds the Tauri 2 glue used by the
//! desktop binary (`src/main.rs`).

pub mod error;
pub mod engine;
pub mod downloads;
pub mod metrics;
pub mod proxy;
pub mod integrations;
pub mod persistence;
pub mod configuration;
pub mod commands;
pub mod app;

pub use app::run;
