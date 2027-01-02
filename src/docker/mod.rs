mod audit;
mod engine;
mod health;
mod input;
mod migration;
mod update;
use chrono::{DateTime, Utc};
pub(crate) use health::Health;
use health::Policy;
pub(crate) use migration::guard;

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
};

use clap::Subcommand;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use self::engine::{Container, Engine};
use crate::{AppResult, Context, Error, Outcome, Report, store};

const SCHEMA_VERSION: u32 = 1;

impl DockerAction {
    pub fn lock_immediately(&self) -> bool {
        !matches!(
            self,
            Self::Show { .. }
                | Self::Audit { .. }
                | Self::Health { .. }
                | Self::Migrate(_)
                | Self::Rollback { .. }
        )
    }
}
fn default_root(path: &Path) -> bool {
    path == Path::new("/srv/foreman")
}

#[derive(Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct DockerConfig {
    pub enabled: bool,
    #[serde(skip_serializing_if = "default_root")]
    pub managed_root: PathBuf,
    pub exclude: Vec<String>,
    pub allow_databases: Vec<String>,
    pub allow_user_owned_projects: Vec<String>,
    pub registry_config: Option<PathBuf>,
    pub health_timeout: u64,
    pub settle: u64,
    pub boot_settle: u64,
    pub prune_dangling: bool,
    pub prune_tagged_days: u64,
}

impl Default for DockerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            managed_root: "/srv/foreman".into(),
            exclude: vec![],
            allow_databases: vec![],
            allow_user_owned_projects: vec![],
            registry_config: None,
            health_timeout: 180,
            settle: 15,
            boot_settle: 60,
            prune_dangling: true,
            prune_tagged_days: 0,
        }
    }
}

impl DockerConfig {
    pub fn validate(&self) -> AppResult<()> {
        if !self.managed_root.is_absolute()
            || self.managed_root == Path::new("/")
            || input::absolute(Path::new("/"), &self.managed_root)? != self.managed_root
        {
            return Err(Error::invalid(
                "compose.managed_root must be an absolute dedicated directory",
            ));
        }
        for project in &self.allow_user_owned_projects {
            checked_id(project)?;
        }
        if self.settle == 0
            || self.settle >= self.health_timeout
            || self.health_timeout > 1800
            || self.boot_settle > 600
            || self.prune_tagged_days > 36500
        {
            return Err(Error::invalid(
                "Invalid Compose health, settle, or pruning settings",
            ));
        }
        if let Some(directory) = &self.registry_config {
            input::absolute(Path::new("/"), directory)?;
            if !directory.is_absolute() {
                return Err(Error::invalid("compose.registry_config must be absolute"));
            }
        }
        Ok(())
    }
}

#[derive(Debug, clap::Args)]
pub struct PolicyArgs {
    /// Compare images without pulling, recreating or pruning.
    #[arg(long, conflicts_with = "auto_update")]
    check_only: bool,
    /// Authorise trusted Compose updates.
    #[arg(long)]
    auto_update: bool,
    /// Enable or disable cycle monitoring.
    #[arg(long)]
    watch: Option<bool>,
    /// Send stack notifications to the configured webhook.
    #[arg(long)]
    notify: Option<bool>,
    /// Record the live service counts again.
    #[arg(long)]
    refresh_expected: bool,
    /// Set an expected replica count.
    #[arg(long, value_name = "SERVICE=COUNT")]
    expect: Vec<String>,
    /// Ignore a deliberately inactive service.
    #[arg(long, value_name = "SERVICE")]
    ignore: Vec<String>,
}

#[derive(Debug, Subcommand)]
pub enum DockerAction {
    /// Review a project and migrate its deployment to protected storage.
    Migrate(migration::Options),
    /// Inspect local Compose risks without changing the project.
    Audit { id: String },
    /// Check live services and expected replicas without updating.
    Health { id: String },
    /// Configure monitoring, notifications and image updates.
    Policy {
        id: String,
        #[command(flatten)]
        options: PolicyArgs,
    },
    /// Review and restore the last pre-migration deployment.
    Rollback {
        id: String,
        #[arg(long, help = "Confirm by repeating the stack ID")]
        confirm: Option<String>,
    },
    /// Enroll a local Compose project without changing its containers.
    #[command(
        after_help = "Example\n  sudo foreman docker stack enroll /srv/web/compose.yaml --project web"
    )]
    Enroll {
        /// Compare images without deploying (default).
        #[arg(long, conflicts_with = "auto_update")]
        check_only: bool,
        /// Authorise automatic updates after input trust checks.
        #[arg(long)]
        auto_update: bool,
        /// Primary Compose file of the running project.
        file: PathBuf,
        /// Add an override Compose file. Repeat in deployment order.
        #[arg(long = "file")]
        overrides: Vec<PathBuf>,
        /// Match an explicitly named Compose project.
        #[arg(long)]
        project: Option<String>,
        /// Match the project directory used at deployment.
        #[arg(long, value_name = "DIR")]
        project_directory: Option<PathBuf>,
        /// Use this file for Compose interpolation.
        #[arg(long)]
        env_file: Option<PathBuf>,
        /// Activate a Compose profile. Repeat for additional profiles.
        #[arg(long = "profile")]
        profiles: Vec<String>,
    },
    /// Inspect an enrolled or discovered stack by stack ID.
    Show {
        #[arg(help = "Stack ID from foreman docker stacks")]
        id: String,
    },
    /// Enable maintenance for an enrolled project.
    Enable {
        #[arg(help = "Stack ID from foreman docker stacks")]
        id: String,
    },
    /// Pause maintenance for an enrolled project.
    Disable {
        #[arg(help = "Stack ID from foreman docker stacks")]
        id: String,
    },
    /// Clear a remembered image failure after any rollback recovery is verified.
    Retry {
        #[arg(help = "Stack ID from foreman docker stacks")]
        id: String,
    },
    /// Remove enrollment while retaining containers, images, volumes, and history.
    Unenroll {
        #[arg(help = "Stack ID from foreman docker stacks")]
        id: String,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    schema_version: u32,
    project: String,
    workdir: PathBuf,
    files: Vec<PathBuf>,
    env_file: Option<PathBuf>,
    #[serde(default)]
    profiles: Vec<String>,
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default)]
    warn_on_config_drift: bool,
    registry_config: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    observed_inputs: Vec<input::TrustedInput>,
    #[serde(default)]
    policy: Policy,
    #[serde(skip)]
    relax_input_ownership: bool,
}

fn yes() -> bool {
    true
}

impl Enrollment {
    fn apply_input_policy(&mut self, ctx: &Context<'_>) {
        self.relax_input_ownership = !self.policy.managed
            && self.policy.auto_update
            && ctx
                .config
                .compose
                .allow_user_owned_projects
                .contains(&self.project);
    }

    fn input_warning(&self) -> Option<String> {
        self.relax_input_ownership.then(|| format!(
            "{} allows user-owned or writable Compose inputs. Anyone who can edit or replace them can influence root Docker maintenance.",
            self.project
        ))
    }

    fn compose_args<'a, const N: usize>(&'a self, args: [&'a str; N]) -> Vec<&'a str> {
        let mut base = vec![
            "compose",
            "--ansi",
            "never",
            "--project-directory",
            self.workdir.to_str().unwrap_or(""),
            "--env-file",
            self.env_file
                .as_deref()
                .and_then(Path::to_str)
                .unwrap_or("/dev/null"),
        ];
        if !self.project.is_empty() {
            base.extend(["--project-name", &self.project]);
        }
        for file in &self.files {
            base.extend(["--file", file.to_str().unwrap_or("")]);
        }
        for profile in &self.profiles {
            base.extend(["--profile", profile]);
        }
        base.extend(args);
        base
    }

    fn matches(&self, containers: &[Container]) -> bool {
        containers.iter().all(|container| {
            container.project() == Some(&self.project)
                && container.workdir() == Some(&self.workdir)
                && container.files().as_ref() == Some(&self.files)
        })
    }

    fn registry<'a>(&'a self, ctx: &'a Context<'_>) -> Option<&'a Path> {
        self.registry_config
            .as_deref()
            .or(ctx.config.compose.registry_config.as_deref())
    }
}

#[derive(Serialize, JsonSchema)]
pub struct StackList {
    pub schema_version: u32,
    pub stacks: Vec<StackStatus>,
    pub discovery_error: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct StackStatus {
    pub(crate) id: String,
    pub(crate) project: String,
    pub(crate) workdir: Option<PathBuf>,
    pub(crate) files: Vec<PathBuf>,
    pub(crate) services: Vec<String>,
    pub(crate) mode: &'static str,
    pub(crate) update_policy: &'static str,
    pub(crate) monitoring: bool,
    pub(crate) notifications: bool,
    pub(crate) ignored_services: BTreeSet<String>,
    pub(crate) migration_pending: bool,
    pub(crate) health: Health,
    pub(crate) last_checked: Option<DateTime<Utc>>,
    pub(crate) audit: Vec<audit::Finding>,
    pub(crate) enrolled: bool,
    pub(crate) enabled: bool,
    pub(crate) migration_candidate: bool,
    pub(crate) enroll_command: Option<Vec<String>>,
    pub(crate) eligibility: &'static str,
    pub(crate) reason: Option<String>,
    pub(crate) warnings: Vec<String>,
    pub(crate) last_result: Option<update::StackResult>,
    pub(crate) recovery_pending: bool,
}

impl StackStatus {
    /// Shared by status, the human table and filtered JSON.
    pub fn needs_attention(&self) -> bool {
        self.recovery_pending
            || (self.monitoring && self.health.unhealthy())
            || !self.warnings.is_empty()
            || !matches!(
                self.eligibility,
                "eligible"
                    | "not_enrolled"
                    | "external"
                    | "paused"
                    | "excluded"
                    | "stopped"
                    | "disabled"
            )
            || self.last_result.as_ref().is_some_and(|r| {
                !matches!(
                    r.outcome.as_str(),
                    "current"
                        | "updated"
                        | "would_change"
                        | "available"
                        | "paused"
                        | "stopped"
                        | "excluded"
                        | "disabled"
                )
            })
    }
}

pub fn valid_project_name(id: &str) -> bool {
    input::project_name(id)
}

fn checked_id(id: &str) -> AppResult<()> {
    if !valid_project_name(id) {
        return Err(Error::invalid("Invalid Docker stack ID"));
    }
    Ok(())
}

fn enrollments_dir(ctx: &Context) -> PathBuf {
    ctx.paths.config_dir.join("stacks.d")
}

fn enrollment_path(ctx: &Context, id: &str) -> PathBuf {
    enrollments_dir(ctx).join(format!("{id}.toml"))
}

fn get(ctx: &Context, id: &str) -> AppResult<Option<Enrollment>> {
    checked_id(id)?;
    let path = enrollment_path(ctx, id);
    if !input::exists(&path)? {
        return Ok(None);
    }
    input::trusted(&path, false)?;
    let contents =
        store::read(&path)?.ok_or_else(|| Error::failed("Docker enrollment disappeared"))?;
    let mut enrollment: Enrollment = toml::from_str(&contents)
        .map_err(|_| Error::invalid(format!("Invalid Docker enrollment {}", path.display())))?;
    if enrollment.project != id || enrollment.schema_version != SCHEMA_VERSION {
        return Err(Error::invalid(format!(
            "Docker enrollment {} has an unsupported identity or schema",
            path.display()
        )));
    }
    input::validate_options(&enrollment)?;
    enrollment.policy.validate()?;
    if enrollment.policy.managed
        && (enrollment.workdir != ctx.config.compose.managed_root.join(id)
            || enrollment.warn_on_config_drift)
    {
        return Err(Error::blocked("Managed stack path or drift policy changed"));
    }
    enrollment.apply_input_policy(ctx);
    Ok(Some(enrollment))
}

fn all(ctx: &Context) -> AppResult<BTreeMap<String, Enrollment>> {
    let directory = enrollments_dir(ctx);
    if !input::exists(&directory)? {
        return Ok(BTreeMap::new());
    }
    input::trusted(&directory, true)?;
    let mut all = BTreeMap::new();
    for file in fs::read_dir(directory)? {
        let path = file?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "toml")
        {
            let name = path
                .file_stem()
                .and_then(|name| name.to_str())
                .ok_or_else(|| Error::invalid("Invalid Docker enrollment filename"))?;
            if let Some(enrollment) = get(ctx, name)? {
                all.insert(name.to_owned(), enrollment);
            }
        }
    }
    Ok(all)
}

pub fn available() -> bool {
    crate::process::available("docker")
        && Engine::new(None)
            .and_then(|engine| engine.exec(&["compose", "version"], 15))
            .is_ok_and(|output| output.success)
}

pub fn ready() -> bool {
    Engine::new(None)
        .and_then(|engine| engine.exec(&["info", "--format", "{{.ServerVersion}}"], 10))
        .is_ok_and(|output| output.success && !output.stdout.trim().is_empty())
}

fn disabled(ctx: &Context) -> bool {
    !ctx.module_enabled("docker") || !ctx.config.compose.enabled
}

struct Eligibility {
    code: &'static str,
    reason: Option<String>,
}

impl Eligibility {
    fn ready() -> Self {
        Self {
            code: "eligible",
            reason: None,
        }
    }
    fn new(code: &'static str, reason: impl Into<String>) -> Self {
        Self {
            code,
            reason: Some(reason.into()),
        }
    }
}

fn eligibility(
    ctx: &Context,
    id: &str,
    enrollment: Option<&Enrollment>,
    containers: &[Container],
    recovery: bool,
    migration_pending: bool,
    discovery_error: Option<&str>,
) -> Eligibility {
    if migration_pending {
        return Eligibility::new(
            "migration_pending",
            format!("Unfinished migration requires sudo foreman docker stack rollback {id}"),
        );
    }
    let workdir = enrollment
        .map(|enrollment| enrollment.workdir.as_path())
        .or_else(|| containers.first().and_then(Container::workdir));
    let matches = |items: &[String]| {
        items
            .iter()
            .any(|item| item == id || workdir == Some(Path::new(item)))
    };
    if matches(&ctx.config.compose.exclude) || containers.iter().any(Container::excluded) {
        return Eligibility::new("excluded", "Explicit Docker exclusion");
    }
    let Some(enrollment) = enrollment else {
        let local = containers
            .first()
            .and_then(Container::files)
            .is_some_and(|files| {
                files
                    .iter()
                    .all(|file| input::exists(file).unwrap_or(false))
            });
        return if local {
            Eligibility::new("not_enrolled", "Explicit enrollment is required")
        } else {
            Eligibility::new("external", "Compose inputs are unavailable on this host")
        };
    };
    if !enrollment.enabled {
        return Eligibility::new("paused", "Stack maintenance is paused");
    }
    if disabled(ctx) {
        return Eligibility::new("disabled", "Docker module is disabled");
    }
    if recovery {
        return Eligibility::new(
            "recovery_pending",
            "A previous image operation needs operator recovery before it can be retried",
        );
    }
    if enrollment.policy.managed && !crate::is_root() {
        return Eligibility::new("needs_root", "Use sudo to verify protected managed inputs");
    }
    if enrollment.policy.managed
        && let Err(error) = migration::verify_integrity(enrollment)
    {
        return Eligibility::new("config_drift", error.message);
    }
    if enrollment.policy.auto_update
        && let Err(error) = input::audit(enrollment)
    {
        if !crate::is_root() && error.message.contains("Permission denied") {
            return Eligibility::new("needs_root", "Use sudo to verify protected stack inputs");
        }
        return Eligibility::new("untrusted_inputs", error.message);
    }
    if let Some(error) = discovery_error {
        return Eligibility::new("docker_unavailable", error);
    }
    if containers.iter().all(|container| !container.running()) {
        return Eligibility::new("stopped", "There are no running replicas");
    }
    if !enrollment.matches(containers) {
        return Eligibility::new(
            "identity_mismatch",
            "Running Compose labels do not match the enrolled project, workdir and ordered files",
        );
    }
    if enrollment.policy.auto_update
        && !matches(&ctx.config.compose.allow_databases)
        && containers.iter().any(Container::database)
    {
        return Eligibility::new(
            "database",
            "Likely database stack requires an administrator opt-in",
        );
    }
    Eligibility::ready()
}

#[derive(Deserialize)]
struct LegacyState {
    known_stacks: Option<Vec<String>>,
}

fn migration_candidates(ctx: &Context) -> BTreeSet<String> {
    store::read_json::<LegacyState>(&ctx.paths.state_dir.join("state.json"))
        .ok()
        .flatten()
        .and_then(|state| state.known_stacks)
        .unwrap_or_default()
        .into_iter()
        .collect()
}

fn enroll_command(id: &str, workdir: &Path, files: &[PathBuf]) -> Option<Vec<String>> {
    let mut command = vec![
        "sudo".to_owned(),
        "foreman".to_owned(),
        "docker".to_owned(),
        "stack".to_owned(),
        "enroll".to_owned(),
        files.first()?.to_str()?.to_owned(),
        "--project".to_owned(),
        id.to_owned(),
        "--project-directory".to_owned(),
        workdir.to_str()?.to_owned(),
    ];
    for file in &files[1..] {
        command.extend(["--file".to_owned(), file.to_str()?.to_owned()]);
    }
    Some(command)
}

pub fn list(ctx: &Context) -> AppResult<StackList> {
    let enrollments = all(ctx)?;
    let discovered = Engine::new(None)
        .and_then(|engine| engine.containers(None, true, 25))
        .map(|all| {
            let mut map = BTreeMap::<String, Vec<Container>>::new();
            for c in all {
                if let Some(id) = c.project().filter(|s| input::project_name(s)) {
                    map.entry(id.to_owned()).or_default().push(c);
                }
            }
            map.retain(|id, rows| {
                enrollments.contains_key(id) || rows.iter().any(Container::running)
            });
            map
        });
    let (projects, discovery_error) = match discovered {
        Ok(projects) => (projects, None),
        Err(error) => (BTreeMap::new(), Some(error.message)),
    };
    let candidates = migration_candidates(ctx);
    let pending = migration::pending(ctx)?;
    let ids: BTreeSet<_> = enrollments
        .keys()
        .chain(projects.keys())
        .chain(pending.iter())
        .collect();
    let mut stacks = Vec::new();
    for id in ids {
        let enrollment = enrollments.get(id);
        let containers = projects.get(id).map(Vec::as_slice).unwrap_or_default();
        let state = update::load(ctx, id)?;
        let migration_pending = pending.contains(id);
        let mut eligibility = eligibility(
            ctx,
            id,
            enrollment,
            containers,
            state.recovery.is_some(),
            migration_pending,
            discovery_error.as_deref(),
        );
        let mut warnings: Vec<_> = enrollment
            .and_then(Enrollment::input_warning)
            .into_iter()
            .collect();
        if let Some(enrollment) =
            enrollment.filter(|e| eligibility.code == "eligible" && e.policy.auto_update)
        {
            match Engine::new(enrollment.registry(ctx))
                .and_then(|engine| update::check_drift(&engine, enrollment, containers))
            {
                Ok(warning) => {
                    warnings.extend(warning);
                }
                Err(error) => {
                    if !crate::is_root() && error.message.contains("Permission denied") {
                        eligibility = Eligibility::new(
                            "needs_root",
                            "Use sudo to verify protected stack inputs or registry configuration",
                        );
                    } else {
                        eligibility = Eligibility::new("config_drift", error.message);
                    }
                }
            }
        }
        let workdir = enrollment
            .map(|enrollment| enrollment.workdir.clone())
            .or_else(|| {
                containers
                    .first()
                    .and_then(Container::workdir)
                    .map(Path::to_owned)
            });
        let files = enrollment
            .map(|enrollment| enrollment.files.clone())
            .or_else(|| containers.first().and_then(Container::files))
            .unwrap_or_default();
        let migration_candidate = enrollment.is_none() && candidates.contains(id);
        let enroll_command = if enrollment.is_none() && eligibility.code == "not_enrolled" {
            workdir
                .as_deref()
                .and_then(|workdir| enroll_command(id, workdir, &files))
        } else {
            None
        };
        let mut policy = enrollment.map(|e| e.policy.clone()).unwrap_or_default();
        if enrollment.is_some() {
            health::restore(&mut policy, state.last_health.as_ref());
        }
        let health = health::observe(&policy, containers, discovery_error.is_some());
        let audit = if crate::is_root() {
            audit::summary(
                &files,
                workdir.as_deref(),
                enrollment.and_then(|e| e.env_file.as_deref()),
            )
        } else {
            vec![]
        };
        stacks.push(StackStatus {
            mode: if enrollment.is_none() {
                "unenrolled"
            } else if policy.managed {
                "managed"
            } else {
                "enrolled"
            },
            update_policy: if enrollment.is_none() {
                "none"
            } else if policy.auto_update {
                "automatic"
            } else {
                "check_only"
            },
            notifications: enrollment.is_some() && policy.notify,
            ignored_services: policy.ignore.clone(),
            migration_pending,
            monitoring: enrollment.is_some_and(|e| {
                e.enabled && policy.watch && !matches!(eligibility.code, "excluded" | "disabled")
            }),
            health,
            audit,
            last_checked: enrollment.and(state.checked_at),
            id: id.clone(),
            project: id.clone(),
            workdir,
            files,
            services: containers
                .iter()
                .filter_map(Container::service)
                .map(str::to_owned)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            enrolled: enrollment.is_some(),
            enabled: enrollment.is_some_and(|enrollment| enrollment.enabled),
            migration_candidate,
            enroll_command,
            eligibility: eligibility.code,
            reason: eligibility.reason,
            warnings,
            last_result: enrollment.and(state.last_result),
            recovery_pending: state.recovery.is_some() || migration_pending,
        });
    }
    Ok(StackList {
        schema_version: SCHEMA_VERSION,
        stacks,
        discovery_error,
    })
}

pub struct Inspection {
    pub stack: StackStatus,
    pub profiles: Vec<String>,
    pub env_file: Option<PathBuf>,
    pub trusted_inputs: Vec<input::TrustedInput>,
    pub holds: Vec<update::Hold>,
    pub recovery: Option<update::Recovery>,
    pub discovery_error: Option<String>,
}

pub fn inspect(ctx: &Context, id: &str) -> AppResult<Inspection> {
    let enrollment = get(ctx, id)?;
    let inventory = list(ctx)?;
    let stack = inventory
        .stacks
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| match &inventory.discovery_error {
            Some(reason) => Error::failed(format!("Cannot inspect {id}. {reason}")),
            None => Error::invalid(format!(
                "Unknown stack ID {id}. List projects with foreman docker stacks"
            )),
        })?;
    let trusted_inputs = enrollment
        .as_ref()
        .filter(|e| e.policy.auto_update)
        .and_then(|e| input::audit(e).ok());
    let state = update::load(ctx, id)?;
    Ok(Inspection {
        stack,
        discovery_error: inventory.discovery_error,
        profiles: enrollment
            .as_ref()
            .map(|e| e.profiles.clone())
            .unwrap_or_default(),
        env_file: enrollment.and_then(|e| e.env_file),
        trusted_inputs: trusted_inputs.unwrap_or_default(),
        recovery: state.recovery,
        holds: state.holds,
    })
}

pub fn command(ctx: &Context, action: DockerAction) -> AppResult<Report> {
    match action {
        DockerAction::Migrate(opts) => migration::walk(ctx, opts),
        DockerAction::Rollback { id, confirm } => migration::rollback(ctx, &id, confirm),
        DockerAction::Policy { id, options } => health::policy(ctx, &id, options),
        DockerAction::Health { id } => health::check(ctx, &id),
        DockerAction::Audit { id } => audit::show(ctx, &id),
        DockerAction::Enroll {
            auto_update,
            check_only,
            file,
            overrides,
            project,
            project_directory,
            env_file,
            profiles,
        } => enroll(
            ctx,
            file,
            overrides,
            project,
            project_directory,
            env_file,
            profiles,
            auto_update,
            check_only,
        ),
        DockerAction::Show { .. } => Err(Error::invalid("Expected a Docker enrollment change")),
        DockerAction::Enable { id } => set_enabled(ctx, &id, true),
        DockerAction::Disable { id } => set_enabled(ctx, &id, false),
        DockerAction::Retry { id } => {
            let enrollment = get(ctx, &id)?
                .ok_or_else(|| Error::invalid(format!("Unknown enrolled Docker stack {id}")))?;
            update::retry(ctx, &enrollment)
        }
        DockerAction::Unenroll { id } => {
            get(ctx, &id)?
                .ok_or_else(|| Error::invalid(format!("Unknown enrolled Docker stack {id}")))?;
            if migration::pending(ctx)?.contains(&id) {
                return Err(Error::blocked(format!(
                    "Resolve the pending migration for {id} with sudo foreman docker stack rollback {id} before unenrolling"
                )));
            }
            if update::has_recovery(ctx, &id)? {
                return Err(Error::blocked(format!(
                    "Resolve pending rollback recovery for {id} with sudo foreman docker stack retry {id} before unenrolling"
                )));
            }
            store::remove(&enrollment_path(ctx, &id))?;
            Ok(Report::new(
                Outcome::Completed,
                format!("Unenrolled Docker stack {id}"),
            ))
        }
    }
}

pub(crate) fn enroll_discovered_check_only(
    ctx: &Context,
    project: &str,
    workdir: &Path,
    files: &[PathBuf],
) -> AppResult<Report> {
    let Some((first, rest)) = files.split_first() else {
        return Err(Error::invalid(format!(
            "Discovered stack {project} has no Compose file paths"
        )));
    };
    enroll(
        ctx,
        first.clone(),
        rest.to_vec(),
        Some(project.to_owned()),
        Some(workdir.to_path_buf()),
        None,
        vec![],
        false,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn enroll(
    ctx: &Context,
    file: PathBuf,
    overrides: Vec<PathBuf>,
    project: Option<String>,
    project_directory: Option<PathBuf>,
    env_file: Option<PathBuf>,
    profiles: Vec<String>,
    auto_update: bool,
    check_only: bool,
) -> AppResult<Report> {
    if disabled(ctx) {
        return Err(Error::blocked("Docker module is disabled"));
    }
    let cwd = env::current_dir()?;
    let file = input::absolute(&cwd, &file)?;
    let workdir = match project_directory {
        Some(directory) => input::absolute(&cwd, &directory)?,
        None => file
            .parent()
            .ok_or_else(|| Error::invalid("Compose file needs a parent directory"))?
            .to_owned(),
    };
    let mut files = vec![file];
    for file in overrides {
        files.push(input::absolute(&cwd, &file)?);
    }
    let env_file = match env_file {
        Some(file) => {
            let path = input::absolute(&cwd, &file)?;
            if !input::exists(&path)? {
                return Err(Error::invalid(format!(
                    "Specified --env-file {} does not exist",
                    path.display()
                )));
            }
            Some(path)
        }
        None => {
            let dotenv = workdir.join(".env");
            input::exists(&dotenv)?.then_some(dotenv)
        }
    };
    let mut enrollment = Enrollment {
        schema_version: SCHEMA_VERSION,
        project: project.unwrap_or_default(),
        workdir,
        files,
        env_file,
        profiles,
        enabled: true,
        warn_on_config_drift: false,
        registry_config: None,
        observed_inputs: vec![],
        policy: Policy {
            auto_update,
            ..Default::default()
        },
        relax_input_ownership: false,
    };
    input::validate_options(&enrollment)?;
    let engine = Engine::new(enrollment.registry(ctx))?;
    let projects = engine.projects()?;
    let matches: Vec<_> = projects
        .iter()
        .filter(|(_, containers)| {
            containers.iter().all(|container| {
                container.workdir() == Some(&enrollment.workdir)
                    && container.files().as_ref() == Some(&enrollment.files)
            })
        })
        .map(|(name, _)| name)
        .collect();
    if enrollment.project.is_empty() && matches.len() == 1 {
        enrollment.project = (*matches[0]).clone();
    }
    if enrollment.project.is_empty() && matches.len() > 1 {
        return Err(Error::blocked(
            "Multiple running projects use these inputs. Specify --project to choose one.",
        ));
    }
    if !matches.is_empty() && !matches.contains(&&enrollment.project) {
        return Err(Error::blocked(
            "These Compose inputs belong to a different running project. Check --project.",
        ));
    }
    enrollment.apply_input_policy(ctx);
    let warnings: Vec<_> = enrollment.input_warning().into_iter().collect();
    if auto_update {
        enrollment.observed_inputs = input::audit(&enrollment)?;
        let resolved = input::render(&engine, &enrollment)?.name;
        if !enrollment.project.is_empty() && enrollment.project != resolved {
            return Err(Error::blocked("Compose project identity changed"));
        }
        enrollment.project = resolved;
    } else if !matches.contains(&&enrollment.project) {
        return Err(Error::blocked(
            "Check-only enrollment requires a matching running project. Inspect foreman docker stacks",
        ));
    }
    if let Some(live) = projects.get(&enrollment.project) {
        enrollment.policy.expected = health::inventory(live);
    }
    if projects
        .get(&enrollment.project)
        .is_some_and(|containers| !enrollment.matches(containers))
    {
        return Err(Error::blocked(
            "Running Compose identity differs from the requested enrollment. Check its workdir and ordered --file options.",
        ));
    }
    if let Some(existing) = get(ctx, &enrollment.project)? {
        if existing.workdir != enrollment.workdir
            || existing.files != enrollment.files
            || existing.env_file != enrollment.env_file
            || existing.profiles != enrollment.profiles
        {
            return Err(Error::blocked(
                "An enrollment already uses this project name with different inputs. Review and unenroll it before changing identity.",
            ));
        }
        if (auto_update && !existing.policy.auto_update)
            || (check_only && existing.policy.auto_update)
        {
            return Err(Error::blocked(format!(
                "Docker stack {} is already enrolled with a different update policy. Change it with sudo foreman docker stack policy {}",
                enrollment.project, enrollment.project
            )));
        }
        let mut report = Report::new(
            Outcome::Unchanged,
            format!("Docker stack {} is already enrolled", enrollment.project),
        )
        .detail(existing);
        report.warnings = warnings;
        return Ok(report);
    }
    let directory = enrollments_dir(ctx);
    if input::exists(&directory)? {
        input::trusted(&directory, true)?;
    } else {
        input::trusted(&ctx.paths.config_dir, true)?;
    }
    let data = toml::to_string_pretty(&enrollment)
        .map_err(|_| Error::failed("Cannot encode Docker enrollment"))?;
    store::atomic_write(
        &enrollment_path(ctx, &enrollment.project),
        data.as_bytes(),
        0o644,
    )?;
    let mut report = Report::new(
        Outcome::Completed,
        format!("Enrolled Docker stack {}", enrollment.project),
    )
    .detail(enrollment);
    report.warnings = warnings;
    Ok(report)
}

fn set_enabled(ctx: &Context, id: &str, enabled: bool) -> AppResult<Report> {
    let enrollment = get(ctx, id)?
        .ok_or_else(|| Error::invalid(format!("Unknown enrolled Docker stack {id}")))?;
    if enrollment.enabled == enabled {
        return Ok(Report::new(
            Outcome::Unchanged,
            format!(
                "Docker stack {id} is already {}",
                if enabled { "enabled" } else { "paused" }
            ),
        ));
    }
    let path = enrollment_path(ctx, id);
    let raw = store::read(&path)?.ok_or_else(|| Error::failed("Docker enrollment disappeared"))?;
    let mut document = raw
        .parse::<toml_edit::DocumentMut>()
        .map_err(|_| Error::invalid("Invalid Docker enrollment TOML"))?;
    if let Some(old) = document
        .get_mut("enabled")
        .and_then(toml_edit::Item::as_value_mut)
    {
        let decorations = old.decor().clone();
        *old = toml_edit::Value::from(enabled);
        *old.decor_mut() = decorations;
    } else {
        document["enabled"] = toml_edit::value(enabled);
    }
    store::atomic_write(&path, document.to_string().as_bytes(), 0o644)?;
    Ok(Report::new(
        Outcome::Completed,
        format!(
            "{} Docker stack {id}",
            if enabled { "Enabled" } else { "Paused" }
        ),
    ))
}

pub fn maintain(ctx: &Context, target: Option<&str>) -> AppResult<Report> {
    if disabled(ctx) {
        let outcome = if target.is_some() {
            Outcome::Blocked
        } else {
            Outcome::Skipped
        };
        return Ok(Report::new(outcome, "Docker module is disabled"));
    }
    if let Some(target) = target {
        checked_id(target)?;
    }
    migration::guard(ctx)?;
    let enrollments = all(ctx)?;
    if target.is_some_and(|target| !enrollments.contains_key(target)) {
        return Err(Error::invalid("Unknown enrolled Docker stack"));
    }
    if enrollments.is_empty() {
        return Ok(Report::new(
            Outcome::Unchanged,
            "No Docker stacks are enrolled",
        ));
    }
    ctx.config.compose.validate()?;
    if !available() {
        return Err(Error::blocked(
            "Docker Compose is unavailable for enrolled projects",
        ));
    }
    update::maintain(ctx, enrollments, target)
}

pub fn validate_update_state(ctx: &Context<'_>) -> AppResult<()> {
    migration::guard(ctx)?;
    all(ctx)?;
    update::ensure_no_recovery(ctx)
}
