use crate::{AppResult, Context, Error, Outcome, Report, host, process, store};
use chrono::{DateTime, TimeDelta, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Cycle,
    Rollback,
    StaleReboot,
    Heartbeat,
    StackDegraded,
    StackRecovered,
    StackDrift,
    UpdateAvailable,
    MigrationCompleted,
    MigrationFailed,
    MigrationRolledBack,
    UpdatesDrift,
    UpdatesOverdue,
    UpdatesFailed,
    UpdatesRecovered,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(crate) struct Event {
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_id: Option<String>,
    outcome: Option<Outcome>,
    schedule: Option<String>,
    pub at: DateTime<Utc>,
    pub attempts: u8,
    pub last_attempt: Option<DateTime<Utc>>,
    pub delivered: bool,
}

impl Event {
    fn new(kind: Kind, outcome: Option<Outcome>, schedule: Option<String>) -> Self {
        Self {
            kind,
            stack_id: None,
            outcome,
            schedule,
            at: Utc::now(),
            attempts: 0,
            last_attempt: None,
            delivered: false,
        }
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct State {
    schema_version: u32,
    reboot_observed_at: Option<DateTime<Utc>>,
    stale_queued: bool,
    #[serde(default)]
    update_alerts: [bool; 3],
    events: Vec<Event>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            schema_version: 1,
            reboot_observed_at: None,
            stale_queued: false,
            update_alerts: [false; 3],
            events: vec![],
        }
    }
}

impl State {
    pub fn reboot_observed_at(&self) -> Option<DateTime<Utc>> {
        self.reboot_observed_at
    }

    pub fn latest_event(&self) -> Option<&Event> {
        self.events.last()
    }
}

pub fn status(ctx: &Context<'_>) -> AppResult<State> {
    let state: State =
        store::read_json(&ctx.paths.observation("notifications-v1.json"))?.unwrap_or_default();
    if state.schema_version != 1 {
        return Err(Error::invalid("Unsupported notification state"));
    }
    Ok(state)
}

pub fn cycle(ctx: &Context<'_>, outcome: Outcome, schedule: Option<&str>) -> AppResult<()> {
    update(ctx, |state| {
        if ctx.module_enabled("webhook") {
            state.events.push(Event::new(
                Kind::Cycle,
                Some(outcome),
                schedule.map(str::to_owned),
            ));
        }
        if outcome.exit() == 0 {
            push_heartbeat(ctx, state, schedule);
        }
    })
}

pub fn scheduled_step(ctx: &Context<'_>, outcome: Outcome, schedule: &str) -> AppResult<()> {
    update(ctx, |state| {
        if outcome.exit() == 0 && outcome != Outcome::Skipped {
            push_heartbeat(ctx, state, Some(schedule));
        }
    })
}

fn push_heartbeat(ctx: &Context<'_>, state: &mut State, schedule: Option<&str>) {
    if ctx.module_enabled("heartbeat")
        && schedule.is_some()
        && ctx.config.notifications.heartbeat_schedule.as_deref() == schedule
    {
        state.events.push(Event::new(
            Kind::Heartbeat,
            Some(Outcome::Completed),
            schedule.map(str::to_owned),
        ));
    }
}

pub fn rollback(ctx: &Context<'_>, report: &Report) -> AppResult<()> {
    if !ctx.module_enabled("webhook") || !contains_rollback(&report.details) {
        return Ok(());
    }
    update(ctx, |state| {
        state
            .events
            .push(Event::new(Kind::Rollback, Some(report.outcome), None));
    })
}

fn contains_rollback(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(text) => matches!(
            text.as_str(),
            "rolled_back" | "rollback_failed" | "rolled-back" | "rollback-failed"
        ),
        serde_json::Value::Array(values) => values.iter().any(contains_rollback),
        serde_json::Value::Object(fields) => fields.values().any(contains_rollback),
        _ => false,
    }
}

pub fn tick(ctx: &Context<'_>) -> AppResult<()> {
    crate::updates::monitor(ctx);
    update(ctx, |_| {})
}

fn update(ctx: &Context<'_>, enqueue: impl FnOnce(&mut State)) -> AppResult<()> {
    if ctx.dry_run || (!ctx.module_enabled("webhook") && !ctx.module_enabled("heartbeat")) {
        return Ok(());
    }

    if let Some(runtime) = ctx.paths.lock.parent() {
        store::check_protected_parent(runtime)?;
        std::fs::create_dir_all(runtime)?;
    }
    let path = ctx.paths.observation("notifications-v1.json");
    let _guard = store::open_lock(&path.with_extension("lock"))?;
    let mut state = status(ctx)?;
    enqueue(&mut state);
    let now = Utc::now();
    if ctx.module_enabled("webhook") {
        if host::reboot_status(ctx).needed {
            let observed = *state.reboot_observed_at.get_or_insert(now);
            if !state.stale_queued
                && now - observed
                    >= TimeDelta::days(i64::from(ctx.config.notifications.stale_reboot_days))
            {
                state.events.push(Event::new(Kind::StaleReboot, None, None));
                state.stale_queued = true;
            }
        } else {
            state.reboot_observed_at = None;
            state.stale_queued = false;
            state
                .events
                .retain(|event| event.kind != Kind::StaleReboot || event.delivered);
        }
    }

    if state.events.len() > 64 {
        state.events.drain(..state.events.len() - 64);
    }
    store::write_json(&path, &state)?;
    let config = &ctx.config.notifications;
    for event in state
        .events
        .iter_mut()
        .rev()
        .filter(|event| {
            let enabled = if event.kind == Kind::Heartbeat {
                ctx.module_enabled("heartbeat") && config.heartbeat_url_file.is_some()
            } else {
                ctx.module_enabled("webhook") && config.webhook_url_file.is_some()
            };
            enabled
                && !event.delivered
                && event.attempts < 3
                && event
                    .last_attempt
                    .is_none_or(|last| now - last >= TimeDelta::minutes(15))
        })
        .take(3)
    {
        let credential = if event.kind == Kind::Heartbeat {
            &config.heartbeat_url_file
        } else {
            &config.webhook_url_file
        };
        if let Some(credential) = credential {
            event.attempts += 1;
            event.last_attempt = Some(now);
            match send(event, credential) {
                Ok(()) => event.delivered = true,
                Err(error) => {
                    event.delivered = false;
                    ctx.err.warn(&format!("Notification delivery: {error}"));
                }
            }
        }
    }
    store::write_json(&path, &state)
}

pub(crate) fn validate_https_url(url: &str) -> Result<(), String> {
    if url.is_empty() {
        return Err("Enter an HTTPS endpoint URL".into());
    }
    if url.len() > 4096 {
        return Err("Endpoint URL exceeds 4096 bytes".into());
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return Err("Endpoint URL must start with https://".into());
    };
    if rest.is_empty() || rest.starts_with('/') {
        return Err("Endpoint URL must include a hostname after https://".into());
    }
    if url
        .bytes()
        .any(|byte| !byte.is_ascii_graphic() || matches!(byte, b'"' | b'\\'))
    {
        return Err(
            "Endpoint URL must contain only printable ASCII without spaces, quotes, or backslashes"
                .into(),
        );
    }
    Ok(())
}

fn deliver_https(credential: &Path, json_body: Option<&str>) -> AppResult<()> {
    store::trusted_file(credential)?;
    let metadata = std::fs::metadata(credential)?;
    if metadata.mode() & 0o077 != 0 || metadata.size() > 4096 {
        return Err(Error::invalid(
            "Notification credential must be a small private file",
        ));
    }
    let raw = std::fs::read_to_string(credential)?;
    let url = raw.trim();
    if validate_https_url(url).is_err() {
        return Err(Error::invalid("Notification endpoint must be an HTTPS URL"));
    }

    let run_dir = Path::new("/run/foreman");
    store::check_protected_parent(run_dir)?;
    std::fs::create_dir_all(run_dir)?;
    let mut config = tempfile::NamedTempFile::new_in(run_dir)?;
    writeln!(config, "url = \"{url}\"")?;
    let config_path = config
        .path()
        .to_str()
        .ok_or_else(|| Error::failed("Invalid temporary path"))?;
    let mut args = vec![
        "--disable",
        "--config",
        config_path,
        "--silent",
        "--fail",
        "--max-time",
        "8",
        "--proto",
        "=https",
        "--output",
        "/dev/null",
        "--write-out",
        "%{http_code}",
    ];
    if let Some(data) = json_body {
        args.extend([
            "--header",
            "Content-Type: application/json",
            "--data-binary",
            data,
        ]);
    }
    let response = process::run("curl", &args, Duration::from_secs(10))?;
    let status: u16 = response.stdout.trim().parse().unwrap_or_default();
    if !response.success || !(200..300).contains(&status) {
        return Err(Error::failed("Notification delivery failed"));
    }
    Ok(())
}

fn send(event: &Event, credential: &Path) -> AppResult<()> {
    let data = if event.kind == Kind::Heartbeat {
        None
    } else {
        Some(serde_json::to_string(&serde_json::json!({
            "schema_version": 1,
            "kind": event.kind, "stack_id":event.stack_id,
            "outcome": event.outcome,
            "schedule": event.schedule,
            "at": event.at,
        }))?)
    };
    deliver_https(credential, data.as_deref())
}

pub(crate) fn test_webhook(credential: &Path) -> AppResult<()> {
    let data = serde_json::to_string(&serde_json::json!({
        "schema_version": 1,
        "kind": "test",
        "stack_id": serde_json::Value::Null,
        "outcome": "completed",
        "schedule": serde_json::Value::Null,
        "at": Utc::now(),
    }))?;
    deliver_https(credential, Some(&data))
}

pub(crate) fn test_heartbeat(credential: &Path) -> AppResult<()> {
    deliver_https(credential, None)
}

pub(crate) fn stack(ctx: &Context, id: &str, kind: Kind) -> AppResult<()> {
    if !ctx.module_enabled("webhook") {
        return Ok(());
    }
    update(ctx, |state| {
        let mut event = Event::new(kind, None, None);
        event.stack_id = Some(id.into());
        state.events.push(event)
    })
}

pub fn updates(ctx: &Context, flags: [Option<bool>; 3]) -> AppResult<()> {
    update(ctx, |s| {
        let mut next = s.update_alerts;
        for (index, kind) in [
            Kind::UpdatesDrift,
            Kind::UpdatesOverdue,
            Kind::UpdatesFailed,
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(active) = flags[index] {
                if active && !s.update_alerts[index] {
                    s.events
                        .push(Event::new(kind, None, Some(crate::updates::NAME.into())))
                }
                next[index] = active;
            }
        }
        if next == [false; 3] && next != s.update_alerts {
            s.events.push(Event::new(
                Kind::UpdatesRecovered,
                None,
                Some(crate::updates::NAME.into()),
            ))
        }
        s.update_alerts = next;
    })
}

pub fn clear_updates(ctx: &Context) -> AppResult<()> {
    if ctx.dry_run || (!ctx.module_enabled("webhook") && !ctx.module_enabled("heartbeat")) {
        return Ok(());
    }
    if status(ctx)?.update_alerts == [false; 3] {
        return Ok(());
    }
    update(ctx, |s| {
        s.update_alerts = [false; 3];
    })
}
