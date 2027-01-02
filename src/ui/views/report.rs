use super::*;
use crate::config::DiskConfig;
use crate::model::RebootMode;

fn bytes(n: &Value) -> String {
    let Some(n) = n.as_u64() else {
        return "—".into();
    };
    if n < 1024 {
        return format!("{n} B");
    }
    let mut size = n as f64;
    for unit in ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
        size /= 1024.;
        if size < 1024. {
            return format!("{size:.1} {unit}");
        }
    }
    format!("{n} B")
}

fn percentage(value: &Value, cfg: &DiskConfig) -> Cell {
    let Some(p) = value.as_u64() else {
        return Cell::number("—", Muted);
    };
    Cell::number(
        format!("{p}%"),
        if p >= cfg.critical_percent {
            Bad
        } else if p >= cfg.warn_percent {
            Caution
        } else {
            Normal
        },
    )
}

impl View {
    pub(in crate::ui) fn policy(&mut self, mode: RebootMode, window: &str, now: bool) {
        let policy = match mode {
            RebootMode::Never => "Disabled".into(),
            RebootMode::Auto if now => "Automatic · Window bypassed, safety checks apply".into(),
            RebootMode::Auto if window.is_empty() => "Automatic · Any time".into(),
            RebootMode::Auto => format!("Automatic · {window} local"),
        };
        self.field("Reboot policy", policy, Normal)
    }

    pub(super) fn storage(&mut self, d: &Value, settings: &DiskConfig) {
        let rows = array(d, "filesystems");
        if rows.is_empty() {
            self.line("No readable filesystems", Caution);
            return;
        }
        self.table(
            &["FILESYSTEM", "USED", "FREE", "INODES"],
            rows.iter()
                .map(|r| {
                    vec![
                        Cell::path(string(&r["path"])),
                        percentage(&r["used_percent"], settings),
                        Cell::number(bytes(&r["free_bytes"]), Normal),
                        percentage(&r["inode_used_percent"], settings),
                    ]
                })
                .collect(),
        );
    }

    pub(super) fn consumers(&mut self, d: &Value, at: Option<DateTime<Utc>>) {
        let mut rows = array(d, "consumers").iter().collect::<Vec<_>>();
        if rows.is_empty() {
            return;
        }
        self.heading("Directory usage");
        if let Some(t) = at {
            self.field("Measured", time(t), Muted)
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r["bytes"].as_u64()));
        self.table(
            &["DIRECTORY", "SIZE"],
            rows.iter()
                .map(|r| {
                    vec![
                        Cell::path(string(&r["path"])),
                        Cell::number(bytes(&r["bytes"]), Normal),
                    ]
                })
                .collect(),
        )
    }

    pub(super) fn images(&mut self, d: &Value) {
        for change in array(d, "changes") {
            let version = |name: &str| {
                change[format!("{name}_version")]
                    .as_str()
                    .or_else(|| change[format!("{name}_id")].as_str())
                    .unwrap_or("unknown")
            };
            self.field("Service", string(&change["service"]), Bold);
            self.field("Image", string(&change["reference"]), Normal);
            self.field(
                "Change",
                format!("{} → {}", version("old"), version("new")),
                Info,
            );
            if self.term.verbose {
                self.field("Previous ID", string(&change["old_id"]), Normal);
                self.field("Candidate ID", string(&change["new_id"]), Normal);
                self.field("Platform", string(&change["platform"]), Normal);
            }
        }
    }

    fn packages(&mut self, d: &Value) {
        let actions = array(d, "actions");
        let removals = actions.iter().filter(|a| a["kind"] == "remove").count();
        self.field(
            "Removals",
            removals,
            if removals > 0 { Caution } else { Normal },
        );
        for action in actions {
            let removing = action["kind"] == "remove";
            if removing || self.term.verbose {
                let label = words(string(&action["kind"]));
                let pkg = format!(
                    "{} ({})",
                    string(&action["package"]),
                    string(&action["architecture"])
                );
                let change = if removing {
                    pkg
                } else {
                    format!(
                        "{pkg} · {} → {}",
                        string(&action["from"]),
                        string(&action["to"])
                    )
                };
                self.field(&label, change, if removing { Caution } else { Normal });
            }
        }
        if !d["space"].is_null() {
            self.field(
                "Estimated space",
                format!(
                    "{} download · {} unpack · {} boot",
                    bytes(&d["space"]["download"]),
                    bytes(&d["space"]["unpack"]),
                    bytes(&d["space"]["boot"])
                ),
                Normal,
            );
        }
        if d["running_kernel_updated"] == true {
            self.line("Running kernel affected", Caution)
        }
        if d["docker_updated"] == true {
            self.line("Docker packages affected", Caution)
        }
    }

    fn workloads(&mut self, d: &Value) {
        for row in array(d, "stacks") {
            let result = string(&row["outcome"]);
            let tone = docker::result_tone(result);
            self.field(
                "Stack ID",
                format!("{} · {}", string(&row["id"]), words(result)),
                tone,
            );
            if (self.term.verbose || tone != Good)
                && !array(row, "warnings").contains(&row["reason"])
            {
                self.field("Reason", string(&row["reason"]), Normal)
            }
            if matches!(tone, Caution | Bad)
                && let Some(id) = row["id"].as_str()
                && crate::docker::valid_project_name(id)
            {
                self.exact(&format!("foreman docker stack show {id}"));
            }
            if let Some(status) = row["health"]["status"].as_str() {
                self.field(
                    "Health",
                    format!("{} · {} ready", words(status), row["health"]["ready"]),
                    docker::result_tone(status),
                )
            }
            self.images(row);
        }
        for row in array(d, "quadlets") {
            let result = string(&row["outcome"]);
            let tone = docker::result_tone(result);
            self.field(
                "Unit ID",
                format!("{} · {}", string(&row["id"]), words(result)),
                tone,
            );
            if (self.term.verbose || tone != Good)
                && !array(row, "warnings").contains(&row["reason"])
            {
                self.field("Reason", string(&row["reason"]), Normal)
            }
            if matches!(tone, Caution | Bad)
                && let Some(id) = row["id"].as_str()
                && crate::podman::valid_unit_id(id)
            {
                self.exact(&format!("foreman podman unit show {id}"));
            }
            if let Some(health) = row["health"].as_str() {
                self.field("Health", words(health), docker::result_tone(health));
            }
            if let Some(image) = row["image"].as_str() {
                self.field("Image", image, Normal);
            }
            if self.term.verbose {
                if let Some(old) = row["old_id"].as_str() {
                    self.field("Previous ID", old, Normal);
                }
                if let Some(new) = row["new_id"].as_str() {
                    self.field("Candidate ID", new, Normal);
                }
            }
        }
        for action in array(d, "cleanup") {
            self.field("Image cleanup", string(action), Normal)
        }
    }

    pub fn report(&mut self, ctx: &Context<'_>, phase: Option<&str>, report: &Report) {
        let d = &report.details;
        let preview = ctx.dry_run
            && report.outcome == Outcome::Completed
            && (d.get("actions").is_some()
                || d.get("packages").is_some()
                || d.get("stacks").is_some()
                || d.get("quadlets").is_some());
        let tone = if preview { Info } else { report.outcome.into() };
        let label = if preview {
            "Planned".into()
        } else {
            words(report.outcome.label())
        };
        let summary = if d.get("stacks").is_some()
            && d.get("quadlets").is_none()
            && array(d, "stacks").len() == 1
            && report.summary.starts_with("Reviewed ")
        {
            "Reviewed 1 enrolled Docker stack"
        } else if d.get("filesystems").is_some() {
            "Filesystem usage"
        } else {
            &report.summary
        };
        if let Some(name) = phase {
            self.field(&words(name), format!("{label} · {summary}"), tone);
        } else {
            self.field(&label, summary, tone)
        }
        for warning in &report.warnings {
            ctx.err.warn(warning)
        }
        if d.get("filesystems").is_some() {
            self.storage(d, &ctx.config.disk);
            self.consumers(d, None);
        } else if d.get("actions").is_some() {
            self.packages(d)
        } else if d.get("stacks").is_some() || d.get("quadlets").is_some() {
            self.workloads(d)
        } else if let Some(id) = d["project"].as_str() {
            self.field("Stack ID", id, Bold);
            self.field("Directory", string(&d["workdir"]), Normal);
            for file in array(d, "files") {
                self.field("Compose file", string(file), Normal)
            }
            self.heading("Preview changes");
            self.exact(&format!("sudo foreman run compose --stack {id} --dry-run"));
        } else if let Some(id) = d["unit"].as_str() {
            self.field("Unit ID", id, Bold);
            self.field("Quadlet file", string(&d["quadlet_path"]), Normal);
            self.field("Image", string(&d["image"]), Normal);
            self.heading("Preview changes");
            self.exact(&format!("sudo foreman run podman --unit {id} --dry-run"));
        } else if let Some(rows) = d.as_array() {
            for row in rows {
                self.field("Calendar match", string(row), Info)
            }
        } else {
            for package in array(d, "packages") {
                self.field("Kernel removal", string(package), Caution)
            }
            if self.term.verbose {
                for kept in array(d, "retained") {
                    self.field("Retained kernel", string(kept), Normal)
                }
            }
        }
        if self.term.verbose {
            let phased = array(d, "phased");
            if !phased.is_empty() {
                let names: Vec<_> = phased.iter().map(string).collect();
                self.field("Phased updates", names.join(", "), Info)
            }
            for line in array(d, "stderr") {
                self.field("Error output", string(line), Normal)
            }
        }
        if phase.is_none() {
            self.guidance(report.outcome)
        }
    }
}
