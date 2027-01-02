//! Interactive OOBE setup wizard (`foreman setup [section]`).

mod config_edit;
mod sections;

use crate::ui::wizard::{Backend, Wizard};
use crate::{
    AppResult, Config, Context, Error, Outcome, VERSION, cycle, docker, notify, schedule, store,
    systemd, updates,
};
use config_edit::{ConfigPatch, PreparedConfig};
use std::fmt;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
pub enum Section {
    /// Reboot policy, maintenance window, watched services, and host safeguards.
    Host,
    /// Recurring systemd maintenance schedule.
    Schedule,
    /// Native automatic updates inspection and handover.
    Updates,
    /// Docker Compose stack discovery, check-only enrollment, and image cleanup.
    Docker,
    /// HTTPS webhook alerts and dead-man's-switch heartbeats.
    Notifications,
}

impl Section {
    pub fn label(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Schedule => "schedule",
            Self::Updates => "updates",
            Self::Docker => "docker",
            Self::Notifications => "notifications",
        }
    }
}

#[derive(Debug, clap::Args)]
pub struct Options {
    /// Configure one setup area directly (omit for full guided onboarding).
    #[arg(value_enum)]
    pub section: Option<Section>,
    /// Preview prompts and planned changes without writing files or timers.
    #[arg(long)]
    pub dry_run: bool,
}

pub(crate) struct SecretWrite {
    pub path: PathBuf,
    pub value: String,
}

impl fmt::Debug for SecretWrite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretWrite")
            .field("path", &self.path)
            .field("value", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PlannedSchedule {
    pub name: String,
    pub calendar: String,
    pub run: crate::Step,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PlannedUpdates {
    Acknowledge {
        category: String,
        provider: String,
    },
    Handover {
        category: String,
        provider: String,
        policy: updates::Policy,
        calendar: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PlannedDockerStack {
    pub id: String,
    pub workdir: PathBuf,
    pub files: Vec<PathBuf>,
}

#[derive(Debug, Default)]
pub(crate) struct SetupPlan {
    pub patch: ConfigPatch,
    pub secrets: Vec<SecretWrite>,
    pub schedule: Option<PlannedSchedule>,
    pub updates: Option<PlannedUpdates>,
    pub docker_enroll: Vec<PlannedDockerStack>,
    pub enable_notify_timer: bool,
    pub active_webhook: Option<PathBuf>,
    pub active_heartbeat: Option<PathBuf>,
    pub deferred_commands: Vec<String>,
    pub suggested_commands: Vec<String>,
}

impl SetupPlan {
    pub fn defer(&mut self, cmd: impl Into<String>) {
        let cmd = cmd.into();
        if !self.deferred_commands.contains(&cmd) {
            self.deferred_commands.push(cmd);
        }
    }

    pub fn suggest(&mut self, cmd: impl Into<String>) {
        let cmd = cmd.into();
        if !self.suggested_commands.contains(&cmd) {
            self.suggested_commands.push(cmd);
        }
    }

    fn has_mutations(&self, prepared: &PreparedConfig) -> bool {
        prepared.updated_toml.is_some()
            || !self.secrets.is_empty()
            || self.schedule.is_some()
            || self.updates.is_some()
            || !self.docker_enroll.is_empty()
            || self.enable_notify_timer
    }

    fn review_lines(&self, prepared: &PreparedConfig) -> Vec<String> {
        let mut lines = Vec::new();
        if prepared.updated_toml.is_some() {
            let sections = prepared
                .touched_tables
                .iter()
                .map(|s| format!("[{s}]"))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!(
                "Config: {} (update {sections})",
                prepared.path.display()
            ));
        }
        for secret in &self.secrets {
            lines.push(format!(
                "Credential: {} (0600, value hidden)",
                secret.path.display()
            ));
        }
        if let Some(sched) = &self.schedule {
            lines.push(format!(
                "Schedule: {} · {} ({})",
                sched.name,
                sched.calendar,
                sched.run.name()
            ));
        }
        if let Some(upd) = &self.updates {
            match upd {
                PlannedUpdates::Acknowledge { provider, .. } => {
                    lines.push(format!(
                        "Automatic updates: keep {provider} system management (record acknowledgement)"
                    ));
                }
                PlannedUpdates::Handover {
                    provider,
                    policy,
                    calendar,
                    ..
                } => {
                    let pol = match policy {
                        updates::Policy::Standard => "Standard",
                        updates::Policy::Full => "Full",
                    };
                    lines.push(format!(
                        "Automatic updates: transfer {provider} to Foreman ({pol} · {calendar})"
                    ));
                }
            }
        }
        if !self.docker_enroll.is_empty() {
            let ids = self
                .docker_enroll
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("Docker Compose: enroll check-only ({ids})"));
        }
        if self.enable_notify_timer {
            lines.push(format!("Timer: enable and start {}", systemd::NOTIFY_TIMER));
        }
        if !self.deferred_commands.is_empty() {
            lines.push(format!(
                "Deferred for later: {}",
                self.deferred_commands.join(" · ")
            ));
        }
        lines
    }

    fn next_steps(&self) -> Vec<String> {
        let mut steps = vec![
            "foreman status".to_owned(),
            "sudo foreman run --dry-run --no-reboot".to_owned(),
        ];
        for cmd in &self.suggested_commands {
            if !steps.contains(cmd) {
                steps.push(cmd.clone());
            }
        }
        for cmd in &self.deferred_commands {
            if !steps.contains(cmd) {
                steps.push(cmd.clone());
            }
        }
        steps
    }
}

pub fn run(ctx: &Context<'_>, options: Options) -> AppResult<Outcome> {
    if !options.dry_run && !crate::is_root() {
        return Err(Error::invalid(
            "Use sudo to run interactive setup, or add --dry-run to preview without changes",
        ));
    }
    let mut wiz = Wizard::tty(ctx.out)?;
    run_with_wizard(ctx, &options, &mut wiz)
}

pub(crate) fn run_with_wizard<B: Backend>(
    ctx: &Context<'_>,
    options: &Options,
    wiz: &mut Wizard<B>,
) -> AppResult<Outcome> {
    let title = match (options.section, options.dry_run) {
        (None, false) => format!("Foreman setup · v{VERSION}"),
        (None, true) => format!("Foreman setup preview · v{VERSION} (dry run)"),
        (Some(sec), false) => format!("Foreman setup · {} · v{VERSION}", sec.label()),
        (Some(sec), true) => format!("Foreman setup · {} · v{VERSION} (dry run)", sec.label()),
    };
    wiz.intro(&title)?;
    wiz.note(
        "Detected host",
        &sections::host_summary_lines(ctx, options.dry_run),
    )?;

    let mut plan = SetupPlan::default();
    if let Some(sec) = options.section {
        sections::run_section(ctx, sec, wiz, &mut plan, false)?;
    } else {
        for sec in [
            Section::Host,
            Section::Schedule,
            Section::Updates,
            Section::Docker,
            Section::Notifications,
        ] {
            sections::run_section(ctx, sec, wiz, &mut plan, true)?;
        }
    }

    let prepared = config_edit::prepare(ctx.paths, &plan.patch)?;
    for warning in &prepared.override_warnings {
        wiz.step_warn(warning)?;
    }

    let next_steps = plan.next_steps();
    if !plan.has_mutations(&prepared) {
        wiz.note(
            "Review planned changes",
            &["No configuration, schedule, or enrollment changes needed.".into()],
        )?;
        if !options.dry_run && (plan.active_webhook.is_some() || plan.active_heartbeat.is_some()) {
            maybe_send_test_pings(&plan, wiz)?;
        }
        wiz.outro("Foreman setup unchanged", &next_steps)?;
        return Ok(Outcome::Unchanged);
    }

    wiz.note("Review planned changes", &plan.review_lines(&prepared))?;

    if options.dry_run {
        wiz.outro("Dry run complete — no changes were written", &next_steps)?;
        return Ok(Outcome::Completed);
    }

    if !wiz.confirm("Apply these changes now?", true)? {
        wiz.outro("Setup cancelled — no changes were written", &[])?;
        return Err(Error::blocked("Setup cancelled"));
    }

    commit(ctx, &plan, &prepared, wiz)?;
    maybe_send_test_pings(&plan, wiz)?;
    wiz.outro("Foreman setup complete", &next_steps)?;
    Ok(Outcome::Completed)
}

fn commit<B: Backend>(
    ctx: &Context<'_>,
    plan: &SetupPlan,
    prepared: &PreparedConfig,
    wiz: &mut Wizard<B>,
) -> AppResult<()> {
    let _lock = store::lock(&ctx.paths.lock)?;
    cycle::reject_pending(ctx)?;
    if !plan.docker_enroll.is_empty() {
        docker::guard(ctx)?;
    }

    for secret in &plan.secrets {
        write_secret_file(ctx.paths, secret)?;
        wiz.step_ok(&format!("Saved {} (0600)", secret.path.display()))?;
    }

    let reloaded_config;
    let commit_ctx = if let Some(toml_text) = &prepared.updated_toml {
        store::atomic_write(&prepared.path, toml_text.as_bytes(), 0o644)?;
        reloaded_config = Config::load(ctx.paths)?;
        wiz.step_ok(&format!("Updated {}", prepared.path.display()))?;
        Context {
            config: &reloaded_config,
            ..*ctx
        }
    } else {
        *ctx
    };

    if let Some(sched) = &plan.schedule {
        let exists = schedule::load(&commit_ctx, &sched.name).is_ok();
        let report = if exists {
            let edit = schedule::command(
                &commit_ctx,
                schedule::Action::Edit {
                    name: sched.name.clone(),
                    calendar: Some(sched.calendar.clone()),
                    run: Some(sched.run),
                    reboot: Some(schedule::JobReboot::Inherit),
                },
            )?;
            let current = schedule::load(&commit_ctx, &sched.name)?;
            if !current.enabled {
                schedule::command(
                    &commit_ctx,
                    schedule::Action::Enable {
                        name: sched.name.clone(),
                    },
                )?
            } else {
                edit
            }
        } else {
            schedule::command(
                &commit_ctx,
                schedule::Action::Add {
                    name: sched.name.clone(),
                    calendar: sched.calendar.clone(),
                    run: sched.run,
                    reboot: schedule::JobReboot::Inherit,
                },
            )?
        };
        for warning in &report.warnings {
            wiz.step_warn(warning)?;
        }
        wiz.step_ok(&report.summary)?;
    }

    if let Some(upd) = &plan.updates {
        let report = match upd {
            PlannedUpdates::Acknowledge { category, .. } => {
                updates::acknowledge_native(&commit_ctx, Some(category))?
            }
            PlannedUpdates::Handover {
                category,
                policy,
                calendar,
                ..
            } => updates::apply_handover_locked(&commit_ctx, Some(category), *policy, calendar)?,
        };
        for warning in &report.warnings {
            wiz.step_warn(warning)?;
        }
        wiz.step_ok(&report.summary)?;
    }

    for stack in &plan.docker_enroll {
        let report = docker::enroll_discovered_check_only(
            &commit_ctx,
            &stack.id,
            &stack.workdir,
            &stack.files,
        )?;
        for warning in &report.warnings {
            wiz.step_warn(warning)?;
        }
        wiz.step_ok(&report.summary)?;
    }

    if plan.enable_notify_timer {
        systemd::enable_notify_timer(&commit_ctx)?;
        wiz.step_ok(&format!("Enabled {}", systemd::NOTIFY_TIMER))?;
    }

    Ok(())
}

fn maybe_send_test_pings<B: Backend>(plan: &SetupPlan, wiz: &mut Wizard<B>) -> AppResult<()> {
    let has_wh = plan.active_webhook.as_ref().is_some_and(|p| p.is_file());
    let has_hb = plan.active_heartbeat.as_ref().is_some_and(|p| p.is_file());
    if !has_wh && !has_hb {
        return Ok(());
    }
    if !wiz.confirm("Send a test notification ping now?", false)? {
        return Ok(());
    }
    if let Some(path) = plan.active_webhook.as_ref().filter(|p| p.is_file()) {
        match notify::test_webhook(path) {
            Ok(()) => wiz.step_ok("Webhook test ping delivered (HTTPS 2xx)")?,
            Err(err) => wiz.step_warn(&format!("Webhook test ping failed: {err}"))?,
        }
    }
    if let Some(path) = plan.active_heartbeat.as_ref().filter(|p| p.is_file()) {
        match notify::test_heartbeat(path) {
            Ok(()) => wiz.step_ok("Heartbeat test ping delivered (HTTPS 2xx)")?,
            Err(err) => wiz.step_warn(&format!("Heartbeat test ping failed: {err}"))?,
        }
    }
    Ok(())
}

fn write_secret_file(paths: &crate::Paths, secret: &SecretWrite) -> AppResult<()> {
    if !secret.path.is_absolute() {
        return Err(Error::invalid("Secret credential path must be absolute"));
    }
    let parent = secret
        .path
        .parent()
        .ok_or_else(|| Error::invalid("Secret credential path needs a parent directory"))?;
    store::check_protected_parent(parent)?;
    if !parent.exists() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(parent)?;
    }
    if parent == paths.config_dir.join("secrets") {
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    let payload = format!("{}\n", secret.value.trim());
    store::atomic_write(&secret.path, payload.as_bytes(), 0o600)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Paths;
    use crate::config::RebootConfig;
    use crate::host::Host;
    use crate::ui::Terminal;
    use crate::ui::wizard::test_support::ScriptBackend;
    use crate::ui::wizard::{Glyphs, Key};

    fn test_host(profile: &'static str, systemd: bool) -> Host {
        Host {
            profile,
            systemd,
            hostname: "chromebook".into(),
            kernel: "6.8.0-55-generic".into(),
            architecture: "x86_64",
            os: "Ubuntu 24.04.5 LTS".into(),
            pi_model: None,
            bootloader: None,
        }
    }

    fn test_paths(dir: &std::path::Path) -> Paths {
        Paths {
            config_dir: dir.join("etc"),
            state_dir: dir.join("state"),
            lock: dir.join("run/maintenance.lock"),
            units: dir.join("units"),
        }
    }

    fn test_ctx<'a>(
        config: &'a Config,
        paths: &'a Paths,
        host: &'a Host,
        dry_run: bool,
    ) -> Context<'a> {
        let term = Terminal {
            width: 80,
            color: false,
            full: true,
            verbose: false,
        };
        Context {
            config,
            paths,
            dry_run,
            host,
            out: term,
            err: term,
            progress: false,
        }
    }

    #[test]
    fn default_schedule_time_stays_inside_reboot_window() {
        assert_eq!(sections::default_schedule_time("03:00-05:00"), "03:30:00");
        assert_eq!(sections::default_schedule_time("02:00-04:00"), "02:30:00");
        assert_eq!(sections::default_schedule_time("04:00-06:00"), "04:30:00");
        assert_eq!(sections::default_schedule_time(""), "03:30:00");
        let wrap = RebootConfig {
            window: "23:50-00:10".into(),
            ..Default::default()
        };
        let slot = chrono::NaiveTime::parse_from_str(
            &sections::default_schedule_time("23:50-00:10"),
            "%H:%M:%S",
        )
        .unwrap();
        assert!(wrap.in_window(slot).unwrap());
    }

    #[test]
    fn dry_run_host_setup_performs_zero_filesystem_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        let config = Config::default();
        let host = test_host("ubuntu", false);
        let ctx = test_ctx(&config, &paths, &host, true);

        // Host section on Ubuntu (no systemd): Auto reboot -> 02:00-04:00 -> services -> needrestart list
        let keys = [
            Key::Enter, // Automatic within maintenance window
            Key::Down,
            Key::Enter, // 02:00-04:00
            Key::Enter, // watch_services (ssh)
            Key::Enter, // Ubuntu needrestart_mode = list
        ];
        let mut wiz =
            Wizard::with_backend(ScriptBackend::new(80, false, true, &Glyphs::UTF8, keys));
        let outcome = run_with_wizard(
            &ctx,
            &Options {
                section: Some(Section::Host),
                dry_run: true,
            },
            &mut wiz,
        )
        .unwrap();
        assert_eq!(outcome, Outcome::Completed);
        assert!(!paths.config_dir.exists());
        let out = wiz.into_backend().output;
        assert!(out.contains("Dry run complete"));
        assert!(out.contains("[reboot]"));
    }

    #[test]
    fn notifications_setup_writes_0700_dir_and_0600_secret_without_leaking_url() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        fs::create_dir_all(&paths.config_dir).unwrap();
        fs::write(
            paths.config_dir.join("config.toml"),
            "# Preserved header\n[reboot]\nmode = \"auto\"\n",
        )
        .unwrap();
        let config = Config::load(&paths).unwrap();
        let host = test_host("debian", false);
        let ctx = test_ctx(&config, &paths, &host, false);

        let secret_url = "https://notify.corp.invalid/private-secret-token-xyz123";
        let keys: Vec<Key> = [Key::Enter] // multi_select: Webhook alerts (preselected)
            .into_iter()
            .chain(secret_url.chars().map(Key::Char))
            .chain([
                Key::Enter, // submit webhook URL
                Key::Enter, // stale_reboot_days = 3 days
                Key::Enter, // Apply these changes now? -> Yes (default true)
                Key::Enter, // Send a test notification ping now? -> No (default false)
            ])
            .collect();

        let mut wiz =
            Wizard::with_backend(ScriptBackend::new(80, false, true, &Glyphs::UTF8, keys));
        let outcome = run_with_wizard(
            &ctx,
            &Options {
                section: Some(Section::Notifications),
                dry_run: false,
            },
            &mut wiz,
        )
        .unwrap();
        assert_eq!(outcome, Outcome::Completed);

        let out = wiz.into_backend().output;
        assert!(!out.contains("private-secret-token"));
        assert!(!out.contains("notify.corp.invalid"));

        let secrets_dir = paths.config_dir.join("secrets");
        let secret_file = secrets_dir.join("webhook-url");
        assert_eq!(
            fs::metadata(&secrets_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&secret_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::read_to_string(&secret_file).unwrap(),
            format!("{secret_url}\n")
        );
        let saved_toml = fs::read_to_string(paths.config_dir.join("config.toml")).unwrap();
        assert!(saved_toml.contains("# Preserved header"));
        assert!(saved_toml.contains("webhook_url_file"));

        // Re-running notifications and pressing Enter to keep existing credential is idempotent.
        let reloaded = Config::load(&paths).unwrap();
        let ctx2 = test_ctx(&reloaded, &paths, &host, false);
        let rerun_keys = [
            Key::Enter, // Webhook alerts (preselected)
            Key::Enter, // blank -> Keep existing credential
            Key::Enter, // 3 days
            Key::Enter, // Send a test ping now? -> No
        ];
        let mut wiz2 = Wizard::with_backend(ScriptBackend::new(
            80,
            false,
            true,
            &Glyphs::UTF8,
            rerun_keys,
        ));
        let outcome2 = run_with_wizard(
            &ctx2,
            &Options {
                section: Some(Section::Notifications),
                dry_run: false,
            },
            &mut wiz2,
        )
        .unwrap();
        assert_eq!(outcome2, Outcome::Unchanged);
    }

    #[test]
    fn cancelling_at_final_confirmation_leaves_config_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        let config = Config::default();
        let host = test_host("debian", false);
        let ctx = test_ctx(&config, &paths, &host, false);

        let keys = [
            Key::Down,
            Key::Enter, // Never reboot automatically
            Key::Char('n'),
            Key::Enter, // Apply these changes now? -> No
        ];
        let mut wiz =
            Wizard::with_backend(ScriptBackend::new(80, false, true, &Glyphs::UTF8, keys));
        let err = run_with_wizard(
            &ctx,
            &Options {
                section: Some(Section::Host),
                dry_run: false,
            },
            &mut wiz,
        )
        .unwrap_err();
        assert_eq!(err.outcome, Outcome::Blocked);
        assert!(!paths.config_dir.join("config.toml").exists());
    }

    #[test]
    fn full_oobe_flow_defers_skipped_optional_sections_to_next_steps() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = test_paths(tmp.path());
        let mut config = Config::default();
        config.modules.insert("docker".into(), false);
        let host = test_host("ubuntu", false);
        let ctx = test_ctx(&config, &paths, &host, false);

        // Full OOBE (section: None) on Ubuntu without systemd and with docker disabled:
        // 1. Host: Never reboot -> Ubuntu needrestart = list
        // 2. Schedule: auto-skipped note (systemd=false)
        // 3. Updates: auto-skipped (systemd=false)
        // 4. Docker: auto-skipped (docker module disabled)
        // 5. Notifications gate: default is Skip for now (index 1) -> Enter
        // 6. Confirm apply: Enter (Yes)
        let keys = [
            Key::Down,
            Key::Enter, // Never reboot automatically
            Key::Enter, // Ubuntu needrestart = list
            Key::Enter, // Notifications: Skip for now
            Key::Enter, // Apply these changes now? -> Yes
        ];
        let mut wiz =
            Wizard::with_backend(ScriptBackend::new(60, false, true, &Glyphs::UTF8, keys));
        let outcome = run_with_wizard(
            &ctx,
            &Options {
                section: None,
                dry_run: false,
            },
            &mut wiz,
        )
        .unwrap();
        assert_eq!(outcome, Outcome::Completed);
        let out = wiz.into_backend().output;
        assert!(out.contains("Foreman setup complete"));
        assert!(out.contains("sudo foreman setup notifications"));
        let saved = fs::read_to_string(paths.config_dir.join("config.toml")).unwrap();
        assert!(saved.contains("mode = \"never\""));
        assert!(saved.contains("needrestart_mode = \"list\""));
    }
}
