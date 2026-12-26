use super::*;
use crate::{
    Status,
    providers::ModuleStatus,
    schedule::{self, Entry},
};

const PHASES: [&str; 10] = [
    "preflight",
    "upgrade",
    "updates",
    "reboot",
    "verify",
    "kernels",
    "workloads",
    "compose",
    "podman",
    "disk",
];

fn attempt(entry: &Entry) -> (String, Tone) {
    match &entry.last_attempt {
        None => ("Never".into(), Muted),
        Some(a) => a.result.as_ref().map_or_else(
            || ("In progress".into(), Info),
            |r| (words(r.outcome.label()), r.outcome.into()),
        ),
    }
}
fn next(entry: &Entry) -> &str {
    if !entry.job.enabled {
        "—"
    } else {
        entry.next_run.as_deref().unwrap_or("Unavailable")
    }
}

fn module_state(ctx: &Context<'_>, m: &ModuleStatus) -> (&'static str, Tone, &'static str) {
    match m.reason {
        "disabled_in_config" => ("Disabled", Muted, "Disabled in configuration"),
        "dependency_unavailable" => ("Inactive", Caution, "Dependency unavailable"),
        _ if m.enabled => ("Enabled", Good, "Selected for host"),
        _ if m.id == "docker" && !ctx.config.compose.enabled => {
            ("Disabled", Muted, "Compose disabled")
        }
        _ if m.id == "podman" && !ctx.config.podman.enabled => {
            ("Disabled", Muted, "Podman disabled")
        }
        _ if (m.id == "webhook" && ctx.config.notifications.webhook_url_file.is_none())
            || (m.id == "heartbeat" && ctx.config.notifications.heartbeat_url_file.is_none()) =>
        {
            ("Inactive", Muted, "Not configured")
        }
        _ => (
            "Unavailable",
            Muted,
            match m.id {
                "docker" => "Docker or Compose unavailable",
                "podman" => "Podman unavailable",
                "systemd" => "No running system manager",
                "webhook" | "heartbeat" => "curl unavailable",
                "ubuntu" => "Not an Ubuntu host",
                "luks" => "No active crypttab entries",
                "power" => "No battery detected",
                "storage-health" => "No supported storage health probes",
                _ => "Unsupported host",
            },
        ),
    }
}

impl View {
    pub fn modules(&mut self, ctx: &Context<'_>, modules: &[ModuleStatus]) {
        self.heading("Modules");
        let rows = modules
            .iter()
            .map(|m| {
                let (state, tone, reason) = module_state(ctx, m);
                vec![
                    Cell::new(m.id, Bold),
                    Cell::new(state, tone),
                    Cell::new(reason, Normal),
                ]
            })
            .collect();
        self.table(&["MODULE ID", "STATE", "REASON"], rows);
        if self.term.verbose {
            for m in modules {
                self.heading(m.id);
                self.field("Version", m.version, Normal);
                if !m.requires.is_empty() {
                    self.field("Requires", m.requires.join(", "), Normal)
                }
                if !m.phases.is_empty() {
                    self.field(
                        "Phases",
                        m.phases
                            .iter()
                            .map(|s| s.name())
                            .collect::<Vec<_>>()
                            .join(", "),
                        Normal,
                    )
                }
                if let Some(group) = m.command_group {
                    self.field("Commands", group, Normal)
                }
                if let Some(resource) = m.exclusive_resource {
                    self.field("Exclusive use", resource, Normal)
                }
            }
        }
    }

    pub fn schedules(&mut self, entries: &[Entry]) {
        self.heading(&format!(
            "Maintenance schedules · Host time ({})",
            schedule::timezone()
        ));
        if entries.is_empty() {
            self.line(
                "No maintenance schedules. Recurring work is opt-in.",
                Normal,
            );
            self.exact("foreman schedule add --help");
            return;
        }
        let mut headers = vec!["SCHEDULE NAME", "ACTION", "STATE"];
        let show_next = self.term.width >= 80;
        if show_next {
            headers.push("NEXT RUN")
        }
        headers.push("LAST RESULT");
        let rows = entries
            .iter()
            .map(|e| {
                let (last, tone) = attempt(e);
                let mut cells = vec![
                    Cell::new(&e.name, Bold),
                    Cell::new(e.job.run.name(), Normal),
                    if e.job.enabled {
                        Cell::new("Enabled", Good)
                    } else {
                        Cell::new("Paused", Muted)
                    },
                ];
                if show_next {
                    cells.push(Cell::new(next(e), Normal))
                }
                cells.push(Cell::new(last, tone));
                cells
            })
            .collect();
        self.table(&headers, rows);
        if self.term.verbose {
            for e in entries {
                self.schedule_fields(e)
            }
        }
        self.space();
        self.line(
            "Inspect a schedule with foreman schedule show <NAME>",
            Muted,
        );
        let command = "foreman schedule show ";
        let sample = entries
            .iter()
            .filter(|e| command.len() + e.name.len() <= self.term.width)
            .min_by_key(|e| !matches!(attempt(e).1, Bad | Caution));
        if let Some(sample) = sample {
            self.exact(&format!("{command}{}", sample.name))
        }
    }

    fn schedule_fields(&mut self, e: &Entry) {
        self.space();
        self.field("Schedule name", &e.name, Bold);
        self.field("Calendar", &e.job.calendar, Normal);
        self.field("Action", e.job.run.name(), Normal);
        self.field(
            "State",
            if e.job.enabled { "Enabled" } else { "Paused" },
            Normal,
        );
        self.field(
            "Reboot policy",
            match e.job.reboot {
                schedule::JobReboot::Inherit => "Inherit host policy",
                schedule::JobReboot::Never => "Never",
            },
            Normal,
        );
        self.field("Next run", next(e), Normal);
        if let Some(a) = &e.last_attempt {
            self.field("Last start", time(a.started), Normal)
        }
        let (last, tone) = attempt(e);
        self.field("Last result", last, tone);
    }

    pub fn schedule(&mut self, ctx: &Context<'_>, e: &Entry) {
        self.heading(&format!(
            "Maintenance schedule · Host time ({})",
            schedule::timezone()
        ));
        self.schedule_fields(e);
        if let Some(r) = e.last_attempt.as_ref().and_then(|a| a.result.as_ref()) {
            self.report(ctx, None, r);
        }
    }

    fn attention(&mut self, s: &Status) {
        let mut alerts = Vec::new();
        if let Some(c) = &s.cycle
            && c.finished().is_none()
        {
            let state = if c.in_progress() {
                "Started, completion unverified"
            } else {
                "Pending"
            };
            alerts.push(format!("{state} · {}", words(c.phase_name())));
            if let Some(r) = c.current_report() {
                alerts.push(r.summary.clone());
                alerts.extend(r.warnings.clone());
            }
        }
        if s.reboot.needed {
            alerts.push(format!("Reboot required · {}", s.reboot.reason))
        }
        if !s.legacy_units.is_empty() {
            alerts.push(format!("Legacy units · {}", s.legacy_units.join(", ")))
        }
        for name in PHASES {
            if let Some(r) = s.last_steps.get(name)
                && r.outcome.exit() != 0
                && !s.cycle.as_ref().is_some_and(|c| {
                    c.finished().is_none()
                        && c.current_report().is_some_and(|current| current.at == r.at)
                })
            {
                alerts.push(format!(
                    "Last {name} · {} · {} · {}",
                    words(r.outcome.label()),
                    time(r.at),
                    r.summary
                ));
            }
        }
        if s.notifications
            .latest_event()
            .is_some_and(|e| !e.delivered && e.attempts > 0)
        {
            alerts.push("Notification delivery failed. Check the notification journal.".into());
        }
        if let Some(list) = &s.docker {
            if list.discovery_error.is_some() {
                alerts.push("Docker discovery unavailable".into())
            }
            if list.stacks.iter().any(|r| r.needs_attention()) {
                alerts
                    .push("Review Compose projects with foreman docker stacks --attention".into());
            }
        }
        if let Some(list) = &s.podman {
            if list.discovery_error.is_some() {
                alerts.push("Podman discovery unavailable".into())
            }
            if list.units.iter().any(|r| r.needs_attention()) {
                alerts.push("Review Podman Quadlets with foreman podman units --attention".into());
            }
        }
        if s.disk.outcome.exit() != 0 {
            alerts.push(s.disk.summary.clone())
        }
        if !s.disk.warnings.is_empty() {
            alerts.push(format!("Storage warnings · {}", s.disk.warnings.len()))
        }
        alerts.extend(s.updates.warnings());
        for e in &s.schedules {
            let (label, tone) = attempt(e);
            if matches!(tone, Bad | Caution) {
                alerts.push(format!("Schedule {} · {label}", e.name))
            }
        }
        if !alerts.is_empty() {
            self.heading("Attention");
            for alert in alerts {
                self.line(alert, Caution)
            }
        }
    }

    pub fn status(&mut self, ctx: &Context<'_>, s: &Status) {
        let h = &s.host;
        self.heading(&format!("Foreman {} · {}", s.foreman_version, h.hostname));
        self.line(
            format!("{} · {} · {}", h.os, h.profile, h.architecture),
            Normal,
        );
        self.attention(s);
        self.heading("Maintenance");
        if let Some(c) = &s.cycle {
            if let Some(t) = c.finished() {
                self.field(
                    "Last cycle",
                    format!(
                        "{} · {}",
                        c.outcome().map_or("Unknown".into(), |o| words(o.label())),
                        time(t)
                    ),
                    c.outcome().map_or(Muted, Tone::from),
                );
            } else {
                self.field(
                    "Pending cycle",
                    format!("{} · Started {}", words(c.phase_name()), time(c.started())),
                    Caution,
                );
                self.policy(c.reboot_mode(), &s.reboot_window, false);
            }
        } else {
            self.field("Last cycle", "No recorded cycle", Muted)
        }
        if !s.reboot.needed {
            self.field("Reboot", "Not required", Good)
        }
        if s.cycle.as_ref().is_none_or(|c| c.finished().is_some()) {
            self.policy(s.reboot_mode, &s.reboot_window, false)
        }
        if s.reboot.needed
            && let Some(at) = s.notifications.reboot_observed_at()
        {
            self.field("Reboot observed", time(at), Normal)
        }
        if self.term.verbose {
            self.heading("Host");
            self.field("Kernel", &h.kernel, Normal);
            if let Some(boot) = &h.bootloader {
                self.field("Bootloader", boot, Normal)
            }
            if let Some(pi) = &h.pi_model {
                self.field("Model", pi, Normal)
            }
            if !s.last_steps.is_empty() {
                self.heading("Last recorded steps")
            }
            for name in PHASES {
                if let Some(r) = s.last_steps.get(name) {
                    self.field(
                        &words(name),
                        format!(
                            "{} · {} · {}",
                            words(r.outcome.label()),
                            time(r.at),
                            r.summary
                        ),
                        r.outcome.into(),
                    );
                    for w in &r.warnings {
                        self.field("Past warning", w, Caution)
                    }
                }
            }
        }
        self.heading("Storage · Live");
        self.storage(&s.disk.details, &ctx.config.disk);
        for w in &s.disk.warnings {
            ctx.err.warn(w)
        }
        if let Some(r) = s.last_steps.get("disk") {
            self.consumers(&r.details, Some(r.at))
        }
        if !s.updates.categories.is_empty() {
            self.updates(&s.updates, self.term.verbose);
        }
        if self.term.verbose {
            self.schedules(&s.schedules)
        } else {
            self.heading("Schedules");
            let enabled = s.schedules.iter().filter(|e| e.job.enabled).count();
            if let [e] = s.schedules.as_slice() {
                self.field(
                    &e.name,
                    if e.job.enabled {
                        format!("Enabled · Next {}", next(e))
                    } else {
                        "Paused".into()
                    },
                    Normal,
                )
            } else {
                self.line(
                    format!("{enabled} enabled · {} paused", s.schedules.len() - enabled),
                    Normal,
                );
            }
            self.exact("foreman schedule list");
        }
        if let Some(list) = &s.docker {
            if self.term.verbose {
                self.stacks(ctx.err, list, list.stacks.len())
            } else {
                self.heading("Docker Compose");
                self.discovery(ctx.err, list);
                self.stack_summary(list);
                self.exact("foreman docker stacks");
            }
        } else if let Some(m) = s.providers.iter().find(|m| m.id == "docker") {
            self.space();
            let (state, tone, reason) = module_state(ctx, m);
            self.field("Docker Compose", format!("{state} · {reason}"), tone);
        }
        if let Some(list) = &s.podman {
            if self.term.verbose {
                self.podman_units(ctx.err, list, list.units.len())
            } else {
                self.heading(&format!("Podman Quadlets · {} mode", list.mode.as_str()));
                self.podman_discovery(ctx.err, list);
                self.podman_summary(list);
                self.exact("foreman podman units");
            }
        } else if let Some(m) = s.providers.iter().find(|m| m.id == "podman") {
            if s.docker.is_some() {
                self.space();
            }
            let (state, tone, reason) = module_state(ctx, m);
            self.field("Podman Quadlets", format!("{state} · {reason}"), tone);
        }
        if let Some(event) = s.notifications.latest_event() {
            use crate::notify::Kind;
            let label = match event.kind {
                Kind::Cycle => "Cycle",
                Kind::Rollback => "Rollback",
                Kind::StaleReboot => "Stale reboot",
                Kind::Heartbeat => "Heartbeat",
                Kind::StackDegraded => "Stack degraded",
                Kind::StackRecovered => "Stack recovered",
                Kind::StackDrift => "Stack drift",
                Kind::UpdateAvailable => "Update available",
                Kind::MigrationCompleted => "Migration completed",
                Kind::MigrationFailed => "Migration failed",
                Kind::MigrationRolledBack => "Migration rolled back",
                Kind::UpdatesDrift => "Update settings changed",
                Kind::UpdatesOverdue => "Updates overdue",
                Kind::UpdatesFailed => "Update job failed",
                Kind::UpdatesRecovered => "Updates recovered",
            };
            let (state, tone) = if event.delivered {
                ("Delivered", Good)
            } else if event.attempts > 0 {
                ("Delivery failed", Bad)
            } else {
                ("Queued", Info)
            };
            self.heading("Notifications");
            if let Some(id) = &event.stack_id {
                self.field("Stack ID", id, Bold)
            }
            self.field(
                "Latest event",
                format!(
                    "{state} · {label} · {}",
                    time(event.last_attempt.unwrap_or(event.at))
                ),
                tone,
            );
            if tone == Bad {
                self.exact("journalctl -u foreman-notify.service")
            }
        }
        if self.term.verbose {
            self.modules(ctx, &s.providers)
        }
    }
}
