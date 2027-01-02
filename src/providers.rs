use crate::{
    AppResult, Context, Error, Outcome, Report, Step, docker, host, podman, process, store,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use toml_edit::{DocumentMut, Item, Table, value};

#[derive(Clone, Copy)]
struct Module {
    id: &'static str,
    phases: &'static [Step],
    requires: &'static [&'static str],
    command_group: Option<&'static str>,
    resource: Option<&'static str>,
}

const MODULES: &[Module] = &[
    Module {
        id: "linux",
        phases: &[Step::Preflight, Step::Disk],
        requires: &[],
        command_group: None,
        resource: None,
    },
    Module {
        id: "systemd",
        phases: &[Step::Reboot],
        requires: &["linux"],
        command_group: None,
        resource: Some("systemd-boot-and-timers"),
    },
    Module {
        id: "debian",
        phases: &[Step::Preflight, Step::Upgrade, Step::Updates, Step::Kernels],
        requires: &["linux"],
        command_group: None,
        resource: Some("host-packages"),
    },
    Module {
        id: "raspberry-pi-os",
        phases: &[Step::Preflight, Step::Reboot, Step::Kernels],
        requires: &["debian"],
        command_group: None,
        resource: None,
    },
    Module {
        id: "ubuntu",
        phases: &[Step::Preflight, Step::Upgrade, Step::Kernels],
        requires: &["debian"],
        command_group: None,
        resource: None,
    },
    Module {
        id: "luks",
        phases: &[Step::Preflight, Step::Reboot],
        requires: &["linux"],
        command_group: None,
        resource: None,
    },
    Module {
        id: "power",
        phases: &[Step::Preflight, Step::Reboot],
        requires: &["linux"],
        command_group: None,
        resource: None,
    },
    Module {
        id: "storage-health",
        phases: &[Step::Preflight],
        requires: &["linux"],
        command_group: None,
        resource: None,
    },
    Module {
        id: "docker",
        phases: &[Step::Workloads, Step::Compose, Step::Disk],
        requires: &["linux"],
        command_group: Some("docker"),
        resource: Some("local-docker-workloads"),
    },
    Module {
        id: "podman",
        phases: &[Step::Workloads, Step::Podman, Step::Disk],
        requires: &["linux", "systemd"],
        command_group: Some("podman"),
        resource: Some("local-podman-workloads"),
    },
    Module {
        id: "webhook",
        phases: &[],
        requires: &["linux"],
        command_group: None,
        resource: None,
    },
    Module {
        id: "heartbeat",
        phases: &[],
        requires: &["linux", "systemd"],
        command_group: None,
        resource: None,
    },
];

pub fn known(id: &str) -> bool {
    MODULES.iter().any(|module| module.id == id)
}

#[derive(Serialize, JsonSchema)]
pub struct ModuleStatus {
    pub(crate) id: &'static str,
    pub(crate) version: &'static str,
    pub(crate) phases: &'static [Step],
    pub(crate) requires: &'static [&'static str],
    pub(crate) command_group: Option<&'static str>,
    pub(crate) exclusive_resource: Option<&'static str>,
    pub(crate) enabled: bool,
    pub(crate) available: bool,
    pub(crate) reason: &'static str,
}

pub fn list(ctx: &Context<'_>) -> Vec<ModuleStatus> {
    MODULES
        .iter()
        .map(|module| {
            let available = available(ctx, module.id);
            let enabled = active(ctx, module.id);
            let reason = if ctx.config.modules.get(module.id) == Some(&false) {
                "disabled_in_config"
            } else if !available {
                "host_requirements_unavailable"
            } else if !enabled {
                "dependency_unavailable"
            } else {
                "selected_for_host"
            };
            ModuleStatus {
                id: module.id,
                version: env!("CARGO_PKG_VERSION"),
                phases: module.phases,
                requires: module.requires,
                command_group: module.command_group,
                exclusive_resource: module.resource,
                enabled,
                available,
                reason,
            }
        })
        .collect()
}

fn available(ctx: &Context<'_>, id: &str) -> bool {
    match id {
        "linux" => cfg!(target_os = "linux"),
        "systemd" => ctx.host.systemd,
        "debian" => ctx.host.is_debian(),
        "raspberry-pi-os" => ctx.host.profile == "raspberry-pi-os",
        "ubuntu" => ctx.host.profile == "ubuntu",
        "luks" => host::luks_available(),
        "power" => host::power_available(),
        "storage-health" => host::storage_health_available(),
        "docker" => {
            static DOCKER: OnceLock<bool> = OnceLock::new();
            ctx.config.compose.enabled && *DOCKER.get_or_init(docker::available)
        }
        "podman" => {
            static PODMAN: OnceLock<bool> = OnceLock::new();
            ctx.config.podman.enabled && *PODMAN.get_or_init(podman::available)
        }
        "webhook" => {
            ctx.config.notifications.webhook_url_file.is_some() && process::available("curl")
        }
        "heartbeat" => {
            ctx.config.notifications.heartbeat_url_file.is_some() && process::available("curl")
        }
        _ => false,
    }
}

pub fn active(ctx: &Context<'_>, id: &str) -> bool {
    ctx.config.modules.get(id) != Some(&false)
        && available(ctx, id)
        && MODULES
            .iter()
            .find(|module| module.id == id)
            .is_some_and(|module| module.requires.iter().all(|required| active(ctx, required)))
}

pub fn active_workloads(ctx: &Context<'_>) -> Vec<&'static str> {
    ["docker", "podman"]
        .into_iter()
        .filter(|id| active(ctx, id))
        .collect()
}

pub fn change(ctx: &Context<'_>, id: &str, enabled: bool) -> AppResult<Report> {
    let module = MODULES
        .iter()
        .find(|module| module.id == id)
        .ok_or_else(|| Error::invalid(format!("Unknown bundled module {id}")))?;
    if enabled
        && (!available(ctx, id) || !module.requires.iter().all(|required| active(ctx, required)))
    {
        return Err(Error::blocked(format!(
            "Cannot enable {id}: host requirements or dependencies are unavailable"
        )));
    }
    if !enabled {
        crate::updates::guard_module(ctx, id)?;
        let dependencies: Vec<_> = MODULES
            .iter()
            .filter(|module| module.requires.contains(&id) && active(ctx, module.id))
            .map(|module| module.id)
            .collect();
        if !dependencies.is_empty() {
            return Err(Error::blocked(format!(
                "Modules depend on {id}: {}",
                dependencies.join(", ")
            )));
        }
        if id == "systemd"
            && crate::schedule::list(ctx)?
                .iter()
                .any(|entry| entry.job.enabled)
        {
            return Err(Error::blocked(
                "Pause enabled schedules before disabling systemd",
            ));
        }
    }
    let path = ctx.paths.config_dir.join("modules.toml");
    let mut doc: DocumentMut = store::read(&path)?
        .unwrap_or_default()
        .parse()
        .map_err(|_| Error::invalid("Invalid modules.toml"))?;
    if !doc.contains_key("modules") {
        doc["modules"] = Item::Table(Table::new());
    }
    if !doc["modules"].is_table() {
        return Err(Error::invalid("Use a [modules] table in modules.toml"));
    }
    let mut setting = value(enabled);
    if let (Some(old), Some(new)) = (
        doc["modules"].get(id).and_then(Item::as_value),
        setting.as_value_mut(),
    ) {
        *new.decor_mut() = old.decor().clone();
    }
    doc["modules"][id] = setting;
    store::atomic_write(&path, doc.to_string().as_bytes(), 0o644)?;
    Ok(Report::new(
        Outcome::Completed,
        format!("{} {id}", if enabled { "Enabled" } else { "Disabled" }),
    ))
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
pub struct Request {
    pub phase: Step,
    pub mode: Mode,
    pub stack: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Preview,
    Apply,
}

#[derive(Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    PhaseStarted {
        module: &'static str,
        phase: Step,
    },
    PhaseFinished {
        module: &'static str,
        phase: Step,
        report: Report,
    },
}

trait Provider {
    fn module(&self) -> &'static str;
    fn perform(&self, ctx: &Context<'_>, request: &Request) -> AppResult<Report>;
}

#[derive(Clone, Copy)]
enum Builtin {
    Debian,
    Linux,
    Docker,
    Podman,
}

impl Provider for Builtin {
    fn module(&self) -> &'static str {
        match self {
            Self::Debian => "debian",
            Self::Linux => "linux",
            Self::Docker => "docker",
            Self::Podman => "podman",
        }
    }

    fn perform(&self, ctx: &Context<'_>, request: &Request) -> AppResult<Report> {
        match (self, request.phase) {
            (Self::Debian, Step::Preflight) => host::preflight(ctx),
            (Self::Debian, Step::Upgrade) => host::upgrade(ctx),
            (Self::Debian, Step::Kernels) => host::kernels(ctx),
            (Self::Docker, Step::Workloads | Step::Compose) => {
                docker::maintain(ctx, request.stack.as_deref())
            }
            (Self::Podman, Step::Workloads | Step::Podman) => {
                podman::maintain(ctx, request.stack.as_deref())
            }
            (Self::Linux, Step::Disk) => host::disk(ctx),
            _ => Err(Error::invalid("The phase is coordinated by the core")),
        }
    }
}

fn provider(step: Step) -> Option<Builtin> {
    match step {
        Step::Preflight | Step::Upgrade | Step::Kernels => Some(Builtin::Debian),
        Step::Compose => Some(Builtin::Docker),
        Step::Podman => Some(Builtin::Podman),
        Step::Disk => Some(Builtin::Linux),
        _ => None,
    }
}

fn workload_providers(ctx: &Context<'_>) -> Vec<Builtin> {
    let mut providers = Vec::new();
    if active(ctx, "docker") {
        providers.push(Builtin::Docker);
    }
    if active(ctx, "podman") {
        providers.push(Builtin::Podman);
    }
    providers
}

pub fn check_step(ctx: &Context<'_>, step: Step) -> AppResult<()> {
    if step == Step::Workloads {
        return if !active_workloads(ctx).is_empty() {
            Ok(())
        } else {
            Err(Error::blocked(
                "workloads requires an active workload provider (docker or podman)",
            ))
        };
    }
    let required = match step {
        Step::Updates => return crate::updates::available(ctx),
        Step::Cycle => "debian",
        Step::Reboot => "systemd",
        _ => provider(step)
            .ok_or_else(|| Error::invalid("Unsupported phase"))?
            .module(),
    };
    if active(ctx, required) {
        Ok(())
    } else {
        Err(Error::blocked(format!(
            "{} requires the {required} provider",
            step.name()
        )))
    }
}

fn execute_provider(ctx: &Context<'_>, provider: Builtin, request: &Request) -> Report {
    crate::emit_provider_event(
        ctx,
        Event::PhaseStarted {
            module: provider.module(),
            phase: request.phase,
        },
    );
    let report = Report::from_result(provider.perform(ctx, request));
    crate::emit_provider_event(
        ctx,
        Event::PhaseFinished {
            module: provider.module(),
            phase: request.phase,
            report: report.clone(),
        },
    );
    report
}

fn combine_workload_reports(entries: Vec<(&'static str, Report)>) -> Report {
    if entries.len() == 1 {
        return entries.into_iter().next().unwrap().1;
    }
    let mut outcome = Outcome::Skipped;
    let mut summaries = Vec::new();
    let mut warnings = Vec::new();
    let mut providers_detail = serde_json::Map::new();
    let mut combined_stacks = Vec::new();
    let mut combined_quadlets = Vec::new();
    let mut combined_cleanup = Vec::new();

    for (name, report) in entries {
        outcome = merge_outcome(outcome, report.outcome);
        summaries.push(format!("{name}: {}", report.summary));
        warnings.extend(report.warnings);
        if let Some(stacks) = report.details["stacks"].as_array() {
            combined_stacks.extend(stacks.iter().cloned());
        }
        if let Some(quadlets) = report.details["quadlets"].as_array() {
            combined_quadlets.extend(quadlets.iter().cloned());
        }
        if let Some(cleanup) = report.details["cleanup"].as_array() {
            combined_cleanup.extend(cleanup.iter().cloned());
        }
        providers_detail.insert(name.to_owned(), report.details);
    }

    let mut report = Report::new(outcome, summaries.join("; ")).detail(serde_json::json!({
        "providers": providers_detail,
        "stacks": combined_stacks,
        "quadlets": combined_quadlets,
        "cleanup": combined_cleanup,
    }));
    report.warnings = warnings;
    report
}

fn merge_outcome(left: Outcome, right: Outcome) -> Outcome {
    fn rank(outcome: Outcome) -> u8 {
        match outcome {
            Outcome::Failed => 7,
            Outcome::Invalid => 6,
            Outcome::Blocked => 5,
            Outcome::Busy => 4,
            Outcome::Waiting => 3,
            Outcome::Completed => 2,
            Outcome::Unchanged => 1,
            Outcome::Skipped => 0,
        }
    }
    if rank(right) > rank(left) {
        right
    } else {
        left
    }
}

pub fn run(ctx: &Context<'_>, phase: Step, stack: Option<&str>) -> AppResult<Report> {
    check_step(ctx, phase)?;
    let request = Request {
        phase,
        mode: if ctx.dry_run {
            Mode::Preview
        } else {
            Mode::Apply
        },
        stack: stack.map(str::to_owned),
    };
    if phase == Step::Workloads {
        let active = workload_providers(ctx);
        let mut results = Vec::with_capacity(active.len());
        for provider in active {
            let report = execute_provider(ctx, provider, &request);
            results.push((provider.module(), report));
        }
        return Ok(combine_workload_reports(results));
    }
    let provider = provider(phase).ok_or_else(|| Error::invalid("Unsupported provider phase"))?;
    Ok(execute_provider(ctx, provider, &request))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_workload_fan_out_combines_outcomes_warnings_and_details() {
        let docker = Report::new(Outcome::Unchanged, "Docker current")
            .detail(serde_json::json!({"stacks": [{"id": "web", "outcome": "current"}]}));
        let mut podman = Report::new(Outcome::Failed, "Podman rolled back").detail(
            serde_json::json!({"quadlets": [{"id": "user/caddy", "outcome": "rolled_back"}]}),
        );
        podman.warnings.push("Rollback triggered".into());

        let combined = combine_workload_reports(vec![("docker", docker), ("podman", podman)]);
        assert_eq!(combined.outcome, Outcome::Failed);
        assert!(combined.summary.contains("docker: Docker current"));
        assert!(combined.summary.contains("podman: Podman rolled back"));
        assert_eq!(combined.warnings, ["Rollback triggered"]);
        assert_eq!(combined.details["stacks"].as_array().unwrap().len(), 1);
        assert_eq!(combined.details["quadlets"].as_array().unwrap().len(), 1);
    }
}
