//! Host update policies are pinned to a category and provider at enrollment.
mod migration;
use crate::{
    AppResult, Context, Error, Outcome, Report, Step, host, notify, schedule, store, systemd,
};
use chrono::{DateTime, Utc};
pub use migration::{Action, command};
pub(crate) use migration::{acknowledge_native, apply_handover_locked, preview_handover};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};
pub const NAME: &str = "automatic-updates";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, clap::ValueEnum, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    Standard,
    Full,
}

#[derive(Default, Serialize, JsonSchema)]
pub struct Native {
    pub engine: String,
    pub enabled: bool,
    pub installed: bool,
    pub running: bool,
    pub interval: String,
    pub rules: Vec<String>,
    pub reboot: bool,
    pub owned: bool,
    pub blocker: Option<String>,
    #[serde(skip)]
    pub fingerprint: String,
}
impl Native {
    fn acknowledgement(&self) -> AppResult<String> {
        hash(&(
            &self.engine,
            &self.fingerprint,
            &self.interval,
            self.enabled,
            &self.blocker,
        ))
    }
}
pub trait Provider {
    fn category(&self) -> &'static str;
    fn id(&self) -> &'static str;
    fn module(&self) -> &'static str;
    fn policies(&self) -> Vec<Policy>;
    fn inspect(&self, ctx: &Context) -> AppResult<Native>;
    fn lock(&self) -> AppResult<fs::File>;
    fn transfer(&self, enable: bool) -> AppResult<()>;
    fn execute(&self, ctx: &Context, policy: Policy) -> AppResult<Report>;
}
fn providers(ctx: &Context) -> Vec<&'static dyn Provider> {
    if ctx.host.is_debian() {
        vec![&host::Apt]
    } else {
        vec![]
    }
}
fn select<'a>(all: &[&'a dyn Provider], category: Option<&str>) -> AppResult<&'a dyn Provider> {
    let mut matches = all
        .iter()
        .filter(|p| category.is_none_or(|s| s == p.category()));
    let p = matches
        .next()
        .ok_or_else(|| Error::blocked("No applicable update provider"))?;
    if matches.next().is_some() {
        return Err(Error::invalid("Select one update category with --category"));
    }
    Ok(*p)
}
pub fn available(ctx: &Context) -> AppResult<()> {
    systemd::require(ctx)?;
    if !providers(ctx)
        .iter()
        .any(|p| ctx.module_enabled(p.module()))
    {
        return Err(Error::blocked("No active host update provider"));
    }
    Ok(())
}
fn hash<T: Serialize>(v: &T) -> AppResult<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(v)?)))
}
#[derive(Serialize, Deserialize)]
struct Record {
    plan: migration::Plan,
    job: schedule::Job,
    active: bool,
    created: DateTime<Utc>,
    last_success: Option<DateTime<Utc>>,
}
fn path(ctx: &Context) -> PathBuf {
    ctx.paths.observation("updates-v1.json")
}
fn record(ctx: &Context) -> AppResult<Option<Record>> {
    let file = path(ctx);
    if fs::symlink_metadata(&file).is_ok() {
        store::trusted_file(&file)?;
    }
    let saved: Option<Record> = store::read_json(&file)?;
    if saved.as_ref().is_some_and(|r| r.plan.version != 1) {
        return Err(Error::invalid("Unsupported automatic updates state schema"));
    }
    Ok(saved)
}
pub fn validate_state(ctx: &Context) -> AppResult<()> {
    let _ = record(ctx)?;
    Ok(())
}
pub fn enrolled(ctx: &Context) -> AppResult<bool> {
    Ok(record(ctx)?.is_some())
}
pub fn guard_module(ctx: &Context, id: &str) -> AppResult<()> {
    if let Some(r) = record(ctx)?
        && (matches!(id, "systemd" | "linux") || r.plan.module == id)
    {
        return Err(Error::blocked(
            "Run sudo foreman updates restore before disabling this module",
        ));
    }
    Ok(())
}
pub fn migrate_runner(ctx: &Context) -> AppResult<bool> {
    if let Some(r) = record(ctx)? {
        schedule::migrate_runner(ctx, &r.job)?;
        return Ok(true);
    }
    Ok(false)
}
#[derive(Serialize, JsonSchema, Default)]
pub struct Status {
    pub schema_version: u32,
    pub categories: Vec<Category>,
    pub issues: Vec<String>,
}
#[derive(Serialize, JsonSchema)]
pub struct Category {
    pub category: String,
    pub provider: String,
    pub policies: Vec<Policy>,
    pub native: Native,
    pub manager: String,
    pub policy: Option<Policy>,
    pub calendar: Option<String>,
    pub next_run: Option<String>,
    pub last_success: Option<DateTime<Utc>>,
    pub last_attempt: Option<schedule::Attempt>,
    pub overdue: bool,
    pub drift: bool,
    pub acknowledged: bool,
}
impl Status {
    pub fn warnings(&self) -> Vec<String> {
        self.issues.clone()
    }
}
fn ack(ctx: &Context) -> PathBuf {
    ctx.paths.observation("updates-ack")
}
fn validate(ctx: &Context, p: &dyn Provider, r: &Record, n: &Native) -> AppResult<schedule::Entry> {
    if !r.active
        || !p.policies().contains(&r.plan.policy)
        || !n.owned
        || n.enabled
        || n.blocker.is_some()
        || r.plan.provider != p.id()
        || r.plan.module != p.module()
        || r.plan.category != p.category()
        || r.plan.fingerprint != n.fingerprint
        || !ctx.module_enabled(p.module())
        || !ctx.module_enabled("systemd")
    {
        return Err(Error::blocked(
            "Automatic update settings changed or recovery is pending. Review sudo foreman updates restore",
        ));
    }
    schedule::verify_updates(ctx, &r.job)
}
pub fn status(ctx: &Context) -> Status {
    let mut s = Status {
        schema_version: 1,
        ..Default::default()
    };
    let saved = match record(ctx) {
        Ok(v) => v,
        Err(e) => {
            s.issues.push(e.message);
            return s;
        }
    };
    let all = providers(ctx);
    if saved
        .as_ref()
        .is_some_and(|r| !all.iter().any(|p| p.id() == r.plan.provider))
    {
        s.issues.push("Enrolled update provider unavailable".into())
    }
    for p in all {
        let r = saved.as_ref().filter(|r| r.plan.provider == p.id());
        let n = match p.inspect(ctx) {
            Ok(n) => n,
            Err(e) => {
                s.issues.push(e.message.clone());
                Native {
                    blocker: Some(e.message),
                    ..Default::default()
                }
            }
        };
        let acknowledged = store::read(&ack(ctx)).ok().flatten() == n.acknowledgement().ok();
        let mut row = Category {
            category: p.category().into(),
            provider: p.id().into(),
            policies: p.policies(),
            manager: if r.is_some() { "Foreman" } else { "System" }.into(),
            policy: r.map(|r| r.plan.policy),
            calendar: r.map(|r| r.job.calendar.clone()),
            next_run: None,
            last_success: r.and_then(|r| r.last_success),
            last_attempt: None,
            overdue: false,
            drift: false,
            acknowledged,
            native: n,
        };
        if let Some(r) = r {
            match validate(ctx, p, r, &row.native) {
                Ok(entry) => {
                    row.next_run = entry.next_run;
                    row.last_attempt = entry.last_attempt;
                    row.overdue = r.plan.overdue_hours > 0
                        && Utc::now() - r.last_success.unwrap_or(r.created)
                            > chrono::TimeDelta::hours(r.plan.overdue_hours);
                    if row.overdue {
                        s.issues.push(
                            "Automatic updates overdue. Inspect foreman updates status".into(),
                        )
                    }
                    if row
                        .last_attempt
                        .as_ref()
                        .and_then(|a| a.result.as_ref())
                        .is_some_and(|r| r.outcome.exit() != 0 && r.outcome != Outcome::Busy)
                    {
                        s.issues.push("Last update job did not complete. Review foreman schedule show automatic-updates".into())
                    }
                }
                Err(e) => {
                    row.drift = true;
                    s.issues.push(e.message)
                }
            }
        } else if row.native.owned {
            row.drift = true;
            s.issues
                .push("Orphaned update override. Inspect native automation".into())
        } else if row.native.enabled && !acknowledged {
            s.issues.push(format!(
                "{} runs independently. Review sudo foreman updates migrate",
                row.native.engine
            ))
        }
        if row.native.running {
            s.issues
                .push("System update activity detected. Package operations may need to wait".into())
        }
        s.categories.push(row)
    }
    s
}
pub fn warnings(ctx: &Context) -> Vec<String> {
    status(ctx).issues
}
pub fn monitor(ctx: &Context) {
    if ctx.dry_run || !ctx.module_enabled("webhook") {
        return;
    }
    if fs::symlink_metadata(path(ctx)).is_err() {
        if let Err(e) = notify::clear_updates(ctx) {
            ctx.err.warn(&e.message);
        }
        return;
    }
    let s = status(ctx);
    let drift = s.categories.iter().any(|r| r.drift) || s.categories.is_empty();
    let overdue = s.categories.iter().any(|r| r.overdue);
    let in_progress = s
        .categories
        .iter()
        .any(|r| r.last_attempt.as_ref().is_some_and(|a| a.result.is_none()));
    let failed = if in_progress {
        None
    } else {
        Some(s.categories.iter().any(|r| {
            r.last_attempt
                .as_ref()
                .and_then(|a| a.result.as_ref())
                .is_some_and(|v| v.outcome.exit() != 0 && v.outcome != Outcome::Busy)
        }))
    };
    if let Err(e) = notify::updates(ctx, [Some(drift), Some(overdue), failed]) {
        ctx.err.warn(&e.message)
    }
}
pub fn run(ctx: &Context, category: Option<&str>) -> AppResult<Report> {
    available(ctx)?;
    let mut r = record(ctx)?
        .ok_or_else(|| Error::blocked("No managed updates. Review sudo foreman updates migrate"))?;
    if category.is_some_and(|s| s != r.plan.category) {
        return Err(Error::blocked("Category is not enrolled"));
    }
    let p = select(&providers(ctx), Some(&r.plan.category))?;
    let _lock = if ctx.dry_run { None } else { Some(p.lock()?) };
    validate(ctx, p, &r, &p.inspect(ctx)?)?;
    let preflight = crate::providers::run(ctx, Step::Preflight, None)?;
    if preflight.outcome.exit() != 0 {
        return Ok(preflight);
    }
    crate::phase_result(ctx, "preflight", &preflight);
    let report = p.execute(ctx, r.plan.policy)?;
    if !ctx.dry_run && matches!(report.outcome, Outcome::Completed | Outcome::Unchanged) {
        r.last_success = Some(Utc::now());
        store::write_json(&path(ctx), &r)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Stub(&'static str, &'static str);
    impl Provider for Stub {
        fn category(&self) -> &'static str {
            self.0
        }
        fn id(&self) -> &'static str {
            self.1
        }
        fn module(&self) -> &'static str {
            self.1
        }
        fn policies(&self) -> Vec<Policy> {
            vec![Policy::Standard]
        }
        fn inspect(&self, _: &Context) -> AppResult<Native> {
            unreachable!()
        }
        fn lock(&self) -> AppResult<fs::File> {
            unreachable!()
        }
        fn transfer(&self, _: bool) -> AppResult<()> {
            unreachable!()
        }
        fn execute(&self, _: &Context, _: Policy) -> AppResult<Report> {
            unreachable!()
        }
    }
    #[test]
    fn selection_never_expands_an_enrollment() {
        let dnf = Stub("packages", "dnf");
        let firmware = Stub("firmware", "fwupd");
        let all: [&dyn Provider; 2] = [&dnf, &firmware];
        assert!(select(&all, None).is_err());
        assert_eq!(select(&all, Some("packages")).unwrap().id(), "dnf");
        assert_eq!(select(&all, Some("firmware")).unwrap().id(), "fwupd");
        assert!(select(&all, Some("unknown")).is_err());
        assert!(select(&[&dnf, &host::Apt], Some("packages")).is_err());
    }
    #[test]
    fn acknowledgement_tracks_interval_and_owner() {
        let mut n = Native {
            enabled: true,
            interval: "1".into(),
            ..Default::default()
        };
        let initial = n.acknowledgement().unwrap();
        n.interval = "2".into();
        assert_ne!(initial, n.acknowledgement().unwrap());
        n.interval = "1".into();
        n.enabled = false;
        assert_ne!(initial, n.acknowledgement().unwrap());
    }
}
