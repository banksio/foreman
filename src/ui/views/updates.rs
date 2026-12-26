use super::*;
use crate::updates::Status;
impl View {
    pub fn updates(&mut self, s: &Status, detail: bool) {
        self.heading("Automatic updates");
        if s.categories.is_empty() {
            self.line("No applicable update providers", Muted)
        }
        for row in &s.categories {
            let n = &row.native;
            let (state, tone) = if row.drift {
                ("Review required", Bad)
            } else if row.overdue {
                ("Overdue", Bad)
            } else if row.policy.is_some() {
                ("Scheduled", Good)
            } else if n.enabled {
                ("Enabled", Info)
            } else if n.blocker.is_some() {
                ("Review required", Caution)
            } else if n.installed {
                ("Disabled", Muted)
            } else {
                ("Not installed", Muted)
            };
            self.field(
                "Category",
                format!(
                    "{} · {} · {} · {state}",
                    row.category,
                    row.provider.to_uppercase(),
                    row.manager
                ),
                tone,
            );
            if let Some(policy) = row.policy {
                self.field("Policy", format!("{policy:?}"), Bold)
            }
            if let Some(next) = &row.next_run {
                self.field("Next run", next, Info)
            }
            if let Some(at) = row.last_success {
                self.field("Last success", time(at), Good)
            }
            if let Some(a) = &row.last_attempt {
                self.field("Last attempt", time(a.started), Normal);
                if let Some(r) = &a.result {
                    self.field("Last result", &r.summary, r.outcome.into())
                }
            }
            if detail {
                if let Some(calendar) = &row.calendar {
                    self.field("Calendar", calendar, Normal)
                }
                if !n.engine.is_empty() {
                    self.field("System engine", &n.engine, Normal);
                    self.field("Native interval", &n.interval, Normal);
                    self.field(
                        "Native reboot",
                        if n.reboot { "Enabled" } else { "Disabled" },
                        Normal,
                    );
                    for rule in &n.rules {
                        self.field("Native rule", rule, Muted)
                    }
                }
                if let Some(reason) = &n.blocker
                    && !s.issues.contains(reason)
                {
                    self.line(reason, Caution)
                }
                if row.policy.is_some() {
                    self.exact("sudo foreman updates restore")
                }
            }
        }
        if detail {
            for warning in &s.issues {
                self.line(warning, Caution)
            }
        }
    }
}
