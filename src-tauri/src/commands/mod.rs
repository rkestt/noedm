//! Tauri command handlers (Phase 2): one module per command group.
//!
//! DTOs live in [`crate::downloads::job`] next to the manager that produces
//! them; these modules stay thin and map errors to user-readable strings.

pub mod close;
pub mod diagnostics;
pub mod history;
pub mod jobs;
pub mod queue;
