use super::*;
use crate::{
    StackFilter,
    docker::{Inspection, StackList, StackStatus},
};
use unicode_width::UnicodeWidthStr;

impl StackFilter {
    pub fn matches(&self, row: &StackStatus) -> bool {
        (!self.enrolled || row.enrolled)
            && (!self.in_place || row.mode == "enrolled")
            && (!self.managed || row.mode == "managed")
            && (!self.unenrolled || !row.enrolled)
            && (!self.attention || row.needs_attention())
    }
}
pub(super) fn result_tone(code: &str) -> Tone {
    match code {
        "failed" | "down" | "degraded" | "rollback_failed" | "recovery_pending" => Bad,
        "healthy" | "running" | "updated" | "current" | "eligible" => Good,
        "would_change" | "not_enrolled" => Info,
        "paused" | "excluded" | "external" | "stopped" | "disabled" => Muted,
        _ => Caution,
    }
}

fn state(row: &StackStatus) -> (String, Tone) {
    if row.migration_pending {
        return ("Migration pending".into(), Bad);
    }
    if row.recovery_pending {
        return ("Recovery required".into(), Bad);
    }
    let label = match row.eligibility {
        "not_enrolled" => "Discovered".into(),
        "database" => "Database opt-in".into(),
        "disabled" => "Module disabled".into(),
        other => words(other),
    };
    (label, result_tone(row.eligibility))
}

fn enrollment(row: &StackStatus) -> (&'static str, Tone) {
    if row.mode == "managed" {
        ("Managed", Good)
    } else if row.enrolled {
        ("Enrolled", Info)
    } else {
        ("Unenrolled", Muted)
    }
}

fn shell_word(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
    {
        word.into()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

impl View {
    pub(super) fn stack_summary(&mut self, list: &StackList) {
        let count = list.stacks.len();
        let enrolled = list.stacks.iter().filter(|r| r.enrolled).count();
        let issues = list.stacks.iter().filter(|r| r.needs_attention()).count();
        self.line(
            format!(
                "{count} {} · {enrolled} enrolled · {} unenrolled",
                if count == 1 { "project" } else { "projects" },
                count - enrolled
            ),
            Normal,
        );
        if issues > 0 {
            self.line(format!("Needs attention · {issues}"), Caution)
        }
    }

    pub(super) fn discovery(&mut self, err: Terminal, list: &StackList) {
        if let Some(reason) = &list.discovery_error {
            self.line(
                "Discovery unavailable. Only saved enrollments are shown.",
                Caution,
            );
            err.warn(reason);
        }
        for row in &list.stacks {
            for warning in &row.warnings {
                err.warn(&format!("{} · {warning}", row.id))
            }
            if row.migration_pending {
                err.warn(&format!(
                    "{} · Unfinished migration; review sudo foreman docker stack rollback {}",
                    row.id, row.id
                ))
            } else if row.recovery_pending {
                err.warn(&format!(
                    "{} · Verify rollback recovery before retrying",
                    row.id
                ))
            }
        }
    }

    pub fn stacks(&mut self, err: Terminal, list: &StackList, total: usize) {
        self.heading("Docker Compose");
        self.discovery(err, list);
        if list.stacks.is_empty() {
            if total > 0 {
                self.line(
                    "No matching stacks. List all with foreman docker stacks",
                    Info,
                )
            } else if list.discovery_error.is_none() {
                self.line("No running Compose projects or saved enrollments.", Normal);
                self.line(
                    "Start a Compose project, then run foreman docker stacks",
                    Info,
                );
            }
            return;
        }
        self.stack_summary(list);
        if total > list.stacks.len() {
            self.line(format!("Filtered from {total} projects"), Muted)
        }
        self.space();
        let directory = self.term.width >= 80 || self.term.full;
        let last = self.term.width >= 120 || self.term.verbose;
        let mut headers = vec!["STACK ID", "MODE", "HEALTH", "STATUS"];
        if last {
            headers.push("LAST RESULT")
        }
        if directory {
            headers.push("DIRECTORY")
        }
        let rows = list
            .stacks
            .iter()
            .map(|r| {
                let (e, t) = enrollment(r);
                let (s, st) = state(r);
                let mut cells = vec![
                    Cell::new(&r.id, Bold),
                    Cell::new(e, t),
                    Cell::new(words(&r.health.status), result_tone(&r.health.status)),
                    Cell::new(s, st),
                ];
                if last {
                    cells.push(r.last_result.as_ref().map_or_else(
                        || Cell::new("—", Muted),
                        |result| Cell::new(words(&result.outcome), result_tone(&result.outcome)),
                    ));
                }
                if directory {
                    cells.push(Cell::path(
                        r.workdir
                            .as_ref()
                            .map_or_else(|| "—".into(), |p| p.display().to_string()),
                    ))
                }
                cells
            })
            .collect();
        self.table(&headers, rows);
        for row in &list.stacks {
            if self.term.verbose {
                self.heading(&row.id);
                self.project(row);
            } else if !last
                && let Some(result) = &row.last_result
                && matches!(result_tone(&result.outcome), Bad | Caution)
            {
                self.field(
                    "Last result",
                    format!("{} · {}", row.id, words(&result.outcome)),
                    result_tone(&result.outcome),
                );
            }
        }
        self.space();
        self.line("Inspect a stack with foreman docker stack show <ID>", Muted);
        let command = "foreman docker stack show ";
        let sample = list
            .stacks
            .iter()
            .filter(|r| command.len() + r.id.len() <= self.term.width)
            .min_by_key(|r| !r.needs_attention());
        if let Some(sample) = sample {
            self.exact(&format!("{command}{}", sample.id))
        }
    }

    fn project(&mut self, row: &StackStatus) {
        self.field(
            "Health",
            row.health.summary(),
            result_tone(&row.health.status),
        );
        for issue in &row.health.issues {
            self.line(issue, Bad)
        }
        if row.enrolled {
            self.field("Updates", words(row.update_policy), Normal);
            self.field(
                "Cycle monitoring",
                if row.monitoring { "On" } else { "Off" },
                Normal,
            );
            self.field(
                "Stack events",
                if row.notifications {
                    "On when configured"
                } else {
                    "Off"
                },
                Normal,
            );
            for (service, count) in &row.health.expected {
                self.field("Expected", format!("{service} × {count}"), Normal)
            }
            for service in &row.ignored_services {
                self.field("Ignored", service, Muted)
            }
            if let Some(at) = row.last_checked {
                self.field("Last check", time(at), Normal)
            }
        }
        if !row.audit.is_empty() {
            self.field(
                "Audit",
                format!("{} static findings", row.audit.len()),
                Caution,
            );
            if self.term.verbose {
                for finding in &row.audit {
                    self.field("Finding", finding, Caution)
                }
            } else {
                self.exact(&format!("sudo foreman docker stack audit {}", row.id))
            }
        }
        if row.migration_pending {
            self.exact(&format!("sudo foreman docker stack rollback {}", row.id))
        } else if !row.recovery_pending && row.mode != "managed" && !row.files.is_empty() {
            self.exact(&format!(
                "sudo foreman docker stack migrate {} --dry-run",
                row.id
            ))
        }
        if let Some(reason) = &row.reason {
            self.field("Reason", reason, state(row).1)
        }
        if row.migration_candidate {
            self.line("Previous installation · Review before enrollment", Caution)
        }
        if let Some(path) = &row.workdir {
            self.field("Directory", path.display(), Normal)
        }
        for path in &row.files {
            self.field("Compose file", path.display(), Normal)
        }
        if !row.services.is_empty() {
            self.field("Services", row.services.join(", "), Normal)
        }
        if let Some(last) = &row.last_result {
            self.field(
                "Last result",
                format!("{} · {}", words(&last.outcome), super::time(last.at)),
                result_tone(&last.outcome),
            );
            self.field("Result details", &last.reason, Normal);
            for change in &last.changes {
                self.field("Service", &change.service, Bold);
                self.field("Image", &change.reference, Normal);
                self.field("Previous ID", &change.old_id, Normal);
                self.field("Candidate ID", &change.new_id, Normal);
            }
            for w in &last.warnings {
                if w != &last.reason {
                    self.field("Last warning", w, Caution)
                }
            }
        }
    }

    pub fn inspection(&mut self, ctx: &Context<'_>, inspection: &Inspection) {
        let row = &inspection.stack;
        self.heading("Docker Compose");
        self.field("Stack ID", &row.id, Bold);
        let (label, tone) = enrollment(row);
        self.field("Mode", label, tone);
        let (label, tone) = state(row);
        self.field("Status", label, tone);
        if let Some(error) = &inspection.discovery_error {
            ctx.err.warn(error)
        }
        for warning in &row.warnings {
            ctx.err.warn(warning)
        }
        self.project(row);

        if row.enrolled {
            self.field(
                "Maintenance",
                if row.enabled { "Enabled" } else { "Paused" },
                Normal,
            );
            if let Some(path) = &inspection.env_file {
                self.field("Environment file", path.display(), Normal);
            }
            for profile in &inspection.profiles {
                self.field("Profile", profile, Normal)
            }
            for input in &inspection.trusted_inputs {
                self.field(
                    "Audited input",
                    format!(
                        "{} · UID {} · {:04o}",
                        input.path.display(),
                        input.owner,
                        input.mode
                    ),
                    Normal,
                );
            }
        }
        for hold in &inspection.holds {
            self.field(
                "Rollback hold",
                format!("{} until {}", hold.tag, time(hold.expires_at)),
                Caution,
            );
        }
        if let Some(recovery) = &inspection.recovery {
            self.heading("Recovery required");
            self.line("Verify image recovery before retrying maintenance.", Bad);
            self.field("Recorded", time(recovery.at), Normal);
            self.field("Directory", recovery.workdir.display(), Normal);
            for file in &recovery.files {
                self.field("Compose file", file.display(), Normal)
            }
            for change in &recovery.changes {
                self.field("Service", &change.service, Bold);
                self.field("Previous ID", &change.old_id, Normal);
                self.field("Candidate ID", &change.new_id, Normal);
            }
        } else if row.enrolled && row.eligibility == "eligible" {
            self.heading("Preview changes");
            self.exact(&format!(
                "sudo foreman run compose --stack {} --dry-run",
                row.id
            ));
        } else if let Some(command) = &row.enroll_command {
            self.heading("Enroll this stack");
            self.line(
                "Review trusted inputs, profiles and environment files first.",
                Caution,
            );
            if command.iter().all(|s| literal(s) == *s) {
                let parts = command.iter().map(|s| shell_word(s)).collect::<Vec<_>>();
                let mut line = String::new();
                for part in parts {
                    if !line.is_empty() && line.width() + part.width() + 3 > self.term.width {
                        line.push_str(" \\");
                        self.exact(&line);
                        line = "  ".into();
                    } else if !line.is_empty() {
                        line.push(' ')
                    }
                    line.push_str(&part);
                }
                self.exact(&line);
            } else {
                self.line(
                    "Unsafe characters in Compose inputs. Review the project manually.",
                    Bad,
                )
            }
        }
    }
}
