use super::App;
use std::time::{Duration, Instant};

const STATUS_TIMEOUT: Duration = Duration::from_secs(5);

impl App {
    pub(super) fn show_status(&mut self, message: String) {
        self.show_status_at(message, Instant::now());
    }

    pub(super) fn show_status_at(&mut self, message: String, now: Instant) {
        self.status_deadline = (classify_status_severity(&message) != StatusSeverity::Error)
            .then_some(now + STATUS_TIMEOUT);
        self.status_message = Some(message);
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StatusSeverity {
    Info,
    Warning,
    Error,
}

pub(super) fn classify_status_severity(msg: &str) -> StatusSeverity {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("error")
        || lower.contains("failed")
        || lower.contains("cannot ")
        || lower.starts_with("could not ")
        || lower.contains("no lsp server")
        || lower.contains("timed out")
        || lower.contains("not found")
        || lower.contains("exited unexpectedly")
        || lower.contains("exited with status")
        || lower.contains("terminated unexpectedly")
        || lower.contains("unable to")
    {
        StatusSeverity::Error
    } else if lower.contains("warn")
        || lower.contains("busy")
        || lower.contains("queued")
        || lower.contains("drift")
        || lower.contains("stale")
        || lower.contains("fallback")
        || lower.contains("not opening in $editor")
        || lower.contains("historical scope")
    {
        StatusSeverity::Warning
    } else {
        StatusSeverity::Info
    }
}
