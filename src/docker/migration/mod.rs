//! Guided adoption. Only commit a plan rebuilt under the maintenance lock.
mod files;
mod transaction;
use super::*;
use crate::{cycle, notify, process, ui::walk::Walk};
pub(super) use files::verify_integrity;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::time::{Duration, Instant};
pub(crate) use transaction::guard;
pub(super) use transaction::{pending, rollback};

#[derive(Debug, clap::Args)]
pub struct Options {
    /// Stack ID from foreman docker stacks.
    id: String,
    /// Inspect without prompting or writing files.
    #[arg(long,conflicts_with_all=["save_plan","apply"])]
    dry_run: bool,
    /// Write a root-only review plan without changing the deployment.
    #[arg(long, value_name = "PATH", conflicts_with = "apply")]
    save_plan: Option<PathBuf>,
    /// Execute a reviewed, unchanged plan.
    #[arg(long, value_name="PLAN", conflicts_with_all=[
        "in_place","check_only","harden","accept_risk","profile","ignore","no_watch","no_notify"
    ])]
    apply: Option<PathBuf>,
    /// Enroll at the existing paths without recreating containers.
    #[arg(long, conflicts_with = "harden")]
    in_place: bool,
    /// Monitor images without applying updates after migration.
    #[arg(long)]
    check_only: bool,
    /// Add SERVICE=no-new-privileges, SERVICE=drop-all or SERVICE=read-only.
    #[arg(long, value_name = "SERVICE=RULE")]
    harden: Vec<String>,
    /// Acknowledge high-risk findings after reviewing them.
    #[arg(long)]
    accept_risk: bool,
    /// Activate a Compose profile. Repeat as needed.
    #[arg(long)]
    profile: Vec<String>,
    /// Leave a service out of routine health checks.
    #[arg(long, value_name = "SERVICE")]
    ignore: Vec<String>,
    /// Disable routine health checks.
    #[arg(long)]
    no_watch: bool,
    /// Disable stack webhook events.
    #[arg(long)]
    no_notify: bool,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Choices {
    id: String,
    managed: bool,
    automatic: bool,
    watch: bool,
    notify: bool,
    profiles: Vec<String>,
    ignore: BTreeSet<String>,
    hardening: BTreeSet<String>,
    accept_risk: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    version: u32,
    choices: Choices,
    destination: PathBuf,
    expected: BTreeMap<String, usize>,
    fingerprint: String,
}
struct Review {
    source: Enrollment,
    previous: Option<Enrollment>,
    live: Vec<Container>,
    choices: Choices,
    destination: PathBuf,
    files: files::Bundle,
    model: Value,
    high: bool,
}

fn digest(value: &impl Serialize) -> AppResult<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}
fn replicas(counts: &BTreeMap<String, usize>) -> String {
    counts
        .iter()
        .map(|(s, n)| format!("{s} × {n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

impl Review {
    fn plan(&self, ctx: &Context) -> AppResult<Plan> {
        let mut ids: BTreeMap<_, _> = BTreeMap::new();
        for c in &self.live {
            ids.insert(&c.id, (&c.image_id, c.hash(), c.started(), c.restart_count));
        }
        Ok(Plan {
            version: 1,
            choices: self.choices.clone(),
            destination: self.destination.clone(),
            expected: health::inventory(&self.live),
            fingerprint: digest(&(
                &self.choices,
                &self.source,
                &self.previous,
                &self.destination,
                ids,
                &self.model,
                self.files.hash(),
                &ctx.config.compose,
                &self.high,
            ))?,
        })
    }
    fn target(&self) -> AppResult<Enrollment> {
        let mut e = self.source.clone();
        let c = &self.choices;
        e.policy = Policy {
            managed: c.managed,
            auto_update: c.automatic,
            watch: c.watch,
            notify: c.notify,
            expected: health::inventory(&self.live),
            ignore: c.ignore.clone(),
            integrity: None,
        };
        for name in &c.ignore {
            if e.policy.expected.remove(name).is_none() {
                return Err(Error::invalid("Unknown service to ignore"));
            }
        }
        if e.policy.expected.is_empty() {
            return Err(Error::invalid("Keep at least one monitored service"));
        }
        if c.managed {
            e.workdir = self.destination.clone();
            let relocate =
                |p: &PathBuf| Ok(self.destination.join(files::relative(&self.source, p)?));
            e.files = self
                .source
                .files
                .iter()
                .map(relocate)
                .collect::<AppResult<_>>()?;
            e.env_file = self.source.env_file.as_ref().map(relocate).transpose()?;
            e.relax_input_ownership = false;
            e.warn_on_config_drift = false;
            e.files.push(self.destination.join(files::OVERRIDE));
        }
        Ok(e)
    }
}

fn prepare(ctx: &Context, mut choices: Choices, interactive: bool) -> AppResult<Review> {
    let ui = Walk(ctx.out);
    let id = choices.id.clone();
    let previous = get(ctx, &id)?;
    if disabled(ctx)
        || previous
            .as_ref()
            .is_some_and(|e| e.policy.managed || !e.enabled)
    {
        return Err(Error::blocked(
            "Enable Docker and use an unenrolled or active in-place project",
        ));
    }
    let engine = Engine::new(None)?;
    let live = engine.containers(Some(&id), true, 25)?;
    let first = live
        .first()
        .ok_or_else(|| Error::blocked("Start the local Compose project before migration"))?;
    let workdir = first
        .workdir()
        .ok_or_else(|| Error::blocked("Missing project directory"))?
        .to_owned();
    let mut source = previous.clone().unwrap_or(Enrollment {
        project: id.clone(),
        files: first.files().unwrap_or_default(),
        env_file: None,
        workdir,
        schema_version: SCHEMA_VERSION,
        profiles: vec![],
        enabled: true,
        registry_config: None,
        warn_on_config_drift: false,
        observed_inputs: vec![],
        policy: Policy::default(),
        relax_input_ownership: false,
    });
    if !source.matches(&live)
        || source.files.is_empty()
        || live
            .iter()
            .any(|c| c.service().is_none_or(|s| !input::service_name(s)))
    {
        return Err(Error::blocked(
            "Inconsistent Compose labels, files or service names",
        ));
    }
    if previous.is_none() {
        let env = source.workdir.join(".env");
        if input::exists(&env)? {
            source.env_file = Some(env)
        }
    }
    if !choices.profiles.is_empty() {
        source.profiles = choices.profiles.clone()
    }
    input::validate_options(&source)?;
    if !choices.managed && previous.is_some() {
        return Err(Error::invalid(
            "For existing in-place enrollments use docker stack policy",
        ));
    }
    if !choices.managed && !choices.hardening.is_empty() {
        return Err(Error::invalid(
            "--harden requires managed migration and cannot be combined with --in-place",
        ));
    }
    let counts = health::inventory(&live);
    if interactive {
        ui.step(
            "1/6  Inspect the project",
            [
                format!("Stack ID · {id}"),
                format!("Directory · {}", source.workdir.display()),
                format!("Replicas · {}", replicas(&counts)),
                "Managed storage copies deployment inputs and recreates containers.".into(),
                "In-place enrollment checks images and health at the current paths.".into(),
            ],
        );
        if previous.is_some() {
            if !ui.choice("Promote this enrollment to managed storage?", true)? {
                return Err(Error::blocked(
                    "Migration cancelled. Use docker stack policy to change in-place settings",
                ));
            }
            choices.managed = true;
        } else {
            choices.managed = ui.choice("Copy inputs to managed storage?", choices.managed)?;
            choices.automatic &= choices.managed;
        }
    }
    let destination = if choices.managed {
        ctx.config.compose.managed_root.join(&id)
    } else {
        source.workdir.clone()
    };
    if update::load(ctx, &id)?.recovery.is_some() {
        return Err(Error::blocked("Resolve image recovery first"));
    }
    if !choices.managed && !choices.hardening.is_empty() {
        return Err(Error::invalid(
            "--harden requires managed migration and cannot be combined with --in-place",
        ));
    }
    if !choices.managed && (previous.is_some() || choices.automatic) {
        return Err(Error::invalid(
            "For existing in-place enrollments use docker stack policy",
        ));
    }
    source.policy.auto_update = false;
    source.relax_input_ownership =
        choices.managed && ctx.config.compose.allow_user_owned_projects.contains(&id);
    source.warn_on_config_drift = false;
    let policy = eligibility(ctx, &id, Some(&source), &live, false, false, None);
    if let Some(reason) = policy.reason {
        return Err(Error::blocked(format!(
            "{reason}. Use --in-place for monitoring only or review the source trust policy"
        )));
    }
    let (files, model) = if choices.managed {
        if live.iter().any(|c| c.problem().is_some()) {
            return Err(Error::blocked("Restore service health before cutover"));
        }
        files::check_destination(&source, &destination)?;
        let bundle = files::collect(&source)?;
        let model = files::model(&engine, &source)?;
        files::check_live(&engine, &source, &live, &model)?;
        (bundle, model)
    } else {
        (files::Bundle::default(), Value::Null)
    };
    let findings = audit::summary(
        &source.files,
        Some(&source.workdir),
        source.env_file.as_deref(),
    );
    let high = choices.managed
        && (source.relax_input_ownership || findings.iter().any(|f| f.risk == "high"));
    let database_needs_opt_in = live.iter().any(Container::database)
        && !ctx.config.compose.allow_databases.iter().any(|item| {
            item == &id
                || Path::new(item) == source.workdir.as_path()
                || Path::new(item) == destination.as_path()
        });
    if interactive {
        ui.step("2/6  Deployment files", files.describe(&destination, &live));
        ui.step("3/6  Security review", &findings);
        if high {
            choices.accept_risk = ui.choice(
                "This grants root Docker privileges to the reviewed project. Accept the high-risk findings?",
                false,
            )?;
            if !choices.accept_risk {
                return Err(Error::blocked("Migration cancelled"));
            }
        }
        if choices.managed {
            for service in counts.keys() {
                for (rule, explanation) in files::RULES {
                    let option = format!("{service}={rule}");
                    if !choices.hardening.contains(&option)
                        && ui.choice(&format!("{service} · {explanation}?"), false)?
                    {
                        choices.hardening.insert(option);
                    }
                }
            }
        }
        let permissions = if choices.managed {
            "Root-owned directories 0750, Compose files 0640, other inputs 0600. Original data and permissions stay in place."
        } else {
            "No file or permission changes."
        };
        ui.step("4/6  Permissions", [permissions]);
        ui.step(
            "5/6  Cycle policy",
            ["Checks report problems without restarting services."],
        );
        if choices.managed {
            if database_needs_opt_in {
                choices.automatic = false;
            } else {
                choices.automatic = ui.choice(
                    "Apply eligible image updates in future cycles?",
                    choices.automatic,
                )?;
            }
        }
        choices.watch = ui.choice("Monitor expected replicas each cycle?", choices.watch)?;
        if choices.watch {
            for name in counts.keys() {
                if !ui.choice(
                    &format!("Monitor {name} × {}?", counts[name]),
                    !choices.ignore.contains(name),
                )? {
                    choices.ignore.insert(name.clone());
                } else {
                    choices.ignore.remove(name);
                }
            }
        }
        choices.notify = ui.choice(
            "Send stack events to the configured webhook?",
            choices.notify,
        )?;
    }
    if choices.automatic && database_needs_opt_in {
        return Err(Error::blocked(
            "Likely database stack requires an administrator opt-in. Add it to compose.allow_databases or pass --check-only",
        ));
    }
    let review = Review {
        source,
        previous,
        live,
        choices,
        destination,
        files,
        model,
        high,
    };
    if review.choices.managed {
        files::overlay(&review)?;
    }
    review.target()?;
    Ok(review)
}

fn describe(ctx: &Context, r: &Review, interactive: bool) -> AppResult<()> {
    let ui = Walk(ctx.out);
    let mut lines = r.files.describe(&r.destination, &r.live);
    let e = r.target()?;
    lines.insert(0, format!("Stack ID · {}", e.project));
    lines.insert(1, format!("Source · {}", r.source.workdir.display()));
    for profile in &e.profiles {
        lines.push(format!("Profile · {profile}"))
    }
    let setting = |enabled| if enabled { "on" } else { "off" };
    lines.push(format!(
        "Updates · {} · Monitoring · {} · Notifications · {}",
        if e.policy.auto_update {
            "automatic"
        } else {
            "check only"
        },
        setting(e.policy.watch),
        setting(e.policy.notify)
    ));
    lines.push(format!("Expected · {}", replicas(&e.policy.expected)));
    for service in &e.policy.ignore {
        lines.push(format!("Ignore · {service}"))
    }
    if r.high && !r.choices.accept_risk {
        lines.push("Review high-risk findings. Saving this plan requires --accept-risk.".into())
    }
    if r.choices.managed {
        lines.push(
            "Root owns the copy · directories 0750 · Compose 0640 · other inputs 0600".into(),
        );
        lines.push("Recreate with local images. Expect brief downtime. Keep a separate application data backup.".into());
        for change in &r.choices.hardening {
            let (service, rule) = change.split_once('=').unwrap();
            let edit = match rule {
                "no-new-privileges" => "security_opt [no-new-privileges:true]",
                "drop-all" => "cap_drop [ALL]",
                _ => "read_only true",
            };
            lines.push(format!("+ {service} · {edit}"))
        }
        for finding in audit::summary(
            &r.source.files,
            Some(&r.source.workdir),
            r.source.env_file.as_deref(),
        ) {
            lines.push(finding.to_string())
        }
    } else {
        lines.push("Enroll in place. No changes to project files or containers.".into())
    }
    ui.step(
        if interactive {
            "6/6  Review migration"
        } else {
            "Review migration"
        },
        lines,
    );
    Ok(())
}
fn save_plan(path: &Path, plan: &Plan) -> AppResult<()> {
    let parent = path
        .parent()
        .filter(|p| p.is_absolute())
        .ok_or_else(|| Error::invalid("Use an absolute path in a root-owned directory"))?;
    input::trusted(parent, true)?;
    use std::io::Write;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    file.write_all(&serde_json::to_vec_pretty(plan)?)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)
        .map_err(|_| Error::blocked("Choose a new plan filename"))?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
pub(super) fn walk(ctx: &Context, opts: Options) -> AppResult<Report> {
    crate::require_root()?;
    checked_id(&opts.id)?;
    guard(ctx)?;
    let plan = if let Some(file) = opts.apply {
        if !file.is_absolute() || input::trusted(&file, false)?.mode != 0o600 {
            return Err(Error::blocked(
                "Use a root-owned 0600 plan with an absolute path",
            ));
        }
        let plan: Plan =
            store::read_json(&file)?.ok_or_else(|| Error::invalid("Missing migration plan"))?;
        if plan.choices.id != opts.id {
            return Err(Error::blocked("Stack ID differs from the reviewed plan"));
        }
        plan
    } else {
        let interactive = !opts.dry_run && opts.save_plan.is_none();
        let choices = Choices {
            id: opts.id.clone(),
            managed: !opts.in_place,
            automatic: !opts.check_only && !opts.in_place,
            watch: !opts.no_watch,
            notify: !opts.no_notify,
            profiles: opts.profile,
            ignore: opts.ignore.into_iter().collect(),
            hardening: opts.harden.into_iter().collect(),
            accept_risk: opts.accept_risk,
        };
        let review = prepare(ctx, choices, interactive)?;
        describe(ctx, &review, interactive)?;
        if opts.dry_run {
            return Ok(Report::new(
                Outcome::Unchanged,
                "Preview only. No files or containers changed",
            ));
        }
        let plan = review.plan(ctx)?;
        if review.high && !review.choices.accept_risk {
            return Err(Error::blocked(
                "Review high-risk findings before using --accept-risk",
            ));
        }
        if let Some(file) = opts.save_plan {
            save_plan(&file, &plan)?;
            return Ok(Report::new(
                Outcome::Completed,
                format!("Saved review plan to {}", file.display()),
            ));
        }
        if Walk(ctx.out).ask("Type the exact stack ID to apply. Enter cancels.")? != opts.id {
            return Err(Error::blocked("Migration cancelled"));
        }
        plan
    };
    let _lock = store::lock(&ctx.paths.lock)?;
    cycle::reject_pending(ctx)?;
    guard(ctx)?;
    let review = prepare(ctx, plan.choices.clone(), false)?;
    if process::interrupted()
        || digest(&review.plan(ctx)?)? != digest(&plan)?
        || review.high && !review.choices.accept_risk
    {
        return Err(Error::blocked(
            "Plan changed or cancelled. Review the deployment again",
        ));
    }
    let result = transaction::apply(ctx, &review);
    if review.choices.notify {
        let kind = if result.is_ok() {
            notify::Kind::MigrationCompleted
        } else {
            notify::Kind::MigrationFailed
        };
        if let Err(err) = notify::stack(ctx, &opts.id, kind) {
            ctx.err.warn(&err.message)
        }
    }
    result
}
