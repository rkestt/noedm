//! Download job lifecycle: state machine, process supervision and the
//! persistent queue.

pub mod job;
pub mod preflight;
pub mod queue;
pub mod state;
pub mod supervisor;
