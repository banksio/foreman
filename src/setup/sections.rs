//! Interactive section flows for `foreman setup`.

use super::{PlannedDockerStack, PlannedSchedule, PlannedUpdates, SecretWrite, Section, SetupPlan};
use crate::config::{NeedrestartMode, RebootConfig};
use crate::model::RebootMode;
use crate::ui::wizard::{Backend, MultiSelectItem, SelectItem, TextPrompt, Wizard};
use crate::{
    AppResult, Context, Step, docker, host, notify, providers, schedule, systemd, updates,
};
use chrono::Timelike;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub(crate) fn host_summary_lines(ctx: &Context<'_>, dry_run: bool) -> Vec<String> {
    let init = if ctx.host.systemd {
        "systemd"
    } else {
        "no systemd"
    };
    let active_modules: Vec<&str> = providers::list(ctx)
        .into_iter()
        .filter(|m| m.enabled)
        .map(|m| m.id)
        .collect();
    let modules_line = if active_modules.is_empty() {
        "Active modules: none".to_owned()
    } else {
        format!("Active modules: {}", active_modules.join(", "))
    };
    let mut lines = vec![
        format!(
            "{} · {} · Linux {} · {init}",
            ctx.host.os, ctx.host.hostname, ctx.host.kernel
        ),
        modules_line,
    ];
    if dry_run {
        lines
            .push("Preview mode: no files, credentials, or systemd timers will be modified".into());
    }
    lines
}

pub(crate) fn default_schedule_time(window: &str) -> String {
    let probe = RebootConfig {
        window: window.to_owned(),
        ..Default::default()
    };
    let Ok(Some((start, end))) = probe.bounds() else {
        return "03:30:00".into();
    };
    let start_sec = i64::from(start.num_seconds_from_midnight());
    let end_sec = i64::from(end.num_seconds_from_midnight());
    let span_mins = ((end_sec - start_sec).rem_euclid(86_400)) / 60;
    let offset_mins = 30.min((span_mins / 2).max(1));
    let target = start + chrono::Duration::minutes(offset_mins);
    target.format("%H:%M:%S").to_string()
}

pub(crate) fn run_host<B: Backend>(
    ctx: &Context<'_>,
    wiz: &mut Wizard<B>,
    plan: &mut SetupPlan,
) -> AppResult<()> {
    let default_mode = match ctx.config.reboot.mode {
        RebootMode::Auto => 0,
        RebootMode::Never => 1,
    };
    let mode_idx = wiz.select(
        "Automatic reboot policy when an upgrade requires a restart",
        &[
            SelectItem::new("Automatic within maintenance window", Some("recommended")),
            SelectItem::new(
                "Never reboot automatically",
                Some("record reboot-required state only"),
            ),
        ],
        default_mode,
    )?;
    let mode = if mode_idx == 0 {
        RebootMode::Auto
    } else {
        RebootMode::Never
    };
    if mode != ctx.config.reboot.mode || !config_file_exists(ctx) {
        plan.patch.reboot_mode = Some(mode);
    }

    if mode == RebootMode::Auto {
        let current_win = ctx.config.reboot.window.as_str();
        let default_win_idx = match current_win {
            "03:00-05:00" => 0,
            "02:00-04:00" => 1,
            "04:00-06:00" => 2,
            "" => 3,
            _ => 4,
        };
        let win_idx = wiz.select(
            "Reboot maintenance window (host local time)",
            &[
                SelectItem::new("03:00-05:00", Some("default overnight window")),
                SelectItem::new("02:00-04:00", Some("early overnight window")),
                SelectItem::new("04:00-06:00", Some("late overnight window")),
                SelectItem::new("Any time", Some("no time-of-day restriction")),
                SelectItem::new("Custom window", Some("HH:MM-HH:MM")),
            ],
            default_win_idx,
        )?;
        let chosen_window = match win_idx {
            0 => "03:00-05:00".to_owned(),
            1 => "02:00-04:00".to_owned(),
            2 => "04:00-06:00".to_owned(),
            3 => String::new(),
            _ => {
                let initial = if default_win_idx == 4 {
                    current_win
                } else {
                    "03:00-05:00"
                };
                wiz.text(
                    TextPrompt {
                        prompt: "Custom reboot window (HH:MM-HH:MM)",
                        placeholder: "03:00-05:00",
                        initial,
                        secret: false,
                        empty_summary: Some("Any time"),
                    },
                    |input| {
                        let candidate = RebootConfig {
                            window: input.to_owned(),
                            ..Default::default()
                        };
                        candidate.bounds().map(|_| ()).map_err(|e| e.message)
                    },
                )?
            }
        };
        if chosen_window != ctx.config.reboot.window || !config_file_exists(ctx) {
            plan.patch.reboot_window = Some(chosen_window);
        }

        let detected = host::detect_watchable_services(ctx.host.systemd);
        let fresh = !config_file_exists(ctx);
        let mut candidates: Vec<String> = Vec::new();
        for unit in ctx
            .config
            .reboot
            .watch_services
            .iter()
            .chain(detected.iter())
        {
            if !candidates.contains(unit) {
                candidates.push(unit.clone());
            }
        }
        let mut multi_items: Vec<MultiSelectItem> = candidates
            .iter()
            .map(|unit| {
                let is_detected = detected.contains(unit);
                let preselected = ctx.config.reboot.watch_services.contains(unit)
                    || (fresh
                        && (unit == "ssh"
                            || unit == "tailscaled"
                            || unit.starts_with("wg-quick@")));
                let hint = if is_detected {
                    Some("enabled on host")
                } else {
                    Some("configured")
                };
                MultiSelectItem::new(unit.clone(), hint, preselected)
            })
            .collect();
        let other_idx = multi_items.len();
        multi_items.push(MultiSelectItem::new(
            "Other systemd units...",
            Some("enter additional unit names"),
            false,
        ));

        let picked = wiz.multi_select(
            "System services to verify after reboot",
            &multi_items,
            false,
        )?;
        let mut chosen_services: Vec<String> = picked
            .iter()
            .copied()
            .filter(|&i| i < other_idx)
            .map(|i| candidates[i].clone())
            .collect();

        if picked.contains(&other_idx) {
            let extra = wiz.text(
                TextPrompt {
                    prompt: "Additional systemd unit names (comma-separated)",
                    placeholder: "caddy.service, wg-quick@wg0.service",
                    initial: "",
                    secret: false,
                    empty_summary: Some("None"),
                },
                |input| {
                    for token in input.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                        if !host::valid_unit(token) {
                            return Err(format!("Invalid systemd unit name: {token}"));
                        }
                    }
                    Ok(())
                },
            )?;
            for token in extra.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                if !chosen_services.iter().any(|u| u == token) {
                    chosen_services.push(token.to_owned());
                }
            }
        }
        if chosen_services != ctx.config.reboot.watch_services || fresh {
            plan.patch.watch_services = Some(chosen_services);
        }
    }

    if host::ubuntu_profile(ctx) {
        let default_nr = match ctx
            .config
            .apt
            .needrestart_mode
            .unwrap_or(NeedrestartMode::List)
        {
            NeedrestartMode::List => 0,
            NeedrestartMode::Auto => 1,
            NeedrestartMode::Host => 2,
        };
        let nr_idx = wiz.select(
            "Ubuntu service restart handling during APT upgrades (needrestart)",
            &[
                SelectItem::new(
                    "List only — let Foreman coordinate reboots",
                    Some("recommended"),
                ),
                SelectItem::new(
                    "Automatic — restart services immediately",
                    Some("needrestart -r a"),
                ),
                SelectItem::new(
                    "Host default",
                    Some("keep /etc/needrestart/needrestart.conf"),
                ),
            ],
            default_nr,
        )?;
        let nr_mode = match nr_idx {
            0 => NeedrestartMode::List,
            1 => NeedrestartMode::Auto,
            _ => NeedrestartMode::Host,
        };
        if ctx.config.apt.needrestart_mode != Some(nr_mode) {
            plan.patch.needrestart_mode = Some(nr_mode);
        }
    }

    if ctx.module_enabled("luks") && host::luks_has_keyscript() {
        let default_luks = if !ctx.config.luks.require_paths.is_empty() {
            0
        } else if ctx.config.luks.allow_unattended_reboot {
            1
        } else {
            0
        };
        let luks_idx = wiz.select(
            "Encrypted volume uses a custom LUKS keyscript. Unattended reboot safeguard",
            &[
                SelectItem::new(
                    "Require unlock device or keyfile path(s) present",
                    Some("recommended, e.g. /dev/disk/by-id/usb-..."),
                ),
                SelectItem::new(
                    "Allow unattended reboot when keyscript is executable",
                    Some("allow_unattended_reboot = true"),
                ),
                SelectItem::new("Block unattended reboots", Some("manual reboot only")),
            ],
            default_luks,
        )?;
        match luks_idx {
            0 => {
                let initial = ctx.config.luks.require_paths.join(", ");
                let entered = wiz.text(
                    TextPrompt {
                        prompt: "Required unlock path(s) or globs (comma-separated, absolute)",
                        placeholder: "/dev/disk/by-id/usb-*-part1",
                        initial: &initial,
                        secret: false,
                        empty_summary: None,
                    },
                    |input| {
                        let paths: Vec<&str> = input
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .collect();
                        if paths.is_empty() {
                            return Err("Enter at least one absolute path or glob".into());
                        }
                        for p in paths {
                            if !Path::new(p).is_absolute() {
                                return Err(format!("Path must be absolute: {p}"));
                            }
                        }
                        Ok(())
                    },
                )?;
                let parsed: Vec<String> = entered
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                plan.patch.luks_require_paths = Some(parsed);
                if ctx.config.luks.allow_unattended_reboot {
                    plan.patch.luks_allow_unattended_reboot = Some(false);
                }
            }
            1 => {
                plan.patch.luks_require_paths = Some(vec![]);
                plan.patch.luks_allow_unattended_reboot = Some(true);
            }
            _ => {
                plan.patch.luks_require_paths = Some(vec![]);
                plan.patch.luks_allow_unattended_reboot = Some(false);
            }
        }
    }

    if ctx.module_enabled("power") {
        let default_pwr = if !ctx.config.power.allow_on_battery {
            1
        } else if ctx.config.power.min_battery_percent == 30 {
            0
        } else {
            2
        };
        let pwr_idx = wiz.select(
            "Battery power safeguard for upgrades and reboots",
            &[
                SelectItem::new(
                    "Allow on battery at or above 30% charge",
                    Some("recommended"),
                ),
                SelectItem::new(
                    "Require AC power",
                    Some("block maintenance whenever discharging"),
                ),
                SelectItem::new("Custom minimum battery percentage", Some("1–100%")),
            ],
            default_pwr,
        )?;
        match pwr_idx {
            0 => {
                if !ctx.config.power.allow_on_battery || ctx.config.power.min_battery_percent != 30
                {
                    plan.patch.power_allow_on_battery = Some(true);
                    plan.patch.power_min_battery_percent = Some(30);
                }
            }
            1 => {
                if ctx.config.power.allow_on_battery {
                    plan.patch.power_allow_on_battery = Some(false);
                }
            }
            _ => {
                let initial = ctx.config.power.min_battery_percent.to_string();
                let pct_text = wiz.text(
                    TextPrompt {
                        prompt: "Minimum battery percentage while discharging (1–100)",
                        placeholder: "30",
                        initial: &initial,
                        secret: false,
                        empty_summary: None,
                    },
                    |input| match input.parse::<u8>() {
                        Ok(n) if (1..=100).contains(&n) => Ok(()),
                        _ => Err("Enter a whole number between 1 and 100".into()),
                    },
                )?;
                let pct: u8 = pct_text.parse().unwrap_or(30);
                plan.patch.power_allow_on_battery = Some(true);
                plan.patch.power_min_battery_percent = Some(pct);
            }
        }
    }

    Ok(())
}

pub(crate) fn run_schedule<B: Backend>(
    ctx: &Context<'_>,
    wiz: &mut Wizard<B>,
    plan: &mut SetupPlan,
) -> AppResult<()> {
    if !ctx.host.systemd || !ctx.module_enabled("systemd") {
        wiz.note(
            "Recurring maintenance schedule",
            &["Systemd is not active on this host; skipping timer setup.".into()],
        )?;
        return Ok(());
    }

    let existing: Vec<schedule::Entry> = schedule::list(ctx)?
        .into_iter()
        .filter(|e| e.name != updates::NAME && e.job.run != Step::Updates)
        .collect();

    let effective_window = plan
        .patch
        .reboot_window
        .as_deref()
        .unwrap_or(&ctx.config.reboot.window);
    let slot = default_schedule_time(effective_window);
    let weekly_cal = format!("Sun *-*-* {slot}");
    let daily_cal = format!("*-*-* {slot}");

    if !existing.is_empty() {
        let summary = existing
            .iter()
            .map(|e| {
                let state = if e.job.enabled { "enabled" } else { "paused" };
                format!("{} ({} · {state})", e.name, e.job.calendar)
            })
            .collect::<Vec<_>>()
            .join(", ");
        let choice = wiz.select(
            "Recurring maintenance schedule",
            &[
                SelectItem::new("Keep existing schedule(s)", Some(summary)),
                SelectItem::new(
                    "Weekly full maintenance cycle",
                    Some(format!("weekly · {weekly_cal}")),
                ),
                SelectItem::new(
                    "Daily full maintenance cycle",
                    Some(format!("daily · {daily_cal}")),
                ),
                SelectItem::new(
                    "Custom systemd schedule",
                    Some("choose name, calendar, and step"),
                ),
            ],
            0,
        )?;
        match choice {
            0 => return Ok(()),
            1 => {
                plan.schedule = Some(PlannedSchedule {
                    name: "weekly".into(),
                    calendar: weekly_cal,
                    run: Step::Cycle,
                });
                return Ok(());
            }
            2 => {
                plan.schedule = Some(PlannedSchedule {
                    name: "daily".into(),
                    calendar: daily_cal,
                    run: Step::Cycle,
                });
                return Ok(());
            }
            _ => {}
        }
    } else {
        let choice = wiz.select(
            "Recurring maintenance schedule",
            &[
                SelectItem::new(
                    "Weekly full maintenance cycle",
                    Some(format!("recommended · {weekly_cal}")),
                ),
                SelectItem::new("Daily full maintenance cycle", Some(daily_cal.clone())),
                SelectItem::new(
                    "Custom systemd schedule",
                    Some("choose name, calendar, and step"),
                ),
                SelectItem::new(
                    "Skip for now",
                    Some("run manually or configure later with sudo foreman setup schedule"),
                ),
            ],
            0,
        )?;
        match choice {
            0 => {
                plan.schedule = Some(PlannedSchedule {
                    name: "weekly".into(),
                    calendar: weekly_cal,
                    run: Step::Cycle,
                });
                return Ok(());
            }
            1 => {
                plan.schedule = Some(PlannedSchedule {
                    name: "daily".into(),
                    calendar: daily_cal,
                    run: Step::Cycle,
                });
                return Ok(());
            }
            3 => {
                plan.defer("sudo foreman setup schedule");
                return Ok(());
            }
            _ => {}
        }
    }

    let name = wiz.text(
        TextPrompt {
            prompt: "Schedule name (lowercase letters, digits, hyphens)",
            placeholder: "weekly",
            initial: "weekly",
            secret: false,
            empty_summary: None,
        },
        |input| {
            if input == updates::NAME {
                return Err("automatic-updates is reserved for host update handover".into());
            }
            schedule::validate_name(input).map_err(|e| e.message)
        },
    )?;

    let can_analyze = ctx.host.systemd && crate::process::available("systemd-analyze");
    let calendar = wiz.text(
        TextPrompt {
            prompt: "Systemd calendar expression (host time)",
            placeholder: &weekly_cal,
            initial: &weekly_cal,
            secret: false,
            empty_summary: None,
        },
        |input| validate_calendar_expr(input, can_analyze),
    )?;

    let step_idx = wiz.select(
        "Maintenance work to run on this schedule",
        &[
            SelectItem::new(
                "Full maintenance cycle",
                Some("recommended · preflight, upgrade, workloads, kernels, reboot, disk"),
            ),
            SelectItem::new("APT package upgrades only", Some("upgrade")),
            SelectItem::new("Container workloads only", Some("compose")),
            SelectItem::new("Storage usage report", Some("disk")),
        ],
        0,
    )?;
    let run = match step_idx {
        0 => Step::Cycle,
        1 => Step::Upgrade,
        2 => Step::Compose,
        _ => Step::Disk,
    };

    plan.schedule = Some(PlannedSchedule {
        name,
        calendar,
        run,
    });
    Ok(())
}

pub(crate) fn run_updates<B: Backend>(
    ctx: &Context<'_>,
    wiz: &mut Wizard<B>,
    plan: &mut SetupPlan,
    full_oobe: bool,
) -> AppResult<()> {
    if !ctx.host.systemd || !ctx.module_enabled("systemd") {
        if !full_oobe {
            wiz.note(
                "Automatic updates",
                &[
                    "Systemd is inactive on this host; automatic updates handover is unavailable."
                        .into(),
                ],
            )?;
        }
        return Ok(());
    }

    let st = updates::status(ctx);
    let Some(cat) = st.categories.first() else {
        if !full_oobe {
            wiz.note(
                "Automatic updates",
                &["No host automatic updates provider is active on this system.".into()],
            )?;
        }
        return Ok(());
    };

    if cat.manager == "Foreman" {
        if !full_oobe {
            let policy_label = match cat.policy {
                Some(updates::Policy::Full) => "Full",
                _ => "Standard",
            };
            wiz.note(
                "Automatic updates",
                &[
                    format!(
                        "Already managed by Foreman ({} · {policy_label} · {}).",
                        cat.provider,
                        cat.calendar.as_deref().unwrap_or("scheduled")
                    ),
                    "To return scheduling to the system, run: sudo foreman updates restore".into(),
                ],
            )?;
        }
        return Ok(());
    }

    if let Some(blocker) = &cat.native.blocker {
        if !full_oobe {
            wiz.step_warn(&format!("Automatic updates handover blocked: {blocker}"))?;
        }
        return Ok(());
    }

    if !cat.native.enabled || cat.native.owned {
        if !full_oobe {
            let msg = if cat.native.owned {
                "An orphaned Foreman update override was detected. Inspect foreman updates status."
            } else {
                "System automatic updates (unattended-upgrades) are not enabled on this host."
            };
            wiz.note("Automatic updates", &[msg.into()])?;
        }
        return Ok(());
    }

    if full_oobe {
        let gate = wiz.select(
            &format!(
                "System automatic updates ({}) detected. Set up handover now?",
                cat.native.engine
            ),
            &[
                SelectItem::new(
                    "Set up now",
                    Some("review system rules or transfer scheduling to Foreman"),
                ),
                SelectItem::new("Skip for now", Some("run sudo foreman setup updates later")),
            ],
            0,
        )?;
        if gate == 1 {
            plan.defer("sudo foreman setup updates");
            return Ok(());
        }
    }

    let mut rules_lines = vec![format!(
        "Category: {} ({}) · Engine: {} · Interval: {}",
        cat.category, cat.provider, cat.native.engine, cat.native.interval
    )];
    for rule in &cat.native.rules {
        rules_lines.push(format!("Rule: {rule}"));
    }
    wiz.note("Current system automatic updates", &rules_lines)?;

    let owner_idx = wiz.select(
        "Automatic updates scheduling ownership",
        &[
            SelectItem::new(
                "Hand over to Foreman — Standard",
                Some("recommended · keep system selection rules, never reboots"),
            ),
            SelectItem::new(
                "Keep system management",
                Some("record acknowledgement and leave native timers unchanged"),
            ),
            SelectItem::new(
                "Hand over to Foreman — Full",
                Some("allow broader upgrades including third-party packages"),
            ),
        ],
        0,
    )?;

    if owner_idx == 1 {
        plan.updates = Some(PlannedUpdates::Acknowledge {
            category: cat.category.clone(),
            provider: cat.provider.clone(),
        });
        return Ok(());
    }

    let mut policy = if owner_idx == 2 {
        updates::Policy::Full
    } else {
        updates::Policy::Standard
    };
    if policy == updates::Policy::Full {
        let accept = wiz.confirm(
            "Confirm Full policy (allows third-party packages, dependency changes, and service restarts)?",
            false,
        )?;
        if !accept {
            wiz.step_warn("Falling back to Standard policy (keeping system selection rules)")?;
            policy = updates::Policy::Standard;
        }
    }

    let freq_idx = wiz.select(
        "Automatic updates check & install frequency",
        &[
            SelectItem::new("Daily", Some("06:00 + up to 60m random delay")),
            SelectItem::new("Every 12 hours", Some("06:00, 18:00 + up to 15m delay")),
            SelectItem::new(
                "Every 6 hours",
                Some("00:00, 06:00, 12:00, 18:00 + up to 15m delay"),
            ),
            SelectItem::new("Custom systemd calendar", Some("enter expression")),
        ],
        0,
    )?;
    let can_analyze = ctx.host.systemd && crate::process::available("systemd-analyze");
    let calendar = match freq_idx {
        0 => "daily".to_owned(),
        1 => "12h".to_owned(),
        2 => "6h".to_owned(),
        _ => wiz.text(
            TextPrompt {
                prompt: "Custom systemd calendar for automatic-updates",
                placeholder: "*-*-* 06:00:00",
                initial: "*-*-* 06:00:00",
                secret: false,
                empty_summary: None,
            },
            |input| validate_calendar_expr(input, can_analyze),
        )?,
    };

    if can_analyze
        && let Ok((norm_cal, delay, next_runs)) =
            updates::preview_handover(ctx, Some(&cat.category), policy, &calendar)
    {
        let mut preview = vec![format!(
            "Schedule: {} · {norm_cal} · up to {}m delay · never initiates a reboot",
            updates::NAME,
            delay / 60
        )];
        for ts in next_runs.into_iter().take(2) {
            preview.push(format!("Next start: {ts}"));
        }
        wiz.note("Automatic updates handover preview", &preview)?;
    }

    plan.updates = Some(PlannedUpdates::Handover {
        category: cat.category.clone(),
        provider: cat.provider.clone(),
        policy,
        calendar,
    });
    Ok(())
}

pub(crate) fn run_docker<B: Backend>(
    ctx: &Context<'_>,
    wiz: &mut Wizard<B>,
    plan: &mut SetupPlan,
    full_oobe: bool,
) -> AppResult<()> {
    let docker_active =
        ctx.module_enabled("docker") && ctx.config.compose.enabled && docker::available();
    if !docker_active {
        if !full_oobe {
            wiz.note(
                "Docker Compose",
                &["Docker Compose is not available or the docker module is disabled on this host.".into()],
            )?;
        }
        return Ok(());
    }

    let inventory = docker::list(ctx)?;
    let discovered: Vec<_> = inventory
        .stacks
        .iter()
        .filter(|s| {
            !s.enrolled
                && s.eligibility == "not_enrolled"
                && s.workdir.is_some()
                && !s.files.is_empty()
        })
        .collect();
    let enrolled_count = inventory.stacks.iter().filter(|s| s.enrolled).count();

    if full_oobe {
        let prompt = if !discovered.is_empty() {
            format!(
                "Docker Compose detected ({} unenrolled running {}). Set up now?",
                discovered.len(),
                if discovered.len() == 1 {
                    "project"
                } else {
                    "projects"
                }
            )
        } else {
            "Docker Compose detected. Configure Docker maintenance settings now?".to_owned()
        };
        let default_gate = usize::from(discovered.is_empty());
        let gate = wiz.select(
            &prompt,
            &[
                SelectItem::new(
                    "Set up now",
                    Some("enroll discovered stacks & configure image cleanup"),
                ),
                SelectItem::new("Skip for now", Some("run sudo foreman setup docker later")),
            ],
            default_gate,
        )?;
        if gate == 1 {
            plan.defer("sudo foreman setup docker");
            return Ok(());
        }
    }

    if let Some(err) = &inventory.discovery_error {
        wiz.step_warn(&format!("Docker discovery note: {err}"))?;
    } else {
        wiz.note(
            "Docker Compose inventory",
            &[format!(
                "{enrolled_count} enrolled · {} discovered local unenrolled",
                discovered.len()
            )],
        )?;
    }

    if !discovered.is_empty() {
        let items: Vec<MultiSelectItem> = discovered
            .iter()
            .map(|s| {
                let dir = s
                    .workdir
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                let svc_word = if s.services.len() == 1 {
                    "service"
                } else {
                    "services"
                };
                let hint = format!("{} {svc_word} · {dir}", s.services.len());
                MultiSelectItem::new(s.id.clone(), Some(hint), true)
            })
            .collect();
        let selected = wiz.multi_select(
            "Enroll discovered Compose projects in check-only mode (non-disruptive)",
            &items,
            false,
        )?;
        for idx in selected {
            let s = discovered[idx];
            if let Some(workdir) = &s.workdir {
                plan.docker_enroll.push(PlannedDockerStack {
                    id: s.id.clone(),
                    workdir: workdir.clone(),
                    files: s.files.clone(),
                });
                plan.suggest(format!("sudo foreman docker stack migrate {}", s.id));
            }
        }
    }

    let prune = wiz.confirm(
        "Prune dangling Docker images after their rollback hold expires?",
        ctx.config.compose.prune_dangling,
    )?;
    if prune != ctx.config.compose.prune_dangling {
        plan.patch.compose_prune_dangling = Some(prune);
    }

    Ok(())
}

pub(crate) fn run_notifications<B: Backend>(
    ctx: &Context<'_>,
    wiz: &mut Wizard<B>,
    plan: &mut SetupPlan,
    full_oobe: bool,
) -> AppResult<()> {
    let already_configured = ctx.config.notifications.webhook_url_file.is_some()
        || ctx.config.notifications.heartbeat_url_file.is_some();

    if full_oobe {
        let default_gate = usize::from(!already_configured);
        let gate = wiz.select(
            "Set up HTTPS webhook alerts or dead-man's-switch heartbeats?",
            &[
                SelectItem::new(
                    "Set up now",
                    Some("HTTPS webhook and/or scheduled heartbeat"),
                ),
                SelectItem::new(
                    "Skip for now",
                    Some("run sudo foreman setup notifications later"),
                ),
            ],
            default_gate,
        )?;
        if gate == 1 {
            plan.defer("sudo foreman setup notifications");
            return Ok(());
        }
    }

    let mut schedule_names = BTreeSet::new();
    for entry in schedule::list(ctx)? {
        schedule_names.insert(entry.name);
    }
    if let Some(planned) = &plan.schedule {
        schedule_names.insert(planned.name.clone());
    }
    if matches!(plan.updates, Some(PlannedUpdates::Handover { .. }))
        || updates::enrolled(ctx).unwrap_or(false)
    {
        schedule_names.insert(updates::NAME.to_owned());
    }
    let available_schedules: Vec<String> = schedule_names.into_iter().collect();

    let mut channel_items = vec![MultiSelectItem::new(
        "Webhook alerts",
        Some("HTTPS POST on failures, rollbacks, and stale pending reboots"),
        ctx.config.notifications.webhook_url_file.is_some() || !already_configured,
    )];
    if !available_schedules.is_empty() {
        channel_items.push(MultiSelectItem::new(
            "Scheduled heartbeat",
            Some("HTTPS GET after a named schedule completes"),
            ctx.config.notifications.heartbeat_url_file.is_some(),
        ));
    } else {
        wiz.note(
            "Heartbeat availability",
            &["Dead-man's-switch heartbeats bind to a named schedule. Configure a schedule first with sudo foreman setup schedule to enable heartbeats.".into()],
        )?;
    }

    let picked = wiz.multi_select("Notification channels to enable", &channel_items, false)?;
    let want_webhook = picked.contains(&0);
    let want_heartbeat = !available_schedules.is_empty() && picked.contains(&1);

    if want_webhook {
        let target_path = ctx
            .config
            .notifications
            .webhook_url_file
            .clone()
            .unwrap_or_else(|| default_secret_path(&ctx.paths.config_dir, "webhook-url"));
        let has_existing = target_path.is_file();
        let prompt = if has_existing {
            "Webhook HTTPS URL (press Enter to keep existing credential)"
        } else {
            "Webhook HTTPS URL"
        };
        let url = wiz.text(
            TextPrompt {
                prompt,
                placeholder: "https://hooks.example.com/...",
                initial: "",
                secret: true,
                empty_summary: has_existing.then_some("Keep existing credential"),
            },
            |input| {
                if input.is_empty() && has_existing {
                    return Ok(());
                }
                notify::validate_https_url(input)
            },
        )?;
        if !url.is_empty() {
            plan.secrets.push(SecretWrite {
                path: target_path.clone(),
                value: url,
            });
        }
        if ctx.config.notifications.webhook_url_file.as_ref() != Some(&target_path) {
            plan.patch.webhook_url_file = Some(Some(target_path.clone()));
        }
        plan.active_webhook = Some(target_path);

        let current_days = ctx.config.notifications.stale_reboot_days;
        let default_days_idx = match current_days {
            3 => 0,
            1 => 1,
            7 => 2,
            _ => 3,
        };
        let days_idx = wiz.select(
            "Send a stale-reboot webhook alert when a required reboot waits longer than",
            &[
                SelectItem::new("3 days", Some("default")),
                SelectItem::new("1 day", None::<&str>),
                SelectItem::new("7 days", None::<&str>),
                SelectItem::new("Custom days", Some("1–365")),
            ],
            default_days_idx,
        )?;
        let days = match days_idx {
            0 => 3,
            1 => 1,
            2 => 7,
            _ => {
                let init = current_days.to_string();
                let entered = wiz.text(
                    TextPrompt {
                        prompt: "Stale pending reboot threshold in days (1–365)",
                        placeholder: "3",
                        initial: &init,
                        secret: false,
                        empty_summary: None,
                    },
                    |input| match input.parse::<u32>() {
                        Ok(d) if (1..=365).contains(&d) => Ok(()),
                        _ => Err("Enter a number of days between 1 and 365".into()),
                    },
                )?;
                entered.parse().unwrap_or(3)
            }
        };
        if days != ctx.config.notifications.stale_reboot_days {
            plan.patch.stale_reboot_days = Some(days);
        }
    } else if ctx.config.notifications.webhook_url_file.is_some() {
        plan.patch.webhook_url_file = Some(None);
    }

    if want_heartbeat {
        let default_sched_idx = ctx
            .config
            .notifications
            .heartbeat_schedule
            .as_ref()
            .and_then(|cur| available_schedules.iter().position(|s| s == cur))
            .unwrap_or(0);
        let sched_items: Vec<SelectItem> = available_schedules
            .iter()
            .map(|s| SelectItem::new(s.clone(), None::<&str>))
            .collect();
        let sched_idx = wiz.select(
            "Schedule to monitor with heartbeat pings",
            &sched_items,
            default_sched_idx,
        )?;
        let chosen_schedule = available_schedules[sched_idx].clone();

        let target_path = ctx
            .config
            .notifications
            .heartbeat_url_file
            .clone()
            .unwrap_or_else(|| default_secret_path(&ctx.paths.config_dir, "heartbeat-url"));
        let has_existing = target_path.is_file();
        let prompt = if has_existing {
            "Heartbeat HTTPS URL (press Enter to keep existing credential)"
        } else {
            "Heartbeat HTTPS URL"
        };
        let url = wiz.text(
            TextPrompt {
                prompt,
                placeholder: "https://hc-ping.com/...",
                initial: "",
                secret: true,
                empty_summary: has_existing.then_some("Keep existing credential"),
            },
            |input| {
                if input.is_empty() && has_existing {
                    return Ok(());
                }
                notify::validate_https_url(input)
            },
        )?;
        if !url.is_empty() {
            plan.secrets.push(SecretWrite {
                path: target_path.clone(),
                value: url,
            });
        }
        if ctx.config.notifications.heartbeat_url_file.as_ref() != Some(&target_path) {
            plan.patch.heartbeat_url_file = Some(Some(target_path.clone()));
        }
        if ctx.config.notifications.heartbeat_schedule.as_ref() != Some(&chosen_schedule) {
            plan.patch.heartbeat_schedule = Some(Some(chosen_schedule));
        }
        plan.active_heartbeat = Some(target_path);
    } else if ctx.config.notifications.heartbeat_url_file.is_some()
        || ctx.config.notifications.heartbeat_schedule.is_some()
    {
        plan.patch.heartbeat_url_file = Some(None);
        plan.patch.heartbeat_schedule = Some(None);
    }

    if (want_webhook || want_heartbeat)
        && ctx.host.systemd
        && ctx.module_enabled("systemd")
        && !systemd::notify_timer_enabled(ctx)
    {
        plan.enable_notify_timer = true;
    }

    Ok(())
}

pub(crate) fn run_section<B: Backend>(
    ctx: &Context<'_>,
    section: Section,
    wiz: &mut Wizard<B>,
    plan: &mut SetupPlan,
    full_oobe: bool,
) -> AppResult<()> {
    match section {
        Section::Host => run_host(ctx, wiz, plan),
        Section::Schedule => run_schedule(ctx, wiz, plan),
        Section::Updates => run_updates(ctx, wiz, plan, full_oobe),
        Section::Docker => run_docker(ctx, wiz, plan, full_oobe),
        Section::Notifications => run_notifications(ctx, wiz, plan, full_oobe),
    }
}

fn config_file_exists(ctx: &Context<'_>) -> bool {
    ctx.paths.config_dir.join("config.toml").is_file()
}

fn default_secret_path(config_dir: &Path, filename: &str) -> PathBuf {
    config_dir.join("secrets").join(filename)
}

fn validate_calendar_expr(input: &str, can_analyze: bool) -> Result<(), String> {
    if input.is_empty()
        || input.len() > 512
        || input.contains(['%', '\\'])
        || !input
            .bytes()
            .all(|byte| byte == b' ' || byte.is_ascii_graphic())
    {
        return Err("Enter a printable systemd calendar expression".into());
    }
    if can_analyze {
        schedule::calendar(input)
            .map(|_| ())
            .map_err(|e| e.message)?;
    }
    Ok(())
}
