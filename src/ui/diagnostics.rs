use super::*;
use crate::Error;

pub fn stderr(text: &str) {
    let _ = io::stderr().lock().write_all(text.as_bytes());
}

impl Terminal {
    pub fn warn(self, text: &str) {
        let mut view = View::new(self);
        view.field("Warning", text, Caution);
        stderr(&view.text);
    }
    pub fn activity(self, text: &str) {
        let mut view = View::new(self);
        view.line(text, Info);
        stderr(&view.text);
    }
    pub fn failure(self, error: &Error) {
        let mut view = View::new(self);
        view.field(
            &words(error.outcome.label()),
            &error.message,
            error.outcome.into(),
        );
        if self.verbose
            && let Some(lines) = error.details["stderr"].as_array()
        {
            for line in lines {
                if let Some(text) = line.as_str() {
                    view.field("Error output", text, Normal);
                }
            }
        }
        view.guidance(error.outcome);
        stderr(&view.text);
    }
}

impl View {
    pub(super) fn guidance(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Busy => self.line(
                "Wait for active work to finish. Inspect with foreman status",
                Info,
            ),
            Outcome::Waiting => self.line(
                "Check continuation and reboot state with foreman status",
                Info,
            ),
            Outcome::Blocked | Outcome::Failed => self.line(
                "Review the cause above. Inspect the host with foreman status --verbose",
                Info,
            ),
            _ => {}
        }
    }
}
