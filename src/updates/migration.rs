use super::*;
use crate::{cycle, ui::walk::Walk};
use std::os::unix::fs::MetadataExt;

#[derive(Debug, clap::Subcommand)]
pub enum Action {
    /// Show update categories, system automation and managed schedules.
    Status,
    /// Walk through a scheduling change without installing updates.
    Migrate(Options),
    /// Review restoration of system scheduling.
    Restore {
        #[arg(long, help = "Restore system automation and retire the managed timer")]
        confirm: bool,
    },
}
#[derive(Debug, clap::Args)]
pub struct Options {
    #[arg(
        long,
        conflicts_with = "save_plan",
        help = "Review the migration without writes or downloads"
    )]
    dry_run: bool,
    #[arg(long, help = "Write a protected plan to a new absolute path")]
    save_plan: Option<PathBuf>,
    #[arg(
        long,
        conflicts_with_all = ["dry_run", "save_plan", "category", "policy", "calendar", "accept_full"],
        help = "Apply a reviewed plan after revalidation"
    )]
    apply: Option<PathBuf>,
    #[arg(long, help = "Category ID from foreman updates status")]
    category: Option<String>,
    #[arg(
        long,
        value_enum,
        help = "Keep system selection rules or allow broader upgrades"
    )]
    policy: Option<Policy>,
    #[arg(long, help = "daily, 12h, 6h or a systemd calendar expression")]
    calendar: Option<String>,
    #[arg(long, help = "Accept broader package changes when saving a Full plan")]
    accept_full: bool,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    pub version: u32,
    pub category: String,
    pub provider: String,
    pub module: String,
    pub policy: Policy,
    pub fingerprint: String,
    interval: String,
    calendar: String,
    delay: u32,
    pub overdue_hours: i64,
    context: String,
}
fn build(ctx: &Context, p: &dyn Provider, policy: Policy, input: &str) -> AppResult<Plan> {
    if enrolled(ctx)? {
        return Err(Error::blocked(
            "Review the current handover with foreman updates restore first",
        ));
    }
    if !ctx.module_enabled(p.module()) || !p.policies().contains(&policy) {
        return Err(Error::blocked("Update policy or provider unavailable"));
    }
    schedule::check_update_files(ctx, None, true)?;
    let n = p.inspect(ctx)?;
    if let Some(reason) = n.blocker {
        return Err(Error::blocked(reason));
    }
    if !n.enabled || n.owned {
        return Err(Error::blocked("No active system automation to migrate"));
    }
    let (calendar, delay, overdue_hours) = match input {
        "daily" | "*-*-* 06:00:00" => ("*-*-* 06:00:00", 3600, 48),
        "12h" | "*-*-* 06,18:00:00" => ("*-*-* 06,18:00:00", 900, 24),
        "6h" | "*-*-* 00,06,12,18:00:00" => ("*-*-* 00,06,12,18:00:00", 900, 12),
        custom => (custom, 0, 0),
    };
    if schedule::calendar(calendar)?.len() < 2 {
        return Err(Error::invalid(
            "Choose a recurring calendar with multiple future starts",
        ));
    }
    let jobs = schedule::list(ctx)?
        .into_iter()
        .map(|e| (e.name, e.job))
        .collect::<Vec<_>>();
    Ok(Plan {
        version: 1,
        category: p.category().into(),
        provider: p.id().into(),
        module: p.module().into(),
        policy,
        fingerprint: n.fingerprint,
        interval: n.interval,
        calendar: calendar.into(),
        delay,
        overdue_hours,
        context: hash(&(
            ctx.config,
            &ctx.host.hostname,
            jobs,
            policy,
            calendar,
            crate::VERSION,
        ))?,
    })
}
fn review(ctx: &Context, plan: &Plan) -> AppResult<()> {
    let scope = match plan.policy {
        Policy::Standard => "Standard · Keep system selection rules",
        Policy::Full => {
            "Full · Allow broader upgrades including third-party packages and dependency changes"
        }
    };
    let mut lines = vec![
        format!("Category · {} ({})", plan.category, plan.provider),
        format!(
            "Schedule · {NAME} · {} · up to {} minutes delay",
            plan.calendar,
            plan.delay / 60
        ),
        scope.into(),
        "Keep metadata refresh and existing jobs. Foreman will schedule installation.".into(),
        "No installation now. This job never initiates a reboot.".into(),
    ];
    for e in schedule::list(ctx)?
        .into_iter()
        .filter(|e| e.job.enabled && matches!(e.job.run, Step::Cycle | Step::Upgrade))
    {
        lines.push(format!(
            "Possible overlap · {} · {}",
            e.name, e.job.calendar
        ))
    }
    for date in schedule::calendar(&plan.calendar)? {
        lines.push(format!("Next · {date}"))
    }
    Walk(ctx.out).step("Review automatic updates", lines);
    Ok(())
}
fn save(path: &std::path::Path, plan: &Plan) -> AppResult<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .filter(|p| p.is_absolute())
        .ok_or_else(|| Error::invalid("Use an absolute plan path"))?;
    let mut f = tempfile::NamedTempFile::new_in(parent)?;
    store::trusted_file(f.path())?;
    f.write_all(&serde_json::to_vec_pretty(plan)?)?;
    f.as_file().sync_all()?;
    f.persist_noclobber(path)
        .map_err(|_| Error::blocked("Choose a new plan filename under a protected directory"))?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
fn choose(ctx: &Context, o: Options) -> AppResult<Option<Plan>> {
    if let Some(file) = o.apply {
        store::trusted_file(&file)?;
        if fs::metadata(&file)?.mode() & 0o7777 != 0o600 {
            return Err(Error::blocked("Expected a 0600 review plan"));
        }
        return Ok(Some(
            serde_json::from_slice(&fs::read(file)?)
                .map_err(|_| Error::invalid("Invalid update plan"))?,
        ));
    }
    let walk = Walk(ctx.out);
    let interactive = !o.dry_run && o.save_plan.is_none();
    let all = providers(ctx);
    let mut category = o.category;
    if interactive && all.len() > 1 && category.is_none() {
        walk.step("Available categories", all.iter().map(|p| p.category()));
        category = Some(walk.ask("Choose a category")?);
    }
    let p = select(&all, category.as_deref())?;
    let mut view = crate::View::new(ctx.out);
    view.updates(&status(ctx), true);
    view.send();
    if interactive {
        if enrolled(ctx)? {
            return Err(Error::blocked(
                "Automatic updates are already managed by Foreman. Run sudo foreman updates restore first",
            ));
        }
        let native = p.inspect(ctx)?;
        if native.owned {
            return Err(Error::blocked(
                "Orphaned Foreman update override detected. Inspect native automation first",
            ));
        }
        if !native.enabled {
            return Err(Error::blocked(
                "System automatic updates are not enabled for this provider",
            ));
        }
        if let Some(blocker) = native.blocker {
            return Err(Error::blocked(blocker));
        }
    }
    let mut policy = o.policy.unwrap_or(Policy::Standard);
    let mut calendar = o.calendar.unwrap_or_else(|| "daily".into());
    if interactive {
        walk.step(
            "1/5  Review system automation",
            ["Choosing system management records acknowledgement only."],
        );
        let default = if policy == Policy::Full { 3 } else { 2 };
        policy = match walk
            .ask(&format!(
                "2/5  1 Keep system · 2 Standard (recommended) · 3 Full [{default}]"
            ))?
            .as_str()
        {
            "1" => {
                let n = p.inspect(ctx)?;
                if !walk.choice(
                    "Keep system management and acknowledge these settings?",
                    false,
                )? {
                    return Err(Error::blocked("Cancelled"));
                }
                store::atomic_write(&ack(ctx), n.acknowledgement()?.as_bytes(), 0o644)?;
                return Ok(None);
            }
            "2" => Policy::Standard,
            "" => policy,
            "3" => Policy::Full,
            _ => return Err(Error::invalid("Choose 1, 2 or 3")),
        };
        if policy == Policy::Full && !walk.choice(
            "Allow all eligible upgrades including third-party packages, dependency changes and service restarts?",
            false,
        )? {
            return Err(Error::blocked("Cancelled"));
        }
        calendar = match walk
            .ask(&format!(
                "3/5  1 Daily · 2 Every 12h · 3 Every 6h · 4 Custom [{calendar}]"
            ))?
            .as_str()
        {
            "" => calendar,
            "1" => "daily".into(),
            "2" => "12h".into(),
            "3" => "6h".into(),
            "4" => walk.ask("Systemd calendar expression")?,
            _ => return Err(Error::invalid("Choose a frequency")),
        };
        walk.step(
            "4/5  Check the handover",
            ["Review existing jobs and the next three starts."],
        );
    }
    let plan = build(ctx, p, policy, &calendar)?;
    review(ctx, &plan)?;
    if o.dry_run {
        return Ok(None);
    }
    if let Some(file) = o.save_plan {
        if policy == Policy::Full && !o.accept_full {
            return Err(Error::blocked(
                "Review the broader Full policy before adding --accept-full",
            ));
        }
        save(&file, &plan)?;
        walk.step("Saved review plan", [file.display()]);
        return Ok(None);
    }
    if walk.ask("5/5  Type automatic-updates to transfer scheduling. Enter cancels.")? != NAME {
        return Err(Error::blocked("Cancelled"));
    }
    Ok(Some(plan))
}
fn undo(
    ctx: &Context,
    p: &dyn Provider,
    r: &Record,
    force_restore: bool,
) -> AppResult<Vec<String>> {
    let mut warnings = Vec::new();
    if !force_restore {
        schedule::check_update_files(ctx, Some(&r.job), true)?;
    }
    p.transfer(false)?;
    let n = p.inspect(ctx)?;
    if n.owned {
        return Err(Error::blocked(
            "Foreman update override could not be removed. Review native settings before retrying restoration",
        ));
    }
    if !n.enabled {
        if force_restore {
            warnings.push(
                "Removed Foreman's automatic-updates handover, but native system automation is currently disabled or uninstalled".into(),
            );
        } else {
            return Err(Error::blocked(
                "System automation could not be verified. Review the native settings before retrying restoration",
            ));
        }
    }
    if force_restore {
        schedule::retire_updates(ctx)?;
    } else {
        schedule::set_updates(ctx, &r.job, false)?;
    }
    store::remove(&path(ctx))?;
    let _ = notify::clear_updates(ctx);
    Ok(warnings)
}
pub fn command(ctx: &Context, action: Action) -> AppResult<Report> {
    crate::require_root()?;
    systemd::require(ctx)?;
    let plan = match action {
        Action::Migrate(o) => match choose(ctx, o)? {
            None => return Ok(Report::new(Outcome::Unchanged, "Scheduling unchanged")),
            Some(plan) => Some(plan),
        },
        Action::Restore { confirm } => {
            let r = record(ctx)?.ok_or_else(|| Error::invalid("No update handover to restore"))?;
            if !confirm {
                return Ok(Report::new(
                    Outcome::Unchanged,
                    format!(
                        "Would restore {} system scheduling and remove {NAME}. Run sudo foreman updates restore --confirm",
                        r.plan.provider
                    ),
                ));
            }
            None
        }
        Action::Status => unreachable!(),
    };
    let _lock = store::lock(&ctx.paths.lock)?;
    cycle::reject_pending(ctx)?;
    if crate::Config::load(ctx.paths)?.fingerprint()? != ctx.config.fingerprint()? {
        return Err(Error::blocked("Host configuration changed"));
    }
    let Some(plan) = plan else {
        let r = record(ctx)?.ok_or_else(|| Error::invalid("Missing update record"))?;
        let p = select(&providers(ctx), Some(&r.plan.category))?;
        if p.id() != r.plan.provider {
            return Err(Error::blocked("Original provider unavailable"));
        }
        let _native = p.lock()?;
        let warnings = undo(ctx, p, &r, true)?;
        let mut report = Report::new(Outcome::Completed, "Restored system update scheduling");
        report.warnings = warnings;
        return Ok(report);
    };
    systemd::require_legacy_resolution(ctx)?;
    let p = select(&providers(ctx), Some(&plan.category))?;
    let _native = p.lock()?;
    if build(ctx, p, plan.policy, &plan.calendar)? != plan {
        return Err(Error::blocked("Settings changed. Review a new update plan"));
    }
    commit_with_provider_lock(ctx, p, plan)
}

fn commit_with_provider_lock(ctx: &Context, p: &dyn Provider, plan: Plan) -> AppResult<Report> {
    let job = schedule::Job {
        schema_version: 1,
        enabled: true,
        generation: schedule::new_generation()?,
        calendar: plan.calendar.clone(),
        random_delay_sec: plan.delay,
        run: Step::Updates,
        reboot: schedule::JobReboot::Never,
    };
    let mut r = Record {
        plan,
        job,
        active: false,
        created: Utc::now(),
        last_success: None,
    };
    store::write_json(&path(ctx), &r)?;
    let change = (|| -> AppResult<()> {
        schedule::set_updates(ctx, &r.job, true)?;
        if schedule::verify_updates(ctx, &r.job)?.next_run.is_none() {
            return Err(Error::blocked("No scheduled start time"));
        }
        p.transfer(true)?;
        r.active = true;
        validate(ctx, p, &r, &p.inspect(ctx)?)?;
        store::write_json(&path(ctx), &r)
    })();
    if let Err(e) = change {
        if let Err(err) = undo(ctx, p, &r, false) {
            return Err(Error::failed(format!(
                "{e}. {err}. Review sudo foreman updates restore"
            )));
        }
        return Err(e);
    }
    Ok(Report::new(
        Outcome::Completed,
        "Automatic updates scheduled. Inspect foreman updates status or review sudo foreman updates restore",
    ))
}

pub(crate) fn preview_handover(
    ctx: &Context,
    category: Option<&str>,
    policy: Policy,
    calendar: &str,
) -> AppResult<(String, u32, Vec<String>)> {
    let p = select(&providers(ctx), category)?;
    let plan = build(ctx, p, policy, calendar)?;
    let next = schedule::calendar(&plan.calendar)?;
    Ok((plan.calendar, plan.delay, next))
}

pub(crate) fn acknowledge_native(ctx: &Context, category: Option<&str>) -> AppResult<Report> {
    let p = select(&providers(ctx), category)?;
    let n = p.inspect(ctx)?;
    store::atomic_write(&ack(ctx), n.acknowledgement()?.as_bytes(), 0o644)?;
    Ok(Report::new(
        Outcome::Completed,
        format!("Acknowledged {} system automatic updates", p.id()),
    ))
}

pub(crate) fn apply_handover_locked(
    ctx: &Context,
    category: Option<&str>,
    policy: Policy,
    calendar: &str,
) -> AppResult<Report> {
    systemd::require(ctx)?;
    systemd::require_legacy_resolution(ctx)?;
    let p = select(&providers(ctx), category)?;
    let _native = p.lock()?;
    let plan = build(ctx, p, policy, calendar)?;
    commit_with_provider_lock(ctx, p, plan)
}
