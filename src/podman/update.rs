use super::{
    Enrollment, SCHEMA_VERSION,
    exec::{AutoUpdateEntry, ContainerInfo, Runner, valid_image_id},
    quadlet::{self, Quadlet, Scope, UnitId},
};
use crate::{AppResult, Context, Error, Outcome, Report, host, notify, process, store};
use chrono::{DateTime, TimeDelta, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
pub struct UnitResult {
    pub id: String,
    pub outcome: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    pub at: DateTime<Utc>,
}

impl UnitResult {
    pub(super) fn new(id: &str, outcome: &str, reason: impl Into<String>) -> Self {
        Self {
            id: id.to_owned(),
            outcome: outcome.to_owned(),
            reason: reason.into(),
            image: None,
            old_id: None,
            new_id: None,
            health: None,
            warnings: Vec::new(),
            at: Utc::now(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Recovery {
    pub image: String,
    pub old_id: String,
    pub new_id: String,
    pub at: DateTime<Utc>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Hold {
    pub image_id: String,
    pub tag: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct State {
    schema_version: u32,
    #[serde(default)]
    pub checked_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_health: Option<String>,
    pub last_result: Option<UnitResult>,
    pub recovery: Option<Recovery>,
    #[serde(default)]
    pub holds: Vec<Hold>,
    #[serde(default)]
    pub failed_candidate: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            checked_at: None,
            last_health: None,
            last_result: None,
            recovery: None,
            holds: Vec::new(),
            failed_candidate: None,
        }
    }
}

pub(super) fn state_path(ctx: &Context<'_>, id: &UnitId) -> PathBuf {
    ctx.paths
        .state_dir
        .join("podman")
        .join(id.scope.label())
        .join(format!("{}.json", id.name))
}

pub(super) fn load(ctx: &Context<'_>, id: &UnitId) -> AppResult<State> {
    let path = state_path(ctx, id);
    if path.exists() && crate::is_root() {
        store::trusted_file(&path)?;
    }
    let state = store::read_json::<State>(&path)?.unwrap_or_default();
    if state.schema_version != SCHEMA_VERSION {
        return Err(Error::invalid(format!(
            "Unsupported Podman state schema for {}",
            id.display()
        )));
    }
    Ok(state)
}

pub(super) fn save(ctx: &Context<'_>, id: &UnitId, state: &State) -> AppResult<()> {
    store::write_json(&state_path(ctx, id), state)
}

pub(super) fn clear_retry(ctx: &Context<'_>, id: &UnitId) -> AppResult<Report> {
    let mut state = load(ctx, id)?;
    if state.recovery.is_none() && state.failed_candidate.is_none() {
        return Ok(Report::new(
            Outcome::Unchanged,
            format!("No recorded failure or recovery lock for {}", id.display()),
        ));
    }
    state.recovery = None;
    state.failed_candidate = None;
    save(ctx, id, &state)?;
    Ok(Report::new(
        Outcome::Completed,
        format!("Cleared remembered Podman failure for {}", id.display()),
    ))
}

pub(super) fn observe_health(unit_active: bool, container: Option<&ContainerInfo>) -> &'static str {
    if !unit_active {
        return "down";
    }
    let Some(container) = container else {
        return "down";
    };
    if !container.running {
        return "down";
    }
    match container.health_status.as_deref() {
        Some("healthy") => "healthy",
        None | Some("") | Some("none") => "running",
        _ => "degraded",
    }
}

fn canonical_image_tag(reference: &str) -> String {
    let reference = reference.trim();
    if reference.contains('@') {
        return reference.to_owned();
    }
    let (name, tag) = match reference.rsplit_once(':') {
        Some((name, tag)) if !tag.contains('/') => (name, tag),
        _ => (reference, "latest"),
    };
    let first = name.split_once('/').map(|(first, _)| first);
    let normalized = match first {
        None => format!("docker.io/library/{name}"),
        Some(first) if first == "docker.io" || first == "index.docker.io" => {
            let remainder = &name[first.len() + 1..];
            if remainder.contains('/') {
                format!("docker.io/{remainder}")
            } else {
                format!("docker.io/library/{remainder}")
            }
        }
        Some(first) if !first.contains(['.', ':']) && !first.eq_ignore_ascii_case("localhost") => {
            format!("docker.io/{name}")
        }
        Some(_) => name.to_owned(),
    };
    format!("{normalized}:{tag}")
}

pub(super) fn check_drift(
    enrollment: &Enrollment,
    quadlet: &Quadlet,
    container: Option<&ContainerInfo>,
) -> Result<Option<String>, String> {
    let mut reasons = Vec::new();
    if quadlet.config_hash != enrollment.recorded_hash {
        reasons.push("Quadlet file contents changed since enrollment".to_owned());
    }
    if quadlet.image.as_deref() != Some(enrollment.recorded_image.as_str()) {
        reasons.push(format!(
            "Quadlet Image= changed from {} to {}",
            enrollment.recorded_image,
            quadlet.image.as_deref().unwrap_or("(none)")
        ));
    }
    if let (Some(expected), Some(live)) = (quadlet.image.as_deref(), container)
        && !live.image_name.is_empty()
        && canonical_image_tag(expected) != canonical_image_tag(&live.image_name)
    {
        reasons.push(format!(
            "Running container image ({}) differs from Quadlet Image= ({expected})",
            live.image_name
        ));
    }
    if reasons.is_empty() {
        return Ok(None);
    }
    let message = reasons.join("; ");
    if enrollment.warn_on_config_drift {
        Ok(Some(format!(
            "{message}. Warning override permits maintenance."
        )))
    } else {
        Err(format!(
            "{message}. Review the Quadlet file and run sudo foreman podman unit policy {} --refresh-config",
            enrollment.id
        ))
    }
}

fn hold_tag(id: &UnitId, image_id: &str) -> String {
    let short = image_id
        .strip_prefix("sha256:")
        .unwrap_or(image_id)
        .chars()
        .take(12)
        .collect::<String>();
    format!(
        "localhost/foreman-rollback-{}-{}:{short}",
        id.scope.label(),
        id.name
    )
}

fn wait_stable(
    runner: &Runner,
    quadlet: &Quadlet,
    expected_id: &str,
    timeout_secs: u64,
    settle_secs: u64,
) -> AppResult<String> {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let settle = Duration::from_secs(settle_secs);
    let mut stable_since: Option<Instant> = None;
    loop {
        if process::interrupted() {
            return Err(Error::failed("Interrupted while observing Podman Quadlet"));
        }
        let active = runner.unit_active(&quadlet.service_unit).unwrap_or(false);
        let container = runner
            .inspect_container(&quadlet.container_name)
            .ok()
            .flatten();
        let health = observe_health(active, container.as_ref());
        let matches_id = container
            .as_ref()
            .is_some_and(|c| c.image_id == expected_id && c.healthy_or_running());
        if active && matches_id {
            if stable_since.get_or_insert_with(Instant::now).elapsed() >= settle {
                return Ok(health.to_owned());
            }
        } else {
            stable_since = None;
        }
        if Instant::now() >= deadline {
            return Err(Error::failed(format!(
                "Quadlet {} did not stabilize on candidate image ({health})",
                quadlet.id.display()
            )));
        }
        thread::sleep(Duration::from_secs(2).min(deadline - Instant::now()));
    }
}

fn prune_expired_holds(runner: &Runner, state: &mut State) {
    let now = Utc::now();
    let mut keep = Vec::new();
    for hold in state.holds.drain(..) {
        if hold.expires_at <= now {
            let _ = runner.untag(&hold.tag);
        } else {
            keep.push(hold);
        }
    }
    state.holds = keep;
}

pub(super) fn maintain_managed(ctx: &Context<'_>, target: Option<&str>) -> AppResult<Report> {
    let enrollments = if let Some(id) = target {
        let parsed = UnitId::parse(id)?;
        let Some(enrollment) = super::get(ctx, &parsed)? else {
            return Err(Error::invalid(format!(
                "Unknown enrolled Podman unit ID {id}. List units with foreman podman units"
            )));
        };
        vec![(parsed, enrollment)]
    } else {
        super::all_enrollments(ctx)?.into_iter().collect()
    };

    if enrollments.is_empty() {
        return Ok(Report::new(
            Outcome::Unchanged,
            "No enrolled Podman Quadlets",
        ));
    }

    let mut results = Vec::new();
    let mut warnings = Vec::new();
    let mut updated_scopes = BTreeSet::new();

    for (unit_id, enrollment) in enrollments {
        let id_str = unit_id.display();
        if ctx.config.podman.exclude.contains(&id_str) {
            results.push(UnitResult::new(
                &id_str,
                "excluded",
                "Explicit Podman exclusion",
            ));
            continue;
        }
        if !enrollment.enabled {
            results.push(UnitResult::new(
                &id_str,
                "paused",
                "Unit maintenance is paused",
            ));
            continue;
        }

        let mut state = load(ctx, &unit_id)?;
        if state.recovery.is_some() {
            results.push(UnitResult::new(
                &id_str,
                "recovery_pending",
                "Verify previous rollback recovery before running sudo foreman podman unit retry",
            ));
            continue;
        }

        let Some(quadlet) = quadlet::read_unit(&unit_id)? else {
            results.push(UnitResult::new(
                &id_str,
                "failed",
                format!(
                    "Quadlet file {} is missing",
                    enrollment.quadlet_path.display()
                ),
            ));
            continue;
        };

        let runner = match Runner::for_scope(&unit_id.scope) {
            Ok(runner) => runner,
            Err(error) => {
                results.push(UnitResult::new(&id_str, "blocked", error.message));
                continue;
            }
        };

        let active = runner.unit_active(&quadlet.service_unit).unwrap_or(false);
        let container = match runner.inspect_container(&quadlet.container_name) {
            Ok(container) => container,
            Err(error) => {
                results.push(UnitResult::new(&id_str, "failed", error.message));
                continue;
            }
        };
        let health = observe_health(active, container.as_ref());
        let previous_health = state.last_health.clone();
        state.checked_at = Some(Utc::now());
        state.last_health = Some(health.to_owned());

        if enrollment.watch && enrollment.notify && !ctx.dry_run {
            let degraded = matches!(health, "degraded" | "down");
            let was_degraded = previous_health
                .as_deref()
                .is_some_and(|s| matches!(s, "degraded" | "down"));
            if degraded && !was_degraded {
                let _ = notify::stack(ctx, &id_str, notify::Kind::StackDegraded);
            } else if !degraded && was_degraded {
                let _ = notify::stack(ctx, &id_str, notify::Kind::StackRecovered);
            }
        }

        let mut unit_warnings = Vec::new();
        match check_drift(&enrollment, &quadlet, container.as_ref()) {
            Ok(Some(warning)) => {
                unit_warnings.push(warning.clone());
                warnings.push(format!("{id_str}: {warning}"));
            }
            Ok(None) => {}
            Err(reason) => {
                let mut row = UnitResult::new(&id_str, "config_drift", reason);
                row.health = Some(health.to_owned());
                row.image = quadlet.image.clone();
                if !ctx.dry_run {
                    if enrollment.notify {
                        let _ = notify::stack(ctx, &id_str, notify::Kind::StackDrift);
                    }
                    state.last_result = Some(row.clone());
                    save(ctx, &unit_id, &state)?;
                }
                results.push(row);
                continue;
            }
        }

        if matches!(health, "down" | "degraded") {
            let outcome = if enrollment.watch {
                "degraded"
            } else {
                "stopped"
            };
            let reason = format!("Quadlet unit is {health}; skipping image updates");
            let mut row = UnitResult::new(&id_str, outcome, reason);
            row.health = Some(health.to_owned());
            row.image = quadlet.image.clone();
            row.warnings = unit_warnings;
            if !ctx.dry_run {
                state.last_result = Some(row.clone());
                save(ctx, &unit_id, &state)?;
            }
            results.push(row);
            continue;
        }

        let Some(image) = quadlet.image.clone() else {
            let mut row = UnitResult::new(
                &id_str,
                "blocked",
                "Quadlet unit does not declare an Image= reference",
            );
            row.health = Some(health.to_owned());
            results.push(row);
            continue;
        };

        // Locally built localhost/ images are monitored for health without remote pulls.
        if quadlet.is_local() {
            let mut row = UnitResult::new(
                &id_str,
                "current",
                "Local image (localhost/); monitored running/health state without remote pull",
            );
            row.image = Some(image);
            row.health = Some(health.to_owned());
            row.warnings = unit_warnings;
            if !ctx.dry_run {
                state.last_result = Some(row.clone());
                save(ctx, &unit_id, &state)?;
            }
            results.push(row);
            continue;
        }

        let Some(container) = container else {
            let mut row = UnitResult::new(&id_str, "stopped", "Container is not running");
            row.health = Some(health.to_owned());
            results.push(row);
            continue;
        };

        if ctx.dry_run || !enrollment.auto_update {
            let local_digest = runner.image_digest(&image).ok().flatten();
            let remote_digest = runner.remote_manifest_digest(&image).ok().flatten();
            let (outcome, reason) = match (local_digest, remote_digest) {
                (Some(local), Some(remote)) if local == remote => {
                    ("current", "Image matches remote registry digest".to_owned())
                }
                (Some(_), Some(_)) => {
                    let code = if ctx.dry_run && enrollment.auto_update {
                        "would_change"
                    } else {
                        "available"
                    };
                    if code == "available" && enrollment.notify && !ctx.dry_run {
                        let _ = notify::stack(ctx, &id_str, notify::Kind::UpdateAvailable);
                    }
                    (code, format!("Newer image available for {image}"))
                }
                _ => {
                    let warn = format!(
                        "Could not compare remote manifest for {image}; pull requires apply mode"
                    );
                    unit_warnings.push(warn.clone());
                    warnings.push(format!("{id_str}: {warn}"));
                    ("unknown", warn)
                }
            };
            let mut row = UnitResult::new(&id_str, outcome, reason);
            row.image = Some(image);
            row.old_id = Some(container.image_id);
            row.health = Some(health.to_owned());
            row.warnings = unit_warnings;
            if !ctx.dry_run {
                state.last_result = Some(row.clone());
                save(ctx, &unit_id, &state)?;
            }
            results.push(row);
            continue;
        }

        // Apply mode with auto_update enabled.
        prune_expired_holds(&runner, &mut state);
        let old_id = container.image_id.clone();
        if !valid_image_id(&old_id) {
            let mut row = UnitResult::new(
                &id_str,
                "blocked",
                "Cannot record a valid rollback image ID for the running container",
            );
            row.image = Some(image);
            results.push(row);
            continue;
        }

        let rollback_tag = hold_tag(&unit_id, &old_id);
        runner.tag(&old_id, &rollback_tag)?;
        if !state.holds.iter().any(|h| h.tag == rollback_tag) {
            state.holds.push(Hold {
                image_id: old_id.clone(),
                tag: rollback_tag.clone(),
                expires_at: Utc::now() + TimeDelta::days(7),
            });
            save(ctx, &unit_id, &state)?;
        }

        if let Err(error) = runner.pull(&image) {
            let mut row = UnitResult::new(&id_str, "failed", error.message);
            row.image = Some(image);
            row.old_id = Some(old_id);
            row.health = Some(health.to_owned());
            row.warnings = unit_warnings;
            state.last_result = Some(row.clone());
            save(ctx, &unit_id, &state)?;
            results.push(row);
            continue;
        }

        let new_id = match runner.image_id(&image) {
            Ok(id) => id,
            Err(error) => {
                let mut row = UnitResult::new(&id_str, "failed", error.message);
                row.image = Some(image);
                row.old_id = Some(old_id);
                state.last_result = Some(row.clone());
                save(ctx, &unit_id, &state)?;
                results.push(row);
                continue;
            }
        };

        if new_id == old_id {
            let _ = runner.untag(&rollback_tag);
            state.holds.retain(|h| h.tag != rollback_tag);
            let mut row = UnitResult::new(&id_str, "current", "Image is already current");
            row.image = Some(image);
            row.old_id = Some(old_id);
            row.health = Some(health.to_owned());
            row.warnings = unit_warnings;
            state.last_result = Some(row.clone());
            save(ctx, &unit_id, &state)?;
            results.push(row);
            continue;
        }

        if state.failed_candidate.as_deref() == Some(new_id.as_str()) {
            let _ = runner.tag(&old_id, &image);
            let mut row = UnitResult::new(
                &id_str,
                "blocked",
                format!(
                    "Candidate image {new_id} previously failed; run sudo foreman podman unit retry {id_str} after investigating"
                ),
            );
            row.image = Some(image);
            row.old_id = Some(old_id);
            row.new_id = Some(new_id);
            row.health = Some(health.to_owned());
            state.last_result = Some(row.clone());
            save(ctx, &unit_id, &state)?;
            results.push(row);
            continue;
        }

        let restart_and_verify = runner.restart_unit(&quadlet.service_unit).and_then(|()| {
            wait_stable(
                &runner,
                &quadlet,
                &new_id,
                ctx.config.podman.health_timeout,
                ctx.config.podman.settle,
            )
        });

        match restart_and_verify {
            Ok(new_health) => {
                updated_scopes.insert(unit_id.scope.clone());
                state.failed_candidate = None;
                state.last_health = Some(new_health.clone());
                let mut row = UnitResult::new(&id_str, "updated", format!("Updated {image}"));
                row.image = Some(image);
                row.old_id = Some(old_id);
                row.new_id = Some(new_id);
                row.health = Some(new_health);
                row.warnings = unit_warnings;
                state.last_result = Some(row.clone());
                save(ctx, &unit_id, &state)?;
                results.push(row);
            }
            Err(failure) => {
                // Roll back by re-tagging old_id to the Quadlet image reference and restarting.
                let rollback = runner
                    .tag(&old_id, &image)
                    .and_then(|()| runner.restart_unit(&quadlet.service_unit))
                    .and_then(|()| {
                        wait_stable(
                            &runner,
                            &quadlet,
                            &old_id,
                            ctx.config.podman.health_timeout,
                            ctx.config.podman.settle,
                        )
                    });
                state.failed_candidate = Some(new_id.clone());
                state.recovery = Some(Recovery {
                    image: image.clone(),
                    old_id: old_id.clone(),
                    new_id: new_id.clone(),
                    at: Utc::now(),
                });
                let mut row = match rollback {
                    Ok(restored_health) => {
                        state.last_health = Some(restored_health.clone());
                        let mut row = UnitResult::new(
                            &id_str,
                            "rolled_back",
                            format!(
                                "Candidate image failed ({}); rolled back to previous image {old_id}",
                                failure.message
                            ),
                        );
                        row.health = Some(restored_health);
                        row
                    }
                    Err(rollback_error) => UnitResult::new(
                        &id_str,
                        "rollback_failed",
                        format!(
                            "Candidate image failed ({}) and rollback also failed ({})",
                            failure.message, rollback_error.message
                        ),
                    ),
                };
                row.image = Some(image);
                row.old_id = Some(old_id);
                row.new_id = Some(new_id);
                row.warnings = unit_warnings;
                state.last_result = Some(row.clone());
                save(ctx, &unit_id, &state)?;
                results.push(row);
            }
        }
    }

    let mut cleanup = Vec::new();
    if target.is_none() && ctx.config.podman.prune_dangling {
        if ctx.dry_run {
            cleanup.push("Would prune dangling Podman images after eligible updates".to_owned());
        } else {
            for scope in updated_scopes {
                if let Ok(runner) = Runner::for_scope(&scope)
                    && runner.prune_dangling().unwrap_or(false)
                {
                    cleanup.push(format!("Pruned dangling images for {}", scope.label()));
                }
            }
        }
    }

    summarize_results(ctx.dry_run, "managed", results, cleanup, warnings)
}

fn auto_update_scopes(ctx: &Context<'_>, warnings: &mut Vec<String>) -> AppResult<Vec<Scope>> {
    let mut scopes = Vec::new();
    if !quadlet::discover_in_dir(&Scope::Rootful, Path::new(quadlet::ROOTFUL_DIR)).is_empty() {
        scopes.push(Scope::Rootful);
    }
    let users = super::configured_or_lingering_users(ctx);
    for user in users {
        if host::lookup_user(&user).is_none() {
            warnings.push(format!(
                "Skipping Podman auto-update for unknown user {user}"
            ));
            continue;
        }
        let linger = process::run(
            "loginctl",
            &["show-user", "-p", "Linger", "--value", "--", &user],
            Duration::from_secs(15),
        )
        .ok()
        .filter(|out| out.success)
        .is_some_and(|out| out.stdout.trim() == "yes");
        if !linger {
            let msg = format!(
                "User {user} does not have systemd lingering enabled; skipping podman auto-update"
            );
            if ctx.config.podman.users.contains(&user) {
                return Err(Error::blocked(msg));
            }
            warnings.push(msg);
            continue;
        }
        scopes.push(Scope::Rootless(user));
    }
    if scopes.is_empty() {
        scopes.push(Scope::Rootful);
    }
    Ok(scopes)
}

pub(super) fn map_auto_update_entry(scope: &Scope, entry: AutoUpdateEntry) -> UnitResult {
    let name = entry
        .unit
        .strip_suffix(".service")
        .unwrap_or(&entry.unit)
        .to_owned();
    let id = if name.is_empty() {
        format!("{}/{}", scope.label(), entry.container_name)
    } else {
        format!("{}/{}", scope.label(), name)
    };
    let (outcome, reason) = match entry.updated.to_ascii_lowercase().as_str() {
        "true" => (
            "updated",
            format!("Updated via podman auto-update ({})", entry.image),
        ),
        "pending" => (
            "would_change",
            format!("Update available via podman auto-update ({})", entry.image),
        ),
        "false" => ("current", "Image is current".to_owned()),
        "rolled back" | "rolled_back" => (
            "rolled_back",
            format!(
                "podman auto-update rolled back {} after restart failure",
                entry.unit
            ),
        ),
        other => (
            "failed",
            format!("podman auto-update reported {other} for {}", entry.unit),
        ),
    };
    let mut row = UnitResult::new(&id, outcome, reason);
    if !entry.image.is_empty() {
        row.image = Some(entry.image);
    }
    row
}

pub(super) fn maintain_auto_update(ctx: &Context<'_>, target: Option<&str>) -> AppResult<Report> {
    if target.is_some() {
        return Err(Error::invalid(
            "--unit is only supported when [podman] mode = \"managed\"",
        ));
    }
    let mut warnings = Vec::new();
    let scopes = auto_update_scopes(ctx, &mut warnings)?;
    let mut results = Vec::new();
    for scope in scopes {
        let runner = Runner::for_scope(&scope)?;
        let entries = runner.auto_update(ctx.dry_run)?;
        for entry in entries {
            results.push(map_auto_update_entry(&scope, entry));
        }
    }
    summarize_results(ctx.dry_run, "auto-update", results, Vec::new(), warnings)
}

fn summarize_results(
    dry_run: bool,
    mode: &'static str,
    results: Vec<UnitResult>,
    cleanup: Vec<String>,
    warnings: Vec<String>,
) -> AppResult<Report> {
    if results.is_empty() {
        let mut report = Report::new(
            Outcome::Unchanged,
            format!("No Podman Quadlet updates ({mode} mode)"),
        )
        .detail(serde_json::json!({
            "mode": mode,
            "quadlets": results,
            "cleanup": cleanup,
        }));
        report.warnings = warnings;
        return Ok(report);
    }
    let mut outcome = Outcome::Unchanged;
    for row in &results {
        let row_outcome = match row.outcome.as_str() {
            "failed" | "degraded" | "down" | "rollback_failed" | "rolled_back" => Outcome::Failed,
            "blocked" | "config_drift" | "recovery_pending" => Outcome::Blocked,
            "updated" | "would_change" | "available" => Outcome::Completed,
            _ => Outcome::Unchanged,
        };
        outcome = match (outcome, row_outcome) {
            (Outcome::Failed, _) | (_, Outcome::Failed) => Outcome::Failed,
            (Outcome::Blocked, _) | (_, Outcome::Blocked) => Outcome::Blocked,
            (Outcome::Completed, _) | (_, Outcome::Completed) => Outcome::Completed,
            _ => Outcome::Unchanged,
        };
    }
    let changed = results
        .iter()
        .filter(|r| matches!(r.outcome.as_str(), "updated" | "would_change"))
        .count();
    let summary = if dry_run && changed > 0 {
        format!("Would update {changed} Podman Quadlet(s) ({mode} mode)")
    } else if changed > 0 {
        format!("Updated {changed} Podman Quadlet(s) ({mode} mode)")
    } else {
        format!("Reviewed {} Podman Quadlet(s) ({mode} mode)", results.len())
    };
    let mut report = Report::new(outcome, summary).detail(serde_json::json!({
        "mode": mode,
        "quadlets": results,
        "cleanup": cleanup,
    }));
    report.warnings = warnings;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::podman::quadlet::parse_container_file;

    #[test]
    fn detects_quadlet_config_and_image_tag_drift() {
        let id = UnitId::parse("chromebook/caddy").unwrap();
        let original = "[Container]\nImage=docker.io/library/caddy:2.8\n";
        let q1 = parse_container_file(id.clone(), PathBuf::from("/tmp/caddy.container"), original);
        let enrollment = Enrollment {
            schema_version: SCHEMA_VERSION,
            id: id.display(),
            scope: "chromebook".into(),
            name: "caddy".into(),
            quadlet_path: q1.path.clone(),
            recorded_image: "docker.io/library/caddy:2.8".into(),
            recorded_hash: q1.config_hash.clone(),
            enabled: true,
            auto_update: true,
            watch: true,
            notify: true,
            warn_on_config_drift: false,
        };
        assert!(check_drift(&enrollment, &q1, None).unwrap().is_none());

        let edited = "[Container]\nImage=docker.io/library/caddy:2.9\n";
        let q2 = parse_container_file(id, PathBuf::from("/tmp/caddy.container"), edited);
        let err = check_drift(&enrollment, &q2, None).unwrap_err();
        assert!(err.contains("changed"));
        assert!(err.contains("2.9"));

        let mut warn_override = enrollment.clone();
        warn_override.warn_on_config_drift = true;
        assert!(check_drift(&warn_override, &q2, None).unwrap().is_some());
    }

    #[test]
    fn maps_podman_auto_update_rollback_and_failure_statuses() {
        let scope = Scope::Rootless("chromebook".into());
        let rolled = map_auto_update_entry(
            &scope,
            AutoUpdateEntry {
                unit: "caddy.service".into(),
                container_name: "caddy".into(),
                image: "docker.io/library/caddy:2".into(),
                updated: "rolled back".into(),
            },
        );
        assert_eq!(rolled.id, "chromebook/caddy");
        assert_eq!(rolled.outcome, "rolled_back");

        let report = summarize_results(false, "auto-update", vec![rolled], vec![], vec![]).unwrap();
        assert_eq!(report.outcome, Outcome::Failed);
    }

    #[test]
    fn canonicalizes_short_and_localhost_image_refs() {
        assert_eq!(canonical_image_tag("caddy:2"), "docker.io/library/caddy:2");
        assert_eq!(
            canonical_image_tag("localhost/my-app"),
            "localhost/my-app:latest"
        );
    }
}
