//! Compare the live replica set with operator intent, independently of image updates.
use super::*;
use chrono::{DateTime, Utc};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Policy {
    pub managed: bool,
    pub auto_update: bool,
    pub watch: bool,
    pub notify: bool,
    pub expected: BTreeMap<String, usize>,
    pub ignore: BTreeSet<String>,
    pub integrity: Option<String>,
}
impl Default for Policy {
    fn default() -> Self {
        // Records written before 0.4 already authorised automatic changes.
        Self {
            managed: false,
            auto_update: true,
            watch: true,
            notify: true,
            expected: BTreeMap::new(),
            ignore: BTreeSet::new(),
            integrity: None,
        }
    }
}
impl Policy {
    pub fn validate(&self) -> AppResult<()> {
        if self.expected.iter().any(|(s, n)| {
            !input::service_name(s) || *n == 0 || *n > 2048 || self.ignore.contains(s)
        }) || self.ignore.iter().any(|s| !input::service_name(s))
            || self.managed && (self.integrity.is_none() || self.expected.is_empty())
        {
            return Err(Error::invalid(
                "Invalid stack policy or missing managed integrity record",
            ));
        }
        Ok(())
    }
}

pub(super) fn inventory(containers: &[Container]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for c in containers {
        if let Some(name) = c.service().filter(|s| input::service_name(s)) {
            *counts.entry(name.to_string()).or_default() += 1;
        }
    }
    counts
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub(crate) struct Health {
    pub status: String,
    pub expected: BTreeMap<String, usize>,
    pub ready: usize,
    pub issues: Vec<String>,
    pub checked_at: Option<DateTime<Utc>>,
}
impl Health {
    pub fn unhealthy(&self) -> bool {
        matches!(self.status.as_str(), "degraded" | "down")
    }
    pub fn summary(&self) -> String {
        let total = self.expected.values().sum::<usize>();
        format!("{} · {}/{} ready", self.status, self.ready, total)
    }
}

pub(super) fn observe(policy: &Policy, containers: &[Container], unavailable: bool) -> Health {
    let mut expected = policy.expected.clone();
    let seen = inventory(containers);
    if expected.is_empty() {
        expected = seen.clone();
        expected.retain(|s, _| !policy.ignore.contains(s))
    }
    let mut h = Health {
        expected,
        checked_at: Some(Utc::now()),
        ..Default::default()
    };
    if unavailable {
        h.status = "unknown".into();
        return h;
    }
    let mut application_checked = true;
    for (name, n) in &h.expected {
        let found = seen.get(name).copied().unwrap_or(0);
        if found != *n {
            h.issues
                .push(format!("{name} · expected {n}, found {found}"))
        }
        for c in containers.iter().filter(|c| c.service() == Some(name)) {
            application_checked &= c.has_health_check();
            if let Some(problem) = c.problem() {
                h.issues.push(format!("{name} · {problem}"))
            } else {
                h.ready += 1
            }
        }
    }
    for name in seen
        .keys()
        .filter(|name| !h.expected.contains_key(*name) && !policy.ignore.contains(*name))
    {
        h.issues.push(format!(
            "{name} · unexpected service. Review the expected inventory"
        ))
    }
    h.status = if h.expected.is_empty() || h.ready == 0 {
        "down"
    } else if !h.issues.is_empty() {
        "degraded"
    } else if application_checked {
        "healthy"
    } else {
        "running"
    }
    .into();
    h
}

pub(super) fn policy(ctx: &Context, id: &str, args: super::PolicyArgs) -> AppResult<Report> {
    let mut e = get(ctx, id)?.ok_or_else(|| Error::invalid("Unknown enrolled stack ID"))?;
    let no_flags = !args.auto_update
        && !args.check_only
        && args.watch.is_none()
        && args.notify.is_none()
        && !args.refresh_expected
        && args.expect.is_empty()
        && args.ignore.is_empty();
    if no_flags {
        return Ok(Report::new(
            Outcome::Unchanged,
            format!("No policy changes requested for {id}"),
        ));
    }
    let original = e.policy.clone();
    if args.auto_update {
        e.policy.auto_update = true;
        e.apply_input_policy(ctx);
        if e.policy.managed {
            migration::verify_integrity(&e)?;
        }
        input::audit(&e)?;
        if let Some(warning) = e.input_warning() {
            ctx.err.warn(&warning)
        }
    }
    if args.check_only {
        e.policy.auto_update = false;
    }
    if let Some(watch) = args.watch {
        e.policy.watch = watch;
    }
    if let Some(notify) = args.notify {
        e.policy.notify = notify;
    }
    let mut ignored = BTreeSet::new();
    for name in args.ignore {
        if !input::service_name(&name) {
            return Err(Error::invalid("Invalid service name"));
        }
        ignored.insert(name);
    }
    let mut expected = BTreeMap::new();
    for spec in args.expect {
        let (s, n) = spec
            .split_once('=')
            .ok_or_else(|| Error::invalid("Use --expect SERVICE=COUNT"))?;
        if !input::service_name(s) {
            return Err(Error::invalid("Invalid service name"));
        }
        let count: usize = n
            .parse()
            .map_err(|_| Error::invalid("Invalid replica count"))?;
        if ignored.contains(s) {
            return Err(Error::invalid(format!(
                "Cannot both --expect and --ignore service {s}"
            )));
        }
        expected.insert(s.to_owned(), count);
    }
    if args.refresh_expected || !ignored.is_empty() || !expected.is_empty() {
        restore(&mut e.policy, update::load(ctx, id)?.last_health.as_ref());
    }
    if args.refresh_expected {
        let live = Engine::new(None)?.containers(Some(id), true, 25)?;
        if live.is_empty() || !e.matches(&live) {
            return Err(Error::blocked(
                "Cannot refresh an empty or mismatched project",
            ));
        }
        e.policy.expected = inventory(&live);
        e.policy.ignore.clear();
    }
    for name in ignored {
        e.policy.expected.remove(&name);
        e.policy.ignore.insert(name);
    }
    for (s, count) in expected {
        e.policy.ignore.remove(&s);
        e.policy.expected.insert(s, count);
    }
    if !e.policy.ignore.is_empty() && e.policy.expected.is_empty() {
        return Err(Error::invalid("Keep at least one expected service"));
    }
    e.policy.validate()?;
    if e.policy == original {
        return Ok(Report::new(
            Outcome::Unchanged,
            format!("Policy for {id} is already up to date"),
        ));
    }
    let path = enrollment_path(ctx, id);
    let mut doc = store::read(&path)?
        .ok_or_else(|| Error::failed("Missing enrollment"))?
        .parse::<toml_edit::DocumentMut>()
        .map_err(|_| Error::invalid("Invalid enrollment"))?;
    let policy = toml::to_string(&e.policy)
        .map_err(|_| Error::invalid("Cannot encode policy"))?
        .parse::<toml_edit::DocumentMut>()
        .map_err(|_| Error::invalid("Invalid policy"))?;
    doc["policy"] = toml_edit::Item::Table(policy.into_table());
    store::atomic_write(&path, doc.to_string().as_bytes(), 0o644)?;
    Ok(Report::new(
        Outcome::Completed,
        format!(
            "Saved policy for {id} · {} · health checks {} · notifications {}",
            if e.policy.auto_update {
                "automatic updates"
            } else {
                "check only"
            },
            e.policy.watch,
            e.policy.notify
        ),
    ))
}

pub(super) fn restore(policy: &mut Policy, previous: Option<&Health>) {
    if policy.expected.is_empty()
        && let Some(h) = previous
    {
        policy.expected = h.expected.clone()
    }
}
pub(super) fn check(ctx: &Context, id: &str) -> AppResult<Report> {
    let saved = get(ctx, id)?;
    let mut policy = saved.as_ref().map(|e| e.policy.clone()).unwrap_or_default();
    if saved.is_some() {
        restore(&mut policy, update::load(ctx, id)?.last_health.as_ref());
    }
    let live = Engine::new(None)?.containers(Some(id), true, 25)?;
    if live.is_empty() && saved.is_none() {
        return Err(Error::invalid("Unknown stack ID"));
    }
    let mut h = observe(&policy, &live, false);
    if saved.is_some_and(|e| !e.matches(&live)) {
        h.status = "degraded".into();
        h.issues.push("Project identity changed".into())
    }
    let mut report = Report::new(
        if h.unhealthy() {
            Outcome::Failed
        } else {
            Outcome::Unchanged
        },
        format!("{id} · {}", h.summary()),
    )
    .detail(&h);
    report.warnings = h.issues;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn container(service: &str, health: Option<&str>, restarts: u64, oom: bool) -> Container {
        serde_json::from_value(json!({
            "Id":"app-1", "Image":"123", "RestartCount":restarts,
            "Config":{"Image":"app:stable","Labels":{"com.docker.compose.service":service}},
            "State":{"Running":true,"Restarting":false,"Paused":false,"StartedAt":Utc::now(),
                "OOMKilled":oom,"Health":health.map(|s|json!({"Status":s}))}
        }))
        .unwrap()
    }

    #[test]
    fn learns_legacy_counts_and_preserves_update_authority() {
        let legacy: Enrollment = toml::from_str(
            r#"
schema_version=1
project="example"
workdir="/srv/example"
files=["/srv/example/compose.yaml"]
"#,
        )
        .unwrap();
        let mut policy = legacy.policy;
        assert!(policy.auto_update && !policy.managed && policy.watch);
        let first = observe(&policy, &[container("web", None, 0, false)], false);
        assert_eq!(first.status, "running");
        restore(&mut policy, Some(&first));
        assert_eq!(observe(&policy, &[], false).status, "down");
        assert_eq!(observe(&policy, &[], true).status, "unknown");
    }

    #[test]
    fn checks_only_expected_services_and_distinguishes_running_and_healthy() {
        let p = Policy {
            expected: BTreeMap::from([("web".into(), 1)]),
            ignore: BTreeSet::from(["job".into()]),
            ..Default::default()
        };
        let healthy = || container("web", Some("healthy"), 0, false);
        assert_eq!(
            observe(&p, &[healthy(), container("job", None, 0, true)], false).status,
            "healthy"
        );
        assert_eq!(
            observe(&p, &[healthy(), healthy()], false).status,
            "degraded"
        );
        assert_eq!(
            observe(&p, &[healthy(), container("other", None, 0, false)], false).status,
            "degraded"
        );
        for c in [
            container("web", Some("unhealthy"), 0, false),
            container("web", None, 3, false),
            container("web", None, 0, true),
        ] {
            assert!(observe(&p, &[c], false).unhealthy());
        }
    }

    #[test]
    fn rejects_inconsistent_intent() {
        let mut p = Policy {
            managed: true,
            ..Default::default()
        };
        assert!(p.validate().is_err());
        p.managed = false;
        p.expected.insert("app".into(), 0);
        assert!(p.validate().is_err());
        p.expected.insert("app".into(), 1);
        p.ignore.insert("app".into());
        assert!(p.validate().is_err());
    }
}
