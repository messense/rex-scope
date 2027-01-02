use super::App;
use crate::editor::{self, EditorExecOutcome, EditorLaunchRequest};
use std::time::{Duration, Instant};

const STATUS_TIMEOUT: Duration = Duration::from_secs(5);

impl App {
    pub(super) fn show_status(&mut self, message: String) {
        self.show_status_at(StatusSeverity::Info, message, Instant::now());
    }

    pub(super) fn show_warning(&mut self, message: String) {
        self.show_status_at(StatusSeverity::Warning, message, Instant::now());
    }

    /// Errors stay until another message replaces them.
    pub(super) fn show_error(&mut self, message: String) {
        self.show_status_at(StatusSeverity::Error, message, Instant::now());
    }

    pub(super) fn show_status_at(
        &mut self,
        severity: StatusSeverity,
        message: String,
        now: Instant,
    ) {
        self.status_deadline = (severity != StatusSeverity::Error).then_some(now + STATUS_TIMEOUT);
        self.status_severity = severity;
        self.status_message = Some(message);
    }

    pub(super) fn show_editor_outcome(
        &mut self,
        request: &EditorLaunchRequest,
        outcome: &EditorExecOutcome,
    ) {
        let severity = match outcome {
            EditorExecOutcome::ExitedNonZero { .. } | EditorExecOutcome::SpawnFailed { .. } => {
                StatusSeverity::Error
            }
            EditorExecOutcome::Completed { .. }
            | EditorExecOutcome::OpenedInPane { .. }
            | EditorExecOutcome::Detached
                if request.historical_scope_note.is_some() =>
            {
                StatusSeverity::Warning
            }
            EditorExecOutcome::Completed { .. }
            | EditorExecOutcome::OpenedInPane { .. }
            | EditorExecOutcome::Detached => StatusSeverity::Info,
        };
        let message = editor::format_outcome_status(request, outcome);
        self.show_status_at(severity, message, Instant::now());
    }

    pub(super) fn clear_status(&mut self) {
        self.status_message = None;
        self.status_deadline = None;
    }

    pub(super) fn expire_status(&mut self, now: Instant) -> bool {
        if self.status_deadline.is_some_and(|deadline| now >= deadline) {
            self.clear_status();
            return true;
        }
        false
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum StatusSeverity {
    #[default]
    Info,
    Warning,
    Error,
}
