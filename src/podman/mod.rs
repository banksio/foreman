mod exec;
pub mod quadlet;
mod update;

use crate::{AppResult, Context, Error, Outcome, Report, host, process, store};
use chrono::{DateTime, Utc};
use clap::{Args, Subcommand};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

pub use quadlet::{Scope, UnitId, valid_unit_id};
pub use update::{Hold, Recovery, UnitResult};

pub(crate) const SCHEMA_VERSION: u32 = 1;
const LINGER_DIR: &str = "/var/lib/systemd/linger";
const ROOTFUL_STORAGE: &str = "/var/lib/containers";

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PodmanMode {
    #[default]
    Managed,
    AutoUpdate,
}

impl PodmanMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::AutoUpdate => "auto-update",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PodmanConfig {
    pub enabled: bool,
    pub mode: PodmanMode,
    pub users: Vec<String>,
    pub exclude: Vec<String>,
    pub health_timeout: u64,
    pub settle: u64,
    pub prune_dangling: bool,
}

impl Default for PodmanConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: PodmanMode::Managed,
            users: Vec::new(),
            exclude: Vec::new(),
            health_timeout: 180,
            settle: 15,
            prune_dangling: true,
        }
    }
}

impl PodmanConfig {
    pub fn validate(&self) -> AppResult<()> {
        for user in &self.users {
            if !host::valid_username(user) || user == "root" {
                return Err(Error::invalid(
                    "podman.users must contain valid non-root Linux usernames",
                ));
            }
        }
        for id in &self.exclude {
            if !valid_unit_id(id) {
                return Err(Error::invalid(
                    "podman.exclude entries must be valid unit IDs (root/<name> or <user>/<name>)",
                ));
            }
        }
        if self.settle == 0 || self.settle >= self.health_timeout || self.health_timeout > 1800 {
            return Err(Error::invalid(
                "Invalid Podman health_timeout or settle settings",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Args)]
pub struct PolicyArgs {
    /// Check remote images without pulling or restarting.
    #[arg(long, conflicts_with = "auto_update")]
    check_only: bool,
    /// Authorize automatic image pulls, restarts, and rollback.
    #[arg(long)]
    auto_update: bool,
    /// Enable or disable cycle health monitoring.
    #[arg(long)]
    watch: Option<bool>,
    /// Send unit events to the configured webhook.
    #[arg(long)]
    notify: Option<bool>,
    /// Refresh recorded Quadlet config hash and image tag after deliberate edits.
    #[arg(long)]
    refresh_config: bool,
}

#[derive(Debug, Subcommand)]
pub enum PodmanAction {
    /// Inspect an enrolled or discovered Podman Quadlet by unit ID.
    Show {
        #[arg(help = "Unit ID from foreman podman units (root/<name> or <user>/<name>)")]
        id: String,
    },
    /// Enroll a discovered Podman Quadlet without restarting it.
    #[command(
        after_help = "Example\n  sudo foreman podman unit enroll operator/caddy --auto-update"
    )]
    Enroll {
        #[arg(help = "Unit ID from foreman podman units (root/<name> or <user>/<name>)")]
        id: String,
        /// Check images without pulling or restarting (default).
        #[arg(long, conflicts_with = "auto_update")]
        check_only: bool,
        /// Authorize automatic pulls, restarts, and image-ID rollback.
        #[arg(long)]
        auto_update: bool,
    },
    /// Configure update policy, monitoring, or refresh recorded Quadlet drift state.
    Policy {
        #[arg(help = "Unit ID from foreman podman units")]
        id: String,
        #[command(flatten)]
        options: PolicyArgs,
    },
    /// Enable maintenance for an enrolled Quadlet.
    Enable {
        #[arg(help = "Unit ID from foreman podman units")]
        id: String,
    },
    /// Pause maintenance for an enrolled Quadlet.
    Disable {
        #[arg(help = "Unit ID from foreman podman units")]
        id: String,
    },
    /// Clear a remembered candidate failure after verifying rollback recovery.
    Retry {
        #[arg(help = "Unit ID from foreman podman units")]
        id: String,
    },
    /// Remove enrollment while leaving Quadlet files, containers, and images untouched.
    Unenroll {
        #[arg(help = "Unit ID from foreman podman units")]
        id: String,
    },
}

impl PodmanAction {
    pub fn lock_immediately(&self) -> bool {
        !matches!(self, Self::Show { .. })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Enrollment {
    pub schema_version: u32,
    pub id: String,
    pub scope: String,
    pub name: String,
    pub quadlet_path: PathBuf,
    pub recorded_image: String,
    pub recorded_hash: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub auto_update: bool,
    #[serde(default = "yes")]
    pub watch: bool,
    #[serde(default = "yes")]
    pub notify: bool,
    #[serde(default)]
    pub warn_on_config_drift: bool,
}

fn yes() -> bool {
    true
}

#[derive(Serialize, JsonSchema)]
pub struct UnitList {
    pub schema_version: u32,
    pub mode: PodmanMode,
    pub units: Vec<UnitStatus>,
    pub discovery_error: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct UnitStatus {
    pub id: String,
    pub scope: String,
    pub name: String,
    pub service_unit: String,
    pub container_name: String,
    pub quadlet_path: Option<PathBuf>,
    pub image: Option<String>,
    pub local_image: bool,
    pub auto_update_label: Option<String>,
    pub mode: &'static str,
    pub update_policy: &'static str,
    pub enrolled: bool,
    pub enabled: bool,
    pub monitoring: bool,
    pub health: String,
    pub eligibility: &'static str,
    pub reason: Option<String>,
    pub warnings: Vec<String>,
    pub last_checked: Option<DateTime<Utc>>,
    pub last_result: Option<UnitResult>,
    pub recovery_pending: bool,
}

impl UnitStatus {
    pub fn needs_attention(&self) -> bool {
        self.recovery_pending
            || (self.monitoring && matches!(self.health.as_str(), "degraded" | "down"))
            || !self.warnings.is_empty()
            || !matches!(
                self.eligibility,
                "eligible" | "not_enrolled" | "paused" | "excluded" | "disabled" | "auto_update"
            )
            || self.last_result.as_ref().is_some_and(|r| {
                !matches!(
                    r.outcome.as_str(),
                    "current" | "updated" | "would_change" | "available" | "paused" | "excluded"
                )
            })
    }
}

pub struct Inspection {
    pub unit: UnitStatus,
    pub discovery_error: Option<String>,
    pub recorded_image: Option<String>,
    pub has_health_cmd: bool,
    pub notify: Option<bool>,
    pub holds: Vec<Hold>,
    pub recovery: Option<Recovery>,
    pub failed_candidate: Option<String>,
}

pub fn available() -> bool {
    process::available("podman")
}

fn enrollments_root(ctx: &Context<'_>) -> PathBuf {
    ctx.paths.config_dir.join("podman.d")
}

fn enrollment_path(ctx: &Context<'_>, id: &UnitId) -> PathBuf {
    enrollments_root(ctx)
        .join(id.scope.label())
        .join(format!("{}.toml", id.name))
}

pub fn has_enrollments(ctx: &Context<'_>) -> AppResult<bool> {
    Ok(!all_enrollments(ctx)?.is_empty())
}

pub(super) fn get(ctx: &Context<'_>, id: &UnitId) -> AppResult<Option<Enrollment>> {
    let path = enrollment_path(ctx, id);
    if !path.exists() {
        return Ok(None);
    }
    if crate::is_root() {
        store::trusted_file(&path)?;
    }
    let Some(contents) = store::read(&path)? else {
        return Ok(None);
    };
    let enrollment: Enrollment = toml::from_str(&contents)
        .map_err(|_| Error::invalid(format!("Invalid Podman enrollment {}", path.display())))?;
    if enrollment.schema_version != SCHEMA_VERSION || enrollment.id != id.display() {
        return Err(Error::invalid(format!(
            "Podman enrollment {} has an unsupported identity or schema",
            path.display()
        )));
    }
    Ok(Some(enrollment))
}

pub(super) fn all_enrollments(ctx: &Context<'_>) -> AppResult<BTreeMap<UnitId, Enrollment>> {
    let root = enrollments_root(ctx);
    let scopes = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error.into()),
    };
    let mut map = BTreeMap::new();
    for scope_entry in scopes {
        let scope_path = scope_entry?.path();
        if !scope_path.is_dir() {
            continue;
        }
        let Some(scope_name) = scope_path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        for file_entry in fs::read_dir(&scope_path)? {
            let file_path = file_entry?.path();
            if file_path.extension().and_then(|e| e.to_str()) != Some("toml") {
                continue;
            }
            let Some(stem) = file_path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let id = UnitId::parse(&format!("{scope_name}/{stem}"))?;
            if let Some(enrollment) = get(ctx, &id)? {
                map.insert(id, enrollment);
            }
        }
    }
    Ok(map)
}

fn lingering_users() -> Vec<String> {
    let Ok(entries) = fs::read_dir(LINGER_DIR) else {
        return Vec::new();
    };
    let mut users = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if host::valid_username(&name) && name != "root" {
            users.push(name);
        }
    }
    users.sort();
    users
}

pub(super) fn configured_or_lingering_users(ctx: &Context<'_>) -> Vec<String> {
    if !ctx.config.podman.users.is_empty() {
        return ctx.config.podman.users.clone();
    }
    lingering_users()
        .into_iter()
        .filter(|user| {
            let scope = Scope::Rootless(user.clone());
            scope
                .dir()
                .is_some_and(|dir| !quadlet::discover_in_dir(&scope, &dir).is_empty())
        })
        .collect()
}

fn discovery_users(ctx: &Context<'_>) -> Vec<String> {
    let mut users = BTreeSet::new();
    for user in &ctx.config.podman.users {
        users.insert(user.clone());
    }
    for user in ctx.config.reboot.watch_user_services.keys() {
        if user != "root" {
            users.insert(user.clone());
        }
    }
    for user in lingering_users() {
        users.insert(user);
    }
    if !crate::is_root()
        && let Ok(current) = std::env::var("USER")
        && host::valid_username(&current)
        && current != "root"
    {
        users.insert(current);
    }
    users.into_iter().collect()
}

pub fn storage_paths(ctx: &Context<'_>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let rootful = PathBuf::from(ROOTFUL_STORAGE);
    if rootful.exists() {
        paths.push(rootful);
    }
    let mut users = BTreeSet::new();
    for user in discovery_users(ctx) {
        users.insert(user);
    }
    if let Ok(enrollments) = all_enrollments(ctx) {
        for id in enrollments.keys() {
            if let Scope::Rootless(user) = &id.scope {
                users.insert(user.clone());
            }
        }
    }
    for user in users {
        if let Some(info) = host::lookup_user(&user) {
            let storage = info.home.join(".local/share/containers/storage");
            if storage.exists() {
                paths.push(storage);
            }
        }
    }
    paths
}

fn discover_all(ctx: &Context<'_>) -> BTreeMap<UnitId, quadlet::Quadlet> {
    let mut discovered = BTreeMap::new();
    for q in quadlet::discover_in_dir(&Scope::Rootful, Path::new(quadlet::ROOTFUL_DIR)) {
        discovered.insert(q.id.clone(), q);
    }
    for user in discovery_users(ctx) {
        let scope = Scope::Rootless(user);
        if let Some(dir) = scope.dir() {
            for q in quadlet::discover_in_dir(&scope, &dir) {
                discovered.insert(q.id.clone(), q);
            }
        }
    }
    discovered
}

pub fn list(ctx: &Context<'_>) -> AppResult<UnitList> {
    let enrollments = all_enrollments(ctx)?;
    let discovered = discover_all(ctx);
    let ids: BTreeSet<UnitId> = enrollments
        .keys()
        .cloned()
        .chain(discovered.keys().cloned())
        .collect();
    let module_disabled = !ctx.module_enabled("podman") || !ctx.config.podman.enabled;
    let podman_available = available();
    let discovery_error = (!podman_available).then(|| "Podman is not available on PATH".to_owned());
    let mut units = Vec::new();

    for id in ids {
        let id_str = id.display();
        let enrollment = enrollments.get(&id);
        let quadlet = discovered.get(&id);
        let state = update::load(ctx, &id)?;
        let recovery_pending = state.recovery.is_some();

        let (health, container, runtime_warning) = if !podman_available {
            ("unknown".to_owned(), None, None)
        } else {
            match exec::Runner::for_scope(&id.scope) {
                Ok(runner) => {
                    let service = id.service_unit();
                    let container_name = quadlet
                        .map(|q| q.container_name.as_str())
                        .unwrap_or(&id.name);
                    let active = runner.unit_active(&service).unwrap_or(false);
                    match runner.inspect_container(container_name) {
                        Ok(container) => {
                            let health =
                                update::observe_health(active, container.as_ref()).to_owned();
                            (health, container, None)
                        }
                        Err(error) => ("unknown".to_owned(), None, Some(error.message)),
                    }
                }
                Err(error) => ("unknown".to_owned(), None, Some(error.message)),
            }
        };

        let mut warnings = Vec::new();
        if let Some(warn) = runtime_warning {
            warnings.push(warn);
        }

        let (eligibility, reason) = if ctx.config.podman.exclude.contains(&id_str) {
            ("excluded", Some("Explicit Podman exclusion".into()))
        } else if module_disabled {
            ("disabled", Some("Podman module is disabled".into()))
        } else if ctx.config.podman.mode == PodmanMode::AutoUpdate {
            if quadlet.and_then(|q| q.auto_update.as_deref()).is_some() {
                (
                    "auto_update",
                    Some("Managed via podman auto-update mode".into()),
                )
            } else {
                (
                    "not_enrolled",
                    Some("No AutoUpdate= label for podman auto-update mode".into()),
                )
            }
        } else if let Some(enrollment) = enrollment {
            if !enrollment.enabled {
                ("paused", Some("Unit maintenance is paused".into()))
            } else if recovery_pending {
                (
                    "recovery_pending",
                    Some("Verify rollback recovery before retrying".into()),
                )
            } else if let Some(quadlet) = quadlet {
                match update::check_drift(enrollment, quadlet, container.as_ref()) {
                    Ok(Some(warn)) => {
                        warnings.push(warn);
                        ("eligible", None)
                    }
                    Ok(None) => ("eligible", None),
                    Err(drift) => ("config_drift", Some(drift)),
                }
            } else {
                (
                    "missing",
                    Some(format!(
                        "Quadlet file {} is missing",
                        enrollment.quadlet_path.display()
                    )),
                )
            }
        } else {
            (
                "not_enrolled",
                Some("Explicit enrollment is required".into()),
            )
        };

        let mode = if ctx.config.podman.mode == PodmanMode::AutoUpdate
            && quadlet.and_then(|q| q.auto_update.as_deref()).is_some()
        {
            "auto_update"
        } else if enrollment.is_some() {
            "enrolled"
        } else {
            "unenrolled"
        };

        let update_policy = if ctx.config.podman.mode == PodmanMode::AutoUpdate {
            "auto_update"
        } else if let Some(enrollment) = enrollment {
            if quadlet.is_some_and(quadlet::Quadlet::is_local) {
                "local_only"
            } else if enrollment.auto_update {
                "automatic"
            } else {
                "check_only"
            }
        } else {
            "none"
        };

        units.push(UnitStatus {
            id: id_str,
            scope: id.scope.label().to_owned(),
            name: id.name.clone(),
            service_unit: id.service_unit(),
            container_name: quadlet
                .map(|q| q.container_name.clone())
                .unwrap_or_else(|| format!("systemd-{}", id.name)),
            quadlet_path: quadlet
                .map(|q| q.path.clone())
                .or_else(|| enrollment.map(|e| e.quadlet_path.clone())),
            image: quadlet
                .and_then(|q| q.image.clone())
                .or_else(|| enrollment.map(|e| e.recorded_image.clone())),
            local_image: quadlet.is_some_and(quadlet::Quadlet::is_local),
            auto_update_label: quadlet.and_then(|q| q.auto_update.clone()),
            mode,
            update_policy,
            enrolled: enrollment.is_some(),
            enabled: enrollment.is_some_and(|e| e.enabled),
            monitoring: enrollment.is_some_and(|e| {
                e.enabled && e.watch && !matches!(eligibility, "excluded" | "disabled")
            }),
            health,
            eligibility,
            reason,
            warnings,
            last_checked: state.checked_at,
            last_result: state.last_result,
            recovery_pending,
        });
    }

    Ok(UnitList {
        schema_version: SCHEMA_VERSION,
        mode: ctx.config.podman.mode,
        units,
        discovery_error,
    })
}

pub fn inspect(ctx: &Context<'_>, raw_id: &str) -> AppResult<Inspection> {
    let id = UnitId::parse(raw_id)?;
    let enrollment = get(ctx, &id)?;
    let quadlet = quadlet::read_unit(&id).ok().flatten();
    let inventory = list(ctx)?;
    let unit = inventory
        .units
        .into_iter()
        .find(|u| u.id == raw_id)
        .ok_or_else(|| {
            Error::invalid(format!(
                "Unknown Podman unit ID {raw_id}. List units with foreman podman units"
            ))
        })?;
    let state = update::load(ctx, &id)?;
    Ok(Inspection {
        unit,
        discovery_error: inventory.discovery_error,
        recorded_image: enrollment.as_ref().map(|e| e.recorded_image.clone()),
        has_health_cmd: quadlet.is_some_and(|q| q.has_health_cmd),
        notify: enrollment.map(|e| e.notify),
        holds: state.holds,
        recovery: state.recovery,
        failed_candidate: state.failed_candidate,
    })
}

fn write_enrollment(ctx: &Context<'_>, id: &UnitId, enrollment: &Enrollment) -> AppResult<()> {
    let text = toml::to_string_pretty(enrollment)
        .map_err(|_| Error::failed("Cannot encode Podman enrollment"))?;
    store::atomic_write(&enrollment_path(ctx, id), text.as_bytes(), 0o644)
}

fn enroll(ctx: &Context<'_>, raw_id: &str, auto_update: bool) -> AppResult<Report> {
    let id = UnitId::parse(raw_id)?;
    let quadlet = quadlet::read_unit(&id)?.ok_or_else(|| {
        Error::invalid(format!(
            "Quadlet {} not found. List units with foreman podman units",
            id.display()
        ))
    })?;
    let image = quadlet.image.clone().ok_or_else(|| {
        Error::blocked(format!(
            "Quadlet {} does not declare an Image= reference",
            id.display()
        ))
    })?;
    let enrollment = Enrollment {
        schema_version: SCHEMA_VERSION,
        id: id.display(),
        scope: id.scope.label().to_owned(),
        name: id.name.clone(),
        quadlet_path: quadlet.path.clone(),
        recorded_image: image.clone(),
        recorded_hash: quadlet.config_hash.clone(),
        enabled: true,
        auto_update: auto_update && !quadlet.is_local(),
        watch: true,
        notify: true,
        warn_on_config_drift: false,
    };
    write_enrollment(ctx, &id, &enrollment)?;
    let mut report = Report::new(
        Outcome::Completed,
        format!(
            "Enrolled Podman Quadlet {} ({})",
            id.display(),
            if quadlet.is_local() {
                "local image · health monitoring only"
            } else if enrollment.auto_update {
                "automatic updates"
            } else {
                "check only"
            }
        ),
    )
    .detail(serde_json::json!({
        "unit": id.display(),
        "quadlet_path": quadlet.path,
        "image": image,
        "local_image": quadlet.is_local(),
    }));
    if auto_update && quadlet.is_local() {
        report.warnings.push(
            "Image uses localhost/; Foreman monitors running/health state and skips remote registry pulls".into(),
        );
    }
    Ok(report)
}

fn set_enabled(ctx: &Context<'_>, raw_id: &str, enabled: bool) -> AppResult<Report> {
    let id = UnitId::parse(raw_id)?;
    let mut enrollment = get(ctx, &id)?
        .ok_or_else(|| Error::invalid(format!("Unknown enrolled Podman unit ID {raw_id}")))?;
    enrollment.enabled = enabled;
    write_enrollment(ctx, &id, &enrollment)?;
    Ok(Report::new(
        Outcome::Completed,
        format!(
            "{} Podman Quadlet {}",
            if enabled { "Enabled" } else { "Paused" },
            id.display()
        ),
    ))
}

fn update_policy(ctx: &Context<'_>, raw_id: &str, options: PolicyArgs) -> AppResult<Report> {
    let id = UnitId::parse(raw_id)?;
    let mut enrollment = get(ctx, &id)?
        .ok_or_else(|| Error::invalid(format!("Unknown enrolled Podman unit ID {raw_id}")))?;
    let mut warnings = Vec::new();
    let is_local = quadlet::read_unit(&id)?.is_some_and(|q| q.is_local());
    if options.auto_update {
        if is_local {
            enrollment.auto_update = false;
            warnings.push(
                "Image uses localhost/; Foreman monitors running/health state and skips remote registry pulls".into(),
            );
        } else {
            enrollment.auto_update = true;
        }
    }
    if options.check_only {
        enrollment.auto_update = false;
    }
    if let Some(watch) = options.watch {
        enrollment.watch = watch;
    }
    if let Some(notify) = options.notify {
        enrollment.notify = notify;
    }
    if options.refresh_config {
        let quadlet = quadlet::read_unit(&id)?.ok_or_else(|| {
            Error::blocked(format!("Quadlet file for {} is missing", id.display()))
        })?;
        let image = quadlet.image.ok_or_else(|| {
            Error::blocked(format!("Quadlet {} has no Image= line", id.display()))
        })?;
        enrollment.recorded_hash = quadlet.config_hash;
        enrollment.recorded_image = image;
        enrollment.quadlet_path = quadlet.path;
    }
    write_enrollment(ctx, &id, &enrollment)?;
    let mut report = Report::new(
        Outcome::Completed,
        format!(
            "Saved policy for {} · {} · health checks {} · notifications {}",
            id.display(),
            if is_local {
                "local image · health monitoring only"
            } else if enrollment.auto_update {
                "automatic updates"
            } else {
                "check only"
            },
            enrollment.watch,
            enrollment.notify
        ),
    );
    report.warnings = warnings;
    Ok(report)
}

fn unenroll(ctx: &Context<'_>, raw_id: &str) -> AppResult<Report> {
    let id = UnitId::parse(raw_id)?;
    let path = enrollment_path(ctx, &id);
    if !path.exists() {
        return Ok(Report::new(
            Outcome::Unchanged,
            format!("Podman unit {raw_id} is not enrolled"),
        ));
    }
    store::remove(&path)?;
    Ok(Report::new(
        Outcome::Completed,
        format!("Removed Podman enrollment for {raw_id}"),
    ))
}

pub fn command(ctx: &Context<'_>, action: PodmanAction) -> AppResult<Report> {
    match action {
        PodmanAction::Show { .. } => Err(Error::invalid("Expected a Podman enrollment change")),
        PodmanAction::Enroll {
            id,
            check_only: _,
            auto_update,
        } => enroll(ctx, &id, auto_update),
        PodmanAction::Policy { id, options } => update_policy(ctx, &id, options),
        PodmanAction::Enable { id } => set_enabled(ctx, &id, true),
        PodmanAction::Disable { id } => set_enabled(ctx, &id, false),
        PodmanAction::Retry { id } => {
            let parsed = UnitId::parse(&id)?;
            if get(ctx, &parsed)?.is_none() {
                return Err(Error::invalid(format!(
                    "Unknown enrolled Podman unit ID {id}"
                )));
            }
            update::clear_retry(ctx, &parsed)
        }
        PodmanAction::Unenroll { id } => unenroll(ctx, &id),
    }
}

pub fn maintain(ctx: &Context<'_>, target: Option<&str>) -> AppResult<Report> {
    if !ctx.module_enabled("podman") || !ctx.config.podman.enabled {
        return Err(Error::blocked("The Podman provider is not active"));
    }
    match ctx.config.podman.mode {
        PodmanMode::Managed => update::maintain_managed(ctx, target),
        PodmanMode::AutoUpdate => update::maintain_auto_update(ctx, target),
    }
}

pub fn validate_update_state(ctx: &Context<'_>) -> AppResult<()> {
    for id in all_enrollments(ctx)?.keys() {
        if update::load(ctx, id)?.recovery.is_some() {
            return Err(Error::blocked(format!(
                "Resolve Podman rollback recovery for {} before replacing standalone Foreman",
                id.display()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_podman_config_users_excludes_and_timeouts() {
        let valid = PodmanConfig {
            enabled: true,
            mode: PodmanMode::AutoUpdate,
            users: vec!["chromebook".into()],
            exclude: vec!["chromebook/postgres".into()],
            health_timeout: 180,
            settle: 15,
            prune_dangling: true,
        };
        valid.validate().unwrap();

        let bad_user = PodmanConfig {
            users: vec!["root".into()],
            ..Default::default()
        };
        assert!(bad_user.validate().is_err());

        let bad_exclude = PodmanConfig {
            exclude: vec!["no-scope".into()],
            ..Default::default()
        };
        assert!(bad_exclude.validate().is_err());

        let bad_settle = PodmanConfig {
            settle: 180,
            health_timeout: 180,
            ..Default::default()
        };
        assert!(bad_settle.validate().is_err());
    }
}
