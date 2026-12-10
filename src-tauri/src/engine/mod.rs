//! Engine abstraction: the CLI surface, argv construction, capability probing
//! and output parsing for the supported download engines.

pub mod argv;
pub mod capabilities;
pub mod legendary;
pub mod output;

pub use legendary::LegendaryCli;
