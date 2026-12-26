use super::*;
use crate::{
    PodmanFilter,
    podman::{Inspection, PodmanMode, UnitList, UnitStatus, valid_unit_id},
};

impl PodmanFilter {
    pub fn matches(&self, row: &UnitStatus) -> bool {
        (!self.enrolled || row.enrolled)
            && (!self.unenrolled || !row.enrolled)
            && (!self.attention || row.needs_attention())
    }
}

fn state(row: &UnitStatus) -> (String, Tone) {
    if row.recovery_pending {
        return ("Recovery required".into(), Bad);
    }
    let label = match row.eligibility {
        "not_enrolled" => "Discovered".into(),
        "auto_update" => "Auto-update".into(),
        "disabled" => "Module disabled".into(),
        "missing" => "File missing".into(),
        other => words(other),
    };
    let tone = match row.eligibility {
        "auto_update" => Good,
        "missing" => Bad,
        other => docker::result_tone(other),
    };
    (label, tone)
}

fn mode_cell(row: &UnitStatus) -> (&'static str, Tone) {
    match row.mode {
        "auto_update" => ("Auto-update", Good),
        "enrolled" => ("Enrolled", Info),
        _ => ("Unenrolled", Muted),
    }
}

impl View {
    pub(super) fn podman_summary(&mut self, list: &UnitList) {
        let count = list.units.len();
        let issues = list.units.iter().filter(|r| r.needs_attention()).count();
        let summary = match list.mode {
            PodmanMode::AutoUpdate => {
                let labeled = list
                    .units
                    .iter()
                    .filter(|r| r.auto_update_label.is_some())
                    .count();
                format!(
                    "{count} {} · {labeled} auto-update · {} without label",
                    if count == 1 { "unit" } else { "units" },
                    count - labeled
                )
            }
            PodmanMode::Managed => {
                let enrolled = list.units.iter().filter(|r| r.enrolled).count();
                format!(
                    "{count} {} · {enrolled} enrolled · {} unenrolled",
                    if count == 1 { "unit" } else { "units" },
                    count - enrolled
                )
            }
        };
        self.line(summary, Normal);
        if issues > 0 {
            self.line(format!("Needs attention · {issues}"), Caution)
        }
    }

    pub(super) fn podman_discovery(&mut self, err: Terminal, list: &UnitList) {
        if let Some(reason) = &list.discovery_error {
            self.line(
                "Podman runtime unavailable. Showing discovered Quadlets and saved enrollments.",
                Caution,
            );
            err.warn(reason);
        }
        for row in &list.units {
            for warning in &row.warnings {
                err.warn(&format!("{} · {warning}", row.id))
            }
            if row.recovery_pending {
                err.warn(&format!(
                    "{} · Verify rollback recovery before retrying",
                    row.id
                ))
            }
        }
    }

    pub fn podman_units(&mut self, err: Terminal, list: &UnitList, total: usize) {
        self.heading(&format!("Podman Quadlets · {} mode", list.mode.as_str()));
        self.podman_discovery(err, list);
        if list.units.is_empty() {
            if total > 0 {
                self.line(
                    "No matching Quadlets. List all with foreman podman units",
                    Info,
                )
            } else if list.discovery_error.is_none() {
                self.line(
                    "No discovered Podman Quadlets or saved enrollments.",
                    Normal,
                );
                self.line(
                    "Add .container files under /etc/containers/systemd or ~/.config/containers/systemd, then run foreman podman units",
                    Info,
                );
            }
            return;
        }
        self.podman_summary(list);
        if total > list.units.len() {
            self.line(format!("Filtered from {total} units"), Muted)
        }
        self.space();
        let image = self.term.width >= 80 || self.term.full;
        let last = self.term.width >= 120 || self.term.verbose;
        let mut headers = vec!["UNIT ID", "MODE", "HEALTH", "STATUS"];
        if last {
            headers.push("LAST RESULT")
        }
        if image {
            headers.push("IMAGE")
        }
        let rows = list
            .units
            .iter()
            .map(|r| {
                let (m, mt) = mode_cell(r);
                let (s, st) = state(r);
                let mut cells = vec![
                    Cell::new(&r.id, Bold),
                    Cell::new(m, mt),
                    Cell::new(words(&r.health), docker::result_tone(&r.health)),
                    Cell::new(s, st),
                ];
                if last {
                    cells.push(r.last_result.as_ref().map_or_else(
                        || Cell::new("—", Muted),
                        |result| {
                            Cell::new(words(&result.outcome), docker::result_tone(&result.outcome))
                        },
                    ));
                }
                if image {
                    cells.push(Cell::path(r.image.as_deref().unwrap_or("—")));
                }
                cells
            })
            .collect();
        self.table(&headers, rows);
        for row in &list.units {
            if self.term.verbose {
                self.heading(&row.id);
                self.unit_details(row);
            } else if !last
                && let Some(result) = &row.last_result
                && matches!(docker::result_tone(&result.outcome), Bad | Caution)
            {
                self.field(
                    "Last result",
                    format!("{} · {}", row.id, words(&result.outcome)),
                    docker::result_tone(&result.outcome),
                );
            }
        }
        self.space();
        self.line(
            "Inspect a Quadlet with foreman podman unit show <ID>",
            Muted,
        );
        let command = "foreman podman unit show ";
        let sample = list
            .units
            .iter()
            .filter(|r| command.len() + r.id.len() <= self.term.width)
            .min_by_key(|r| !r.needs_attention());
        if let Some(sample) = sample {
            self.exact(&format!("{command}{}", sample.id))
        }
    }

    fn unit_details(&mut self, row: &UnitStatus) {
        self.field(
            "Health",
            words(&row.health),
            docker::result_tone(&row.health),
        );
        self.field("Scope", &row.scope, Normal);
        self.field("Service unit", &row.service_unit, Normal);
        self.field("Container", &row.container_name, Normal);
        if let Some(path) = &row.quadlet_path {
            self.field("Quadlet file", path.display(), Normal);
        }
        if let Some(image) = &row.image {
            self.field("Image", image, Normal);
        }
        if row.local_image {
            self.field("Local image", "Yes · remote pulls skipped", Info);
        }
        if let Some(label) = &row.auto_update_label {
            self.field("AutoUpdate label", label, Normal);
        }
        if row.enrolled {
            self.field("Updates", words(row.update_policy), Normal);
            self.field(
                "Cycle monitoring",
                if row.monitoring { "On" } else { "Off" },
                Normal,
            );
            if let Some(at) = row.last_checked {
                self.field("Last check", time(at), Normal);
            }
        }
        if let Some(reason) = &row.reason {
            self.field("Reason", reason, state(row).1);
        }
        if let Some(last) = &row.last_result {
            self.field(
                "Last result",
                format!("{} · {}", words(&last.outcome), super::time(last.at)),
                docker::result_tone(&last.outcome),
            );
            self.field("Result details", &last.reason, Normal);
            if let Some(old) = &last.old_id {
                self.field("Previous ID", old, Normal);
            }
            if let Some(new) = &last.new_id {
                self.field("Candidate ID", new, Normal);
            }
            for warning in &last.warnings {
                if warning != &last.reason {
                    self.field("Last warning", warning, Caution);
                }
            }
        }
    }

    pub fn podman_inspection(&mut self, ctx: &Context<'_>, inspection: &Inspection) {
        let row = &inspection.unit;
        self.heading("Podman Quadlet");
        self.field("Unit ID", &row.id, Bold);
        let (label, tone) = mode_cell(row);
        self.field("Mode", label, tone);
        let (label, tone) = state(row);
        self.field("Status", label, tone);
        if let Some(error) = &inspection.discovery_error {
            ctx.err.warn(error);
        }
        for warning in &row.warnings {
            ctx.err.warn(warning);
        }
        self.unit_details(row);
        if inspection.has_health_cmd {
            self.field("HealthCmd", "Configured in Quadlet", Normal);
        }
        if let Some(recorded) = &inspection.recorded_image
            && row.image.as_deref() != Some(recorded.as_str())
        {
            self.field("Recorded image", recorded, Caution);
        }
        if row.enrolled {
            self.field(
                "Maintenance",
                if row.enabled { "Enabled" } else { "Paused" },
                Normal,
            );
            if let Some(notify) = inspection.notify {
                self.field(
                    "Unit events",
                    if notify { "On when configured" } else { "Off" },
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
            self.field("Image", &recovery.image, Normal);
            self.field("Previous ID", &recovery.old_id, Normal);
            self.field("Candidate ID", &recovery.new_id, Normal);
            if valid_unit_id(&row.id) {
                self.exact(&format!("sudo foreman podman unit retry {}", row.id));
            }
        } else if let Some(candidate) = &inspection.failed_candidate {
            self.field("Blocked candidate", candidate, Caution);
            if valid_unit_id(&row.id) {
                self.exact(&format!("sudo foreman podman unit retry {}", row.id));
            }
        } else if row.enrolled && row.eligibility == "eligible" && valid_unit_id(&row.id) {
            self.heading("Preview changes");
            self.exact(&format!(
                "sudo foreman run podman --unit {} --dry-run",
                row.id
            ));
        } else if row.enrolled && row.eligibility == "config_drift" && valid_unit_id(&row.id) {
            self.heading("Refresh drift state");
            self.exact(&format!(
                "sudo foreman podman unit policy {} --refresh-config",
                row.id
            ));
        } else if !row.enrolled && row.eligibility == "not_enrolled" && valid_unit_id(&row.id) {
            self.heading("Enroll this Quadlet");
            self.exact(&format!("sudo foreman podman unit enroll {}", row.id));
        }
    }
}
