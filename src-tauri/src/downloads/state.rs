//! Job states from PRODUCT.md §10 and the ARCHITECTURE.md §5 transition table.
//!
//! The backend is the only writer: [`can_transition`] is a pure guard the
//! state machine calls before persisting anything. Events that terminate a
//! job are listed exactly as ARCHITECTURE.md §5 names them.

use std::fmt;

/// Lifecycle state of a single download job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobState {
    Idle,
    Queued,
    Preparing,
    Analyzing,
    Downloading,
    Patching,
    Verifying,
    Pausing,
    Paused,
    Completed,
    Failed,
    Cancelled,
    Recovering,
}

impl JobState {
    /// `COMPLETED`, `FAILED` and `CANCELLED` are final; a retry reuses the
    /// same row and increments `attempt`.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            JobState::Completed | JobState::Failed | JobState::Cancelled
        )
    }

    /// States in which a job owns a live engine process, i.e. the sources of
    /// `pause_requested`, `cancel_requested` and the failure events.
    fn is_running(self) -> bool {
        matches!(
            self,
            JobState::Preparing
                | JobState::Analyzing
                | JobState::Downloading
                | JobState::Patching
                | JobState::Verifying
        )
    }
}

impl fmt::Display for JobState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            JobState::Idle => "IDLE",
            JobState::Queued => "QUEUED",
            JobState::Preparing => "PREPARING",
            JobState::Analyzing => "ANALYZING",
            JobState::Downloading => "DOWNLOADING",
            JobState::Patching => "PATCHING",
            JobState::Verifying => "VERIFYING",
            JobState::Pausing => "PAUSING",
            JobState::Paused => "PAUSED",
            JobState::Completed => "COMPLETED",
            JobState::Failed => "FAILED",
            JobState::Cancelled => "CANCELLED",
            JobState::Recovering => "RECOVERING",
        };
        formatter.write_str(name)
    }
}

/// Everything that can move a job, one variant per ARCHITECTURE.md §5 row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobEvent {
    JobEnqueued,
    JobStarted,
    PreflightOk,
    DownloadStarted,
    DownloadComplete,
    PatchComplete,
    JobSucceeded,
    PauseRequested,
    PauseConfirmed,
    ResumeConfirmed,
    ResumeRestart,
    CancelRequested,
    CancelConfirmed,
    JobCancelled,
    ChildFailedPermanent,
    TransientFailed,
    StartupGap,
    RecoveryResumed,
    RetryExhausted,
}

impl fmt::Display for JobEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            JobEvent::JobEnqueued => "job_enqueued",
            JobEvent::JobStarted => "job_started",
            JobEvent::PreflightOk => "preflight_ok",
            JobEvent::DownloadStarted => "download_started",
            JobEvent::DownloadComplete => "download_complete",
            JobEvent::PatchComplete => "patch_complete",
            JobEvent::JobSucceeded => "job_succeeded",
            JobEvent::PauseRequested => "pause_requested",
            JobEvent::PauseConfirmed => "pause_confirmed",
            JobEvent::ResumeConfirmed => "resume_confirmed",
            JobEvent::ResumeRestart => "resume_restart",
            JobEvent::CancelRequested => "cancel_requested",
            JobEvent::CancelConfirmed => "cancel_confirmed",
            JobEvent::JobCancelled => "job_cancelled",
            JobEvent::ChildFailedPermanent => "child_failed_permanent",
            JobEvent::TransientFailed => "transient_failed",
            JobEvent::StartupGap => "startup_gap",
            JobEvent::RecoveryResumed => "recovery_resumed",
            JobEvent::RetryExhausted => "retry_exhausted",
        };
        formatter.write_str(name)
    }
}

/// Is `event` legal in state `from`? Implements ARCHITECTURE.md §5 exactly.
///
/// `cancel_requested` changes no state but is legal wherever a job is running,
/// pausing or paused: it only sets `cancel_pending`. `resume_confirmed`
/// targets the persisted `state_before_pause`, so its legality depends on that
/// saved value, not on this function. `job_enqueued` is accepted from `IDLE`
/// only; a retry reuses the existing row instead of enqueueing a new one.
pub fn can_transition(from: JobState, event: JobEvent) -> bool {
    match event {
        JobEvent::JobEnqueued => from == JobState::Idle,
        JobEvent::JobStarted => from == JobState::Queued,
        JobEvent::PreflightOk => from == JobState::Preparing,
        JobEvent::DownloadStarted => from == JobState::Analyzing,
        JobEvent::DownloadComplete => from == JobState::Downloading,
        JobEvent::PatchComplete => from == JobState::Patching,
        JobEvent::JobSucceeded => from.is_running() || from == JobState::Pausing,
        JobEvent::PauseRequested => from.is_running(),
        JobEvent::PauseConfirmed => from == JobState::Pausing,
        JobEvent::ResumeConfirmed => from == JobState::Paused,
        JobEvent::ResumeRestart => from == JobState::Paused,
        JobEvent::CancelRequested => {
            from.is_running() || from == JobState::Pausing || from == JobState::Paused
        }
        JobEvent::CancelConfirmed => {
            from.is_running() || from == JobState::Pausing || from == JobState::Paused
        }
        JobEvent::JobCancelled => from == JobState::Queued,
        JobEvent::ChildFailedPermanent => from.is_running() || from == JobState::Pausing,
        JobEvent::TransientFailed => from.is_running() || from == JobState::Pausing,
        JobEvent::StartupGap => from.is_running() || from == JobState::Pausing,
        JobEvent::RecoveryResumed => from == JobState::Recovering,
        JobEvent::RetryExhausted => from == JobState::Recovering,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_uses_upper_case_names() {
        assert_eq!(JobState::Pausing.to_string(), "PAUSING");
        assert_eq!(JobState::Recovering.to_string(), "RECOVERING");
    }

    #[test]
    fn completed_failed_cancelled_are_terminal() {
        for state in [JobState::Completed, JobState::Failed, JobState::Cancelled] {
            assert!(state.is_terminal(), "{state} must be terminal");
        }
        for state in [
            JobState::Idle,
            JobState::Queued,
            JobState::Preparing,
            JobState::Downloading,
            JobState::Pausing,
            JobState::Paused,
            JobState::Recovering,
        ] {
            assert!(!state.is_terminal(), "{state} must not be terminal");
        }
    }

    #[test]
    fn paused_never_recovers() {
        assert!(!can_transition(JobState::Paused, JobEvent::StartupGap));
        assert!(!can_transition(JobState::Paused, JobEvent::TransientFailed));
    }

    #[test]
    fn paused_never_completes() {
        assert!(!can_transition(JobState::Paused, JobEvent::JobSucceeded));
    }

    #[test]
    fn cancelled_accepts_no_event() {
        assert!(JobState::Cancelled.is_terminal());
        for event in [
            JobEvent::JobEnqueued,
            JobEvent::JobStarted,
            JobEvent::PreflightOk,
            JobEvent::DownloadStarted,
            JobEvent::DownloadComplete,
            JobEvent::PatchComplete,
            JobEvent::JobSucceeded,
            JobEvent::PauseRequested,
            JobEvent::PauseConfirmed,
            JobEvent::ResumeConfirmed,
            JobEvent::ResumeRestart,
            JobEvent::CancelRequested,
            JobEvent::CancelConfirmed,
            JobEvent::JobCancelled,
            JobEvent::ChildFailedPermanent,
            JobEvent::TransientFailed,
            JobEvent::StartupGap,
            JobEvent::RecoveryResumed,
            JobEvent::RetryExhausted,
        ] {
            assert!(
                !can_transition(JobState::Cancelled, event),
                "CANCELLED must reject {event}"
            );
        }
    }

    #[test]
    fn cancel_requested_is_legal_without_changing_state() {
        for state in [
            JobState::Preparing,
            JobState::Analyzing,
            JobState::Downloading,
            JobState::Patching,
            JobState::Verifying,
            JobState::Pausing,
            JobState::Paused,
        ] {
            assert!(can_transition(state, JobEvent::CancelRequested), "{state}");
            assert!(can_transition(state, JobEvent::CancelConfirmed), "{state}");
        }
        for state in [
            JobState::Idle,
            JobState::Queued,
            JobState::Completed,
            JobState::Failed,
            JobState::Cancelled,
            JobState::Recovering,
        ] {
            assert!(!can_transition(state, JobEvent::CancelRequested), "{state}");
        }
    }

    #[test]
    fn job_succeeded_is_accepted_from_pausing_only_outside_running_states() {
        assert!(can_transition(JobState::Pausing, JobEvent::JobSucceeded));
        assert!(!can_transition(JobState::Paused, JobEvent::JobSucceeded));
        assert!(!can_transition(JobState::Queued, JobEvent::JobSucceeded));
        assert!(!can_transition(JobState::Recovering, JobEvent::JobSucceeded));
    }

    #[test]
    fn queue_and_preparing_transitions_match_the_table() {
        assert!(can_transition(JobState::Queued, JobEvent::JobStarted));
        assert!(can_transition(JobState::Queued, JobEvent::JobCancelled));
        assert!(can_transition(JobState::Preparing, JobEvent::PreflightOk));
        assert!(!can_transition(JobState::Preparing, JobEvent::DownloadStarted));
        assert!(can_transition(JobState::Analyzing, JobEvent::DownloadStarted));
        assert!(can_transition(JobState::Downloading, JobEvent::DownloadComplete));
        assert!(can_transition(JobState::Patching, JobEvent::PatchComplete));
        assert!(!can_transition(JobState::Verifying, JobEvent::PatchComplete));
    }

    #[test]
    fn recovery_paths_are_reachable_only_from_recovering() {
        assert!(can_transition(JobState::Recovering, JobEvent::RecoveryResumed));
        assert!(can_transition(JobState::Recovering, JobEvent::RetryExhausted));
        assert!(!can_transition(JobState::Downloading, JobEvent::RecoveryResumed));
        assert!(!can_transition(JobState::Failed, JobEvent::RetryExhausted));
    }
}
