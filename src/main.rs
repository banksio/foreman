mod config;
mod cycle;
mod docker;
mod host;
mod model;
mod notify;
mod podman;
mod process;
mod providers;
mod schedule;
mod store;
mod systemd;
mod ui;
mod updater;
mod updates;
use ui::progress::emit_provider_event;
use ui::{Terminal, View, phase_result};

use clap::builder::Styles;
use clap::builder::styling::{AnsiColor, Effects};
use clap::{Args, ColorChoice, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use model::RebootMode;
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

pub use config::Config;
pub use model::{AppResult, Error, Outcome, Report, Step};
pub use store::Paths;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const STYLES: Styles = Styles::styled()
    .header(AnsiColor::Green.on_default().effects(Effects::BOLD))
    .usage(AnsiColor::Green.on_default().effects(Effects::BOLD))
    .literal(AnsiColor::Cyan.on_default().effects(Effects::BOLD))
    .placeholder(AnsiColor::Cyan.on_default())
    .error(AnsiColor::Red.on_default().effects(Effects::BOLD));

/// Local maintenance for Debian-family hosts.
#[derive(Debug, Parser)]
#[command(version, arg_required_else_help = true, styles = STYLES, after_help="Inspect\n  foreman status\n  foreman updates status\n  foreman docker stacks\n  foreman podman units\n  foreman modules list\n\nMaintain\n  sudo foreman run --dry-run --no-reboot\n  foreman schedule list\n\nUse sudo for changes. Add --help to any command for details.")]
struct Cli {
    #[arg(
        long,
        global = true,
        help = "JSON for status, updates status, schedule list, docker stacks, podman units and modules list"
    )]
    json: bool,
    #[arg(
        long,
        short,
        global = true,
        help = "Show provider and operation details"
    )]
    verbose: bool,
    #[arg(
        long,
        global = true,
        value_enum,
        default_value = "auto",
        help = "Control terminal colour"
    )]
    color: Colors,
    #[arg(long, global = true, help = "Suppress activity indicators")]
    no_progress: bool,
    #[arg(long, global = true, help = "Show complete paths in tables")]
    no_truncate: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, Debug, Default, ValueEnum)]
enum Colors {
    #[default]
    Auto,
    Always,
    Never,
}

impl Colors {
    fn enabled(self, interactive: bool) -> bool {
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::Auto => {
                if std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()) {
                    return false;
                }
                if let Some(force) = std::env::var_os("FORCE_COLOR")
                    && !force.is_empty()
                    && force != "0"
                {
                    return true;
                }
                interactive && std::env::var_os("TERM").is_none_or(|value| value != "dumb")
            }
        }
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run a maintenance cycle or one phase.
    #[command(
        after_help = "Preview with sudo foreman run --dry-run --no-reboot\nTarget a Compose stack with --stack ID or a Podman Quadlet with --unit ID"
    )]
    Run(Run),
    /// Inspect automatic updates and transfer scheduling between the system and Foreman.
    Updates {
        #[command(subcommand)]
        command: updates::Action,
    },
    /// Manage pending maintenance.
    Cycle {
        #[command(subcommand)]
        command: CycleCommand,
    },
    /// Show local host and maintenance status.
    Status,
    /// List and manage recurring maintenance.
    Schedule {
        #[command(subcommand)]
        command: Option<schedule::Action>,
    },
    /// Discover and manage Docker Compose enrollments.
    Docker {
        #[command(subcommand)]
        command: DockerCommand,
    },
    /// Discover and manage Podman Quadlet enrollments.
    Podman {
        #[command(subcommand)]
        command: PodmanCommand,
    },
    /// List or configure bundled providers.
    Modules {
        #[command(subcommand)]
        command: Option<ModuleCommand>,
    },
    /// Check the version and update standalone Foreman.
    #[command(name = "self")]
    SelfManage {
        #[command(subcommand)]
        command: SelfCommand,
    },
    #[command(name = "__resume", hide = true)]
    Resume,
    #[command(name = "__scheduled", hide = true)]
    Scheduled { name: String },
    #[command(name = "__reconcile", hide = true)]
    Reconcile { name: String },
    #[command(name = "__reconcile-resume", hide = true)]
    ReconcileResume,
    #[command(name = "__notify", hide = true)]
    Notify,
    #[command(name = "apt-verify-plan", hide = true)]
    AptVerifyPlan { path: PathBuf },
    #[command(name = "__install-standalone", hide = true)]
    InstallStandalone {
        bundle: PathBuf,
        #[arg(long)]
        migrate_deb: bool,
    },
    #[command(name = "__validate-update-state", hide = true)]
    ValidateUpdateState,
    #[command(name = "__schemas", hide = true)]
    Schemas { directory: PathBuf },
}

#[derive(Args, Debug)]
struct Run {
    #[arg(value_enum, default_value = "cycle")]
    /// Maintenance step. Changes require root.
    step: Step,
    /// Limit run updates to one enrolled category.
    #[arg(long, value_name = "CATEGORY")]
    category: Option<String>,
    #[arg(long, help = "Preview using read-only checks and simulations")]
    dry_run: bool,
    #[arg(
        long,
        conflicts_with = "reboot_now",
        help = "Suppress reboot for this invocation"
    )]
    no_reboot: bool,
    #[arg(long, help = "Ignore the reboot window after all other checks")]
    reboot_now: bool,
    #[arg(
        long,
        value_name = "ID",
        help = "Limit run compose to one enrolled stack"
    )]
    stack: Option<String>,
    #[arg(
        long,
        value_name = "ID",
        help = "Limit run podman to one enrolled unit"
    )]
    unit: Option<String>,
}

#[derive(Debug, Subcommand)]
enum CycleCommand {
    /// Abort an inactive saved cycle and cancel its continuation (requires root).
    Abort,
}

#[derive(Debug, Subcommand)]
enum DockerCommand {
    /// List enrolled and discovered Compose projects.
    #[command(after_help = "Inspect an ID with foreman docker stack show <ID>")]
    Stacks(StackFilter),
    /// Inspect a project or manage its enrollment.
    Stack {
        #[command(subcommand)]
        command: docker::DockerAction,
    },
}

#[derive(Args, Debug, Default)]
#[group(multiple = false)]
struct StackFilter {
    /// Only Foreman-managed projects.
    #[arg(long)]
    managed: bool,
    /// Only projects enrolled at their existing paths.
    #[arg(long)]
    in_place: bool,
    /// Only enrolled projects.
    #[arg(long)]
    enrolled: bool,
    /// Only discovered projects without enrollment.
    #[arg(long)]
    unenrolled: bool,
    /// Show warnings, failures, recovery and eligibility problems.
    #[arg(long)]
    attention: bool,
}

#[derive(Debug, Subcommand)]
enum PodmanCommand {
    /// List enrolled and discovered Podman Quadlets.
    #[command(after_help = "Inspect an ID with foreman podman unit show <ID>")]
    Units(PodmanFilter),
    /// Inspect a Quadlet or manage its enrollment.
    Unit {
        #[command(subcommand)]
        command: podman::PodmanAction,
    },
}

#[derive(Args, Debug, Default)]
#[group(multiple = false)]
struct PodmanFilter {
    /// Only enrolled Quadlets.
    #[arg(long)]
    enrolled: bool,
    /// Only discovered Quadlets without enrollment.
    #[arg(long)]
    unenrolled: bool,
    /// Show warnings, failures, recovery and eligibility problems.
    #[arg(long)]
    attention: bool,
}

#[derive(Debug, Subcommand)]
enum ModuleCommand {
    /// List bundled modules with selection reasons.
    List,
    /// Enable an available module.
    Enable {
        #[arg(help = "Module ID from foreman modules list")]
        id: String,
    },
    /// Disable a module while preserving its settings.
    Disable {
        #[arg(help = "Module ID from foreman modules list")]
        id: String,
    },
}

#[derive(Debug, Subcommand)]
enum SelfCommand {
    /// Print the running Foreman version.
    Version,
    /// Verify and install the latest stable standalone release.
    Update {
        #[arg(
            long,
            help = "Check for a newer standalone release without installing it"
        )]
        check: bool,
    },
}

#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub config: &'a Config,
    pub paths: &'a Paths,
    pub dry_run: bool,
    pub host: &'a host::Host,
    out: Terminal,
    err: Terminal,
    progress: bool,
}

impl Context<'_> {
    pub fn module_enabled(&self, id: &str) -> bool {
        providers::active(self, id)
    }
}

fn main() -> ExitCode {
    if is_root() {
        // Set this before starting children or creating root-owned intent and observation directories.
        unsafe {
            libc::umask(0o022);
        }
    }
    let args: Vec<_> = std::env::args_os().collect();
    let colors = args
        .iter()
        .enumerate()
        .take_while(|(_, arg)| *arg != "--")
        .filter_map(|(index, arg)| {
            let arg = arg.to_str()?;
            let value = if arg == "--color" {
                args.get(index + 1)?.to_str()?
            } else {
                arg.strip_prefix("--color=")?
            };
            Colors::from_str(value, true).ok()
        })
        .last()
        .unwrap_or_default();
    let width = ui::terminal::width(io::stdout()).max(24);
    let mut command = Cli::command()
        .term_width(width)
        .next_line_help(width < 70)
        .color(if colors.enabled(io::stdout().is_terminal()) {
            ColorChoice::Always
        } else {
            ColorChoice::Never
        });
    if args.len() == 1 {
        ui::output(&ui::help(
            &command.render_help(),
            width,
            colors.enabled(io::stdout().is_terminal()),
        ));
        return ExitCode::SUCCESS;
    }
    let matches = command.try_get_matches_from(args).unwrap_or_else(|error| {
        let tty = if error.use_stderr() {
            io::stderr().is_terminal()
        } else {
            io::stdout().is_terminal()
        };
        let target_width = if error.use_stderr() {
            ui::terminal::width(io::stderr())
        } else {
            width
        };
        let message = ui::help(&error.render(), target_width, colors.enabled(tty));
        if error.use_stderr() {
            ui::diagnostics::stderr(&message)
        } else {
            ui::output(&message)
        }
        std::process::exit(error.exit_code())
    });
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    let err = Terminal::error(cli.color, cli.json, cli.verbose);
    match execute(cli) {
        Ok(outcome) => ExitCode::from(outcome.exit()),
        Err(error) => {
            err.failure(&error);
            ExitCode::from(error.outcome.exit())
        }
    }
}

fn execute(cli: Cli) -> AppResult<Outcome> {
    if cli.json
        && !matches!(
            &cli.command,
            Command::Status
                | Command::Updates {
                    command: updates::Action::Status
                }
                | Command::Schedule {
                    command: None | Some(schedule::Action::List)
                }
                | Command::Docker {
                    command: DockerCommand::Stacks(_)
                }
                | Command::Podman {
                    command: PodmanCommand::Units(_)
                }
                | Command::Modules {
                    command: None | Some(ModuleCommand::List)
                }
        )
    {
        return Err(Error::invalid(
            "--json is available for status, updates status, schedule list, docker stacks, podman units, and modules list",
        ));
    }

    match &cli.command {
        Command::SelfManage {
            command: SelfCommand::Version,
        } => {
            ui::output(&format!("foreman {VERSION}\n"));
            return Ok(Outcome::Completed);
        }
        Command::SelfManage {
            command: SelfCommand::Update { .. },
        } => {
            updater::check_update_installation()?;
        }
        Command::AptVerifyPlan { path } => {
            host::verify_apt_plan(path)?;
            return Ok(Outcome::Completed);
        }
        Command::Schemas { directory } => {
            write_schemas(directory)?;
            return Ok(Outcome::Completed);
        }
        _ => {}
    }
    process::install_signal_handlers()?;
    let paths = Paths::default();
    if cfg!(target_os = "linux") {
        store::check_protected_parent(&paths.config_dir)?;
        store::check_protected_parent(&paths.state_dir)?;
    }
    let _maintenance_lock = if takes_maintenance_lock(&cli.command) {
        if !is_root() && matches!(cli.command, Command::Run(_)) {
            return Err(Error::invalid(
                "Use sudo to run maintenance or add --dry-run for a preview",
            ));
        }
        require_root()?;
        Some(store::lock(&paths.lock)?)
    } else {
        None
    };
    let config = Config::load(&paths)?;
    let host = host::Host::detect();
    let is_preview = matches!(&cli.command, Command::Run(Run { dry_run: true, .. }));
    let ctx = Context {
        config: &config,
        paths: &paths,
        host: &host,
        dry_run: is_preview
            || (matches!(
                &cli.command,
                Command::Run(Run {
                    step: Step::Disk,
                    ..
                })
            ) && !is_root()),
        out: Terminal::output(&cli),
        err: Terminal::error(cli.color, cli.json, cli.verbose),
        progress: !cli.no_progress
            && !cli.json
            && io::stderr().is_terminal()
            && std::env::var_os("TERM").is_none_or(|v| v != "dumb"),
    };

    let mut view = View::new(ctx.out);
    let report = match cli.command {
        Command::Status => {
            let status = status(&ctx)?;
            if cli.json {
                print_json(&status)?;
            } else {
                view.status(&ctx, &status);
                view.send();
            }
            return Ok(Outcome::Completed);
        }
        Command::Updates {
            command: updates::Action::Status,
        } => {
            let status = updates::status(&ctx);
            if cli.json {
                print_json(&status)?
            } else {
                view.updates(&status, true);
                view.send();
            }
            return Ok(Outcome::Completed);
        }
        Command::Updates { command } => updates::command(&ctx, command)?,
        Command::Run(run) => {
            if run.category.is_some() && run.step != Step::Updates {
                return Err(Error::invalid("--category requires foreman run updates"));
            }
            if run.step == Step::Updates && run.reboot_now {
                return Err(Error::invalid("Update jobs never initiate reboots"));
            }
            if run.stack.is_some() && run.step != Step::Compose {
                return Err(Error::invalid("--stack requires foreman run compose"));
            }
            if run.unit.is_some() && run.step != Step::Podman {
                return Err(Error::invalid("--unit requires foreman run podman"));
            }
            let options = cycle::RebootOptions {
                no_reboot: run.no_reboot,
                reboot_now: run.reboot_now,
            };
            cycle::run(
                &ctx,
                run.step,
                run.stack
                    .as_deref()
                    .or(run.unit.as_deref())
                    .or(run.category.as_deref()),
                options,
                None,
                config.reboot.mode,
            )?
        }
        Command::Cycle {
            command: CycleCommand::Abort,
        } => cycle::abort(&ctx)?,
        Command::Schedule {
            command: None | Some(schedule::Action::List),
        } => {
            let schedules = schedule::list(&ctx)?;
            if cli.json {
                print_json(&ScheduleList {
                    schema_version: 1,
                    timezone: schedule::timezone(),
                    schedules: &schedules,
                })?;
            } else {
                view.schedules(&schedules);
                view.send();
            }
            return Ok(Outcome::Completed);
        }
        Command::Schedule {
            command: Some(schedule::Action::Show { name }),
        } => {
            let entry = schedule::entry(&ctx, &name)?;
            view.schedule(&ctx, &entry);
            view.send();
            return Ok(Outcome::Completed);
        }
        Command::Schedule {
            command: Some(command),
        } => schedule::command(&ctx, command)?,
        Command::Modules {
            command: None | Some(ModuleCommand::List),
        } => {
            let modules = providers::list(&ctx);
            if cli.json {
                print_json(&ModuleList {
                    schema_version: 1,
                    modules: &modules,
                })?;
            } else {
                view.modules(&ctx, &modules);
                view.send();
            }
            return Ok(Outcome::Completed);
        }
        Command::Modules {
            command: Some(command),
        } => {
            cycle::reject_pending(&ctx)?;
            match command {
                ModuleCommand::Enable { id } => providers::change(&ctx, &id, true)?,
                ModuleCommand::Disable { id } => providers::change(&ctx, &id, false)?,
                ModuleCommand::List => unreachable!(),
            }
        }
        Command::Docker {
            command: DockerCommand::Stacks(filter),
        } => {
            let mut stacks = docker::list(&ctx)?;
            let total = stacks.stacks.len();
            stacks.stacks.retain(|row| filter.matches(row));
            if cli.json {
                print_json(&stacks)?;
            } else {
                view.stacks(ctx.err, &stacks, total);
                view.send();
            }
            return Ok(Outcome::Completed);
        }
        Command::Docker {
            command: DockerCommand::Stack { command },
        } => {
            if let docker::DockerAction::Show { id } = &command {
                view.inspection(&ctx, &docker::inspect(&ctx, id)?);
                view.send();
                return Ok(Outcome::Completed);
            }
            if command.lock_immediately() {
                cycle::reject_pending(&ctx)?;
                docker::guard(&ctx)?;
            }
            docker::command(&ctx, command)?
        }
        Command::Podman {
            command: PodmanCommand::Units(filter),
        } => {
            let mut units = podman::list(&ctx)?;
            let total = units.units.len();
            units.units.retain(|row| filter.matches(row));
            if cli.json {
                print_json(&units)?;
            } else {
                view.podman_units(ctx.err, &units, total);
                view.send();
            }
            return Ok(Outcome::Completed);
        }
        Command::Podman {
            command: PodmanCommand::Unit { command },
        } => {
            if let podman::PodmanAction::Show { id } = &command {
                view.podman_inspection(&ctx, &podman::inspect(&ctx, id)?);
                view.send();
                return Ok(Outcome::Completed);
            }
            if command.lock_immediately() {
                cycle::reject_pending(&ctx)?;
            }
            podman::command(&ctx, command)?
        }
        Command::SelfManage {
            command: SelfCommand::Update { check },
        } => updater::update(&ctx, check)?,
        Command::InstallStandalone {
            bundle,
            migrate_deb,
        } => updater::install(&ctx, &bundle, migrate_deb)?,
        Command::ValidateUpdateState => {
            updater::verify_state(&ctx)?;
            return Ok(Outcome::Completed);
        }
        Command::Resume => cycle::resume(&ctx)?,
        Command::Scheduled { name } => scheduled(&ctx, name)?,
        Command::Reconcile { name } => {
            require_root()?;
            schedule::reconcile(&ctx, &name)?;
            return Ok(Outcome::Completed);
        }
        Command::ReconcileResume => {
            require_root()?;
            cycle::reconcile_resume(&ctx)?;
            return Ok(Outcome::Completed);
        }
        Command::Notify => {
            require_root()?;
            notify::tick(&ctx)?;
            return Ok(Outcome::Completed);
        }
        _ => unreachable!(),
    };

    view.report(&ctx, None, &report);
    view.send();
    Ok(report.outcome)
}

fn scheduled(ctx: &Context<'_>, name: String) -> AppResult<Report> {
    require_root()?;
    let job = schedule::load(ctx, &name)?;
    let mut attempt = schedule::attempt(name, &job);
    schedule::save_attempt(ctx, &attempt)?;

    let mut reloaded = None;
    let result = (|| -> AppResult<Report> {
        if !job.enabled {
            return Ok(Report::new(Outcome::Skipped, "Schedule is disabled"));
        }
        let _guard = if job.run == Step::Disk {
            None
        } else {
            Some(store::lock(&ctx.paths.lock)?)
        };
        // A module or policy may have changed while this run was waiting for the lock.
        let config = reloaded.insert(Config::load(ctx.paths)?);
        let ctx = &Context { config, ..*ctx };
        systemd::require(ctx)?;
        let current = schedule::load(ctx, &attempt.name)?;
        if (attempt.name == updates::NAME
            && updates::enrolled(ctx)?
            && current.run != Step::Updates)
            || (current.run == Step::Updates && attempt.name != updates::NAME)
        {
            return Err(Error::blocked(
                "Managed update schedule changed. Review foreman updates status",
            ));
        }
        if !current.enabled
            || current.generation != job.generation
            || current.run != job.run
            || current.reboot != job.reboot
            || current.calendar != job.calendar
        {
            return Ok(Report::new(
                Outcome::Skipped,
                "Schedule changed before it could start",
            ));
        }
        cycle::run(
            ctx,
            job.run,
            None,
            cycle::RebootOptions::default(),
            Some(attempt.clone()),
            job.reboot.mode(ctx.config.reboot.mode),
        )
    })();
    let effective = reloaded.as_ref().map(|config| Context { config, ..*ctx });
    let ctx = effective.as_ref().unwrap_or(ctx);
    let report = Report::from_result(result);
    if job.run != Step::Cycle
        || report.outcome == Outcome::Waiting
        || !cycle::scheduled_pending(ctx, &attempt)?
    {
        attempt.result = Some(report.clone());
        schedule::save_attempt(ctx, &attempt)?;
    }
    if job.run == Step::Updates {
        updates::monitor(ctx);
    }
    if job.run != Step::Cycle
        && let Err(error) = notify::scheduled_step(ctx, report.outcome, &attempt.name)
    {
        ctx.err.warn(&format!("Heartbeat state: {error}"));
    }
    Ok(report)
}

pub fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

fn require_root() -> AppResult<()> {
    if is_root() {
        Ok(())
    } else {
        Err(Error::invalid(
            "This operation requires root. Run this command with sudo",
        ))
    }
}

fn takes_maintenance_lock(command: &Command) -> bool {
    match command {
        Command::Run(run) => !run.dry_run && run.step != Step::Disk,
        Command::Schedule {
            command: Some(action),
        } => !matches!(
            action,
            schedule::Action::List | schedule::Action::Show { .. }
        ),
        Command::Modules {
            command: Some(action),
        } => !matches!(action, ModuleCommand::List),
        Command::Docker {
            command: DockerCommand::Stack { command },
        } => command.lock_immediately(),
        Command::Podman {
            command: PodmanCommand::Unit { command },
        } => command.lock_immediately(),
        Command::Cycle { .. }
        | Command::Resume
        | Command::InstallStandalone { .. }
        | Command::SelfManage {
            command: SelfCommand::Update { check: false },
        } => true,
        _ => false,
    }
}

#[derive(Serialize, JsonSchema)]
struct Status {
    schema_version: u32,
    generated_at: chrono::DateTime<chrono::Utc>,
    foreman_version: &'static str,
    host: host::Host,
    reboot: host::RebootStatus,
    reboot_window: String,
    reboot_mode: RebootMode,
    disk: Report,
    cycle: Option<cycle::Cycle>,
    last_steps: BTreeMap<String, Report>,
    providers: Vec<providers::ModuleStatus>,
    schedules: Vec<schedule::Entry>,
    updates: updates::Status,
    docker: Option<docker::StackList>,
    podman: Option<podman::UnitList>,
    notifications: notify::State,
    legacy_units: Vec<String>,
}

fn status(ctx: &Context<'_>) -> AppResult<Status> {
    Ok(Status {
        schema_version: 1,
        generated_at: chrono::Utc::now(),
        foreman_version: VERSION,
        host: ctx.host.clone(),
        reboot: host::reboot_status(ctx),
        reboot_window: ctx.config.reboot.window.clone(),
        reboot_mode: ctx.config.reboot.mode,
        disk: Report::from_result(host::disk_live(ctx)),
        cycle: cycle::read(ctx)?,
        last_steps: cycle::last_steps(ctx)?,
        providers: providers::list(ctx),
        schedules: schedule::list(ctx)?,
        updates: updates::status(ctx),
        docker: if ctx.module_enabled("docker") {
            Some(docker::list(ctx)?)
        } else {
            None
        },
        podman: if ctx.module_enabled("podman") {
            Some(podman::list(ctx)?)
        } else {
            None
        },
        notifications: notify::status(ctx)?,
        legacy_units: systemd::legacy_units(ctx),
    })
}

#[derive(Serialize, JsonSchema)]
struct ScheduleList<'a> {
    schema_version: u32,
    timezone: String,
    schedules: &'a [schedule::Entry],
}

#[derive(Serialize, JsonSchema)]
struct ModuleList<'a> {
    schema_version: u32,
    modules: &'a [providers::ModuleStatus],
}

fn print_json(data: &impl Serialize) -> AppResult<()> {
    let mut out = io::stdout().lock();
    match serde_json::to_writer_pretty(&mut out, data) {
        Err(e) if e.io_error_kind() == Some(io::ErrorKind::BrokenPipe) => return Ok(()),
        result => result?,
    }
    use std::io::Write;
    if let Err(e) = writeln!(out)
        && e.kind() != io::ErrorKind::BrokenPipe
    {
        return Err(e.into());
    }
    Ok(())
}

fn write_schemas(directory: &Path) -> AppResult<()> {
    for (file, schema) in [
        ("updates-v1.json", schemars::schema_for!(updates::Status)),
        ("status-v1.json", schemars::schema_for!(Status)),
        (
            "schedule-list-v1.json",
            schemars::schema_for!(ScheduleList<'_>),
        ),
        (
            "modules-list-v1.json",
            schemars::schema_for!(ModuleList<'_>),
        ),
        (
            "docker-stacks-v1.json",
            schemars::schema_for!(docker::StackList),
        ),
        (
            "podman-units-v1.json",
            schemars::schema_for!(podman::UnitList),
        ),
        (
            "provider-request.json",
            schemars::schema_for!(providers::Request),
        ),
        (
            "provider-event.json",
            schemars::schema_for!(providers::Event),
        ),
    ] {
        store::write_json(&directory.join(file), &schema)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflicting_reboot_flags_are_rejected() {
        assert!(Cli::try_parse_from(["foreman", "run", "--no-reboot", "--reboot-now"]).is_err());
    }

    #[test]
    fn terminal_controls_do_not_escape_the_renderer() {
        assert_eq!(ui::literal("x\x1b]52;y\x07\u{202e}z"), "x]52;yz");
    }
}
