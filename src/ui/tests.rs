use super::*;
use crate::{
    Config, Paths, StackFilter, Status,
    docker::{Inspection, StackList, StackStatus},
    host::{Host, RebootStatus},
    model::RebootMode,
};
use serde_json::json;
use unicode_width::UnicodeWidthStr;

const WIDTHS: [usize; 6] = [40, 60, 80, 100, 120, 160];

fn terminal(width: usize) -> Terminal {
    Terminal {
        width,
        color: false,
        verbose: false,
        full: false,
    }
}
fn stack(id: &str, code: &'static str) -> StackStatus {
    let enrolled = !matches!(code, "not_enrolled" | "external");
    StackStatus {
        mode: if !enrolled {
            "unenrolled"
        } else if id == "caddy" {
            "managed"
        } else {
            "enrolled"
        },
        update_policy: "check_only",
        monitoring: enrolled,
        notifications: enrolled,
        ignored_services: Default::default(),
        migration_pending: false,
        last_checked: None,
        audit: vec![],
        health: crate::docker::Health {
            status: "running".into(),
            ..Default::default()
        },
        id: id.into(),
        project: id.into(),
        workdir: Some(format!("/srv/containers/production/compose/projects/文書/{id}").into()),
        files: vec![],
        services: vec![],
        enrolled,
        enabled: enrolled && code != "paused",
        migration_candidate: false,
        enroll_command: None,
        eligibility: code,
        reason: None,
        warnings: vec![],
        last_result: None,
        recovery_pending: code == "recovery_pending",
    }
}
fn list() -> StackList {
    StackList {
        schema_version: 1,
        discovery_error: None,
        stacks: vec![
            stack("caddy", "eligible"),
            stack("immich", "config_drift"),
            stack("paperless", "not_enrolled"),
        ],
    }
}
fn render(t: Terminal, l: &StackList) -> String {
    let mut v = View::new(t);
    v.stacks(t, l, l.stacks.len());
    v.text
}
fn fits(text: &str, width: usize) {
    for line in text.lines() {
        assert!(line.width() <= width, "{width}: {line}")
    }
}

#[test]
fn inventory_snapshots() {
    let ansi = regex::Regex::new("\x1b\\[[0-9;]*m").unwrap();
    let mut snapshot = String::new();
    for width in WIDTHS {
        let mut term = terminal(width);
        let plain = render(term, &list());
        fits(&plain, width);
        assert!(plain.contains("STACK ID"));
        assert!(plain.contains("foreman docker stack show immich"));
        assert!(!plain.contains("Explicit enrollment"));
        if width == 80 {
            assert!(plain.contains('…'));
            for id in ["caddy", "paperless", "immich"] {
                assert_eq!(plain.lines().filter(|s| s.starts_with(id)).count(), 1)
            }
        }
        term.color = true;
        let colored = render(term, &list());
        assert!(colored.contains("\x1b[32mManaged"));
        assert!(colored.contains("\x1b[36mEnrolled"));
        assert_eq!(ansi.replace_all(&colored, ""), plain);
        snapshot.push_str(&format!("--- {width} columns ---\n{plain}"));
    }
    assert_eq!(snapshot, include_str!("snapshots/stacks.txt"));
}

#[test]
fn paths_and_ids_are_recoverable() {
    let mut l = list();
    let long = "a".repeat(100);
    l.stacks.push(stack(&long, "not_enrolled"));
    let mut term = terminal(80);
    let text = render(term, &l);
    assert!(text.contains(&long));
    assert!(text.lines().any(|line| line.starts_with("caddy  ")));
    term.full = true;
    let full = render(term, &l);
    assert!(!full.contains('…'));
    assert!(full.contains(l.stacks[0].workdir.as_ref().unwrap().to_str().unwrap()));
    for n in 0..=30 {
        let path = "/a/e\u{301}/文書/👩‍💻/compose.yaml";
        let fitted = layout::middle(path, n);
        assert!(fitted.width() <= n);
        assert!(!fitted.contains("e…") && !fitted.contains("…\u{301}"));
        assert!(!fitted.contains("👩…") && !fitted.contains("…💻"));
    }
    assert_eq!(layout::clean("x\n\t\x1b]52;\u{202e}z"), "x  ]52;z");
}

#[test]
fn filters_do_not_conflate_enrollment_with_eligibility() {
    let attention = StackFilter {
        attention: true,
        ..Default::default()
    };
    let enrolled = StackFilter {
        enrolled: true,
        ..Default::default()
    };
    let discovered = StackFilter {
        unenrolled: true,
        ..Default::default()
    };
    for code in [
        "eligible",
        "not_enrolled",
        "external",
        "paused",
        "excluded",
        "disabled",
        "stopped",
        "config_drift",
        "identity_mismatch",
        "untrusted_inputs",
        "database",
        "docker_unavailable",
        "recovery_pending",
    ] {
        let row = stack("example", code);
        assert_ne!(enrolled.matches(&row), discovered.matches(&row));
        assert_eq!(
            attention.matches(&row),
            matches!(
                code,
                "config_drift"
                    | "identity_mismatch"
                    | "untrusted_inputs"
                    | "database"
                    | "docker_unavailable"
                    | "recovery_pending"
            )
        );
    }
    let mut l = list();
    let schema = serde_json::to_value(&l).unwrap();
    l.stacks.retain(|r| discovered.matches(r));
    assert_eq!(
        serde_json::to_value(&l).unwrap(),
        json!({"schema_version":1,"discovery_error":null,"stacks":[schema["stacks"][2]]})
    );
}

#[test]
fn many_stacks_and_failed_discovery() {
    let mut l = list();
    l.stacks = (0..300)
        .map(|i| stack(&format!("project-{i:03}"), "not_enrolled"))
        .collect();
    let text = render(terminal(80), &l);
    fits(&text, 80);
    assert_eq!(
        text.lines().filter(|s| s.starts_with("project-")).count(),
        300
    );
    l.stacks.clear();
    assert!(render(terminal(80), &l).contains("No running Compose"));
    l.discovery_error = Some("Fixture discovery unavailable".into());
    let text = render(terminal(80), &l);
    assert!(text.contains("Discovery unavailable"));
    assert!(!text.contains("No running Compose"));
}

fn fixture(f: impl FnOnce(&Context<'_>)) {
    let host = Host {
        hostname: "fixture".into(),
        os: "Debian".into(),
        architecture: "amd64",
        systemd: true,
        profile: "debian",
        kernel: "6".into(),
        pi_model: None,
        bootloader: None,
    };
    f(&Context {
        config: &Config::default(),
        paths: &Paths::default(),
        host: &host,
        dry_run: true,
        out: terminal(80),
        err: terminal(80),
        progress: false,
    });
}

#[test]
fn suggestions_preserve_shell_quoting_and_suppress_unsafe_input() {
    fixture(|ctx| {
        let mut i = Inspection {
            stack: stack("example", "not_enrolled"),
            profiles: vec![],
            env_file: None,
            trusted_inputs: vec![],
            holds: vec![],
            recovery: None,
            discovery_error: None,
        };
        for path in ["/srv/it's here/$x.yaml", "/srv/name\nfile"] {
            i.stack.enroll_command = Some(vec![
                "sudo".into(),
                "foreman".into(),
                "enroll".into(),
                path.into(),
            ]);
            let mut v = View::new(ctx.out);
            v.inspection(ctx, &i);
            if path.contains('\n') {
                assert!(!v.text.contains("sudo"))
            } else {
                assert!(v.text.contains("'/srv/it'\\''s here/$x.yaml'"))
            }
        }
    })
}

#[test]
fn reports_keep_removals_and_storage_observations_visible() {
    fixture(|ctx| {
        let mut v = View::new(ctx.out);
        v.report(
            ctx,
            Some("upgrade"),
            &Report::new(Outcome::Completed, "Would change packages").detail(
                json!({"actions":[{"kind":"remove","package":"obsolete","architecture":"amd64"}]}),
            ),
        );
        assert!(v.text.contains("Planned") && v.text.contains("obsolete"));
        v.report(
            ctx,
            Some("disk"),
            &Report::new(Outcome::Completed, "Usage").detail(
                json!({"filesystems":[{"path":"/","used_percent":97,"free_bytes":1024}],
                "consumers":[{"path":"/tiny","bytes":512},{"path":"/large","bytes":2048}]}),
            ),
        );
        assert!(v.text.contains("512 B") && v.text.contains("2.0 KiB"));
        assert!(v.text.find("/large") < v.text.find("/tiny"));
        assert!(!v.text.contains('{'));
        assert_eq!(v.text, include_str!("snapshots/report.txt"));
    });
}

#[test]
fn cycle_and_storage_states_are_distinct() {
    fixture(|ctx| {
        for (phase, active, expected) in [
            ("reboot", false, "Pending cycle"),
            ("upgrade", true, "completion unverified"),
            ("finished", false, "Last cycle"),
        ] {
            let now = "2026-01-01T00:00:00Z";
            let cycle=serde_json::from_value(json!({"schema_version":1,"executable_version":"1","configuration":"","started":now,
                "finished":(phase=="finished").then_some(now),"phase":phase,"in_flight":active,"mode":"auto",
                "outcome":(phase=="finished").then_some("completed"),"reports":{}})).unwrap();
            let s = Status {
                updates: Default::default(),
                schema_version: 1,
                generated_at: chrono::Utc::now(),
                foreman_version: "1",
                host: ctx.host.clone(),
                reboot: RebootStatus {
                    needed: false,
                    reason: String::new(),
                    expected_kernel: None,
                },
                reboot_window: String::new(),
                reboot_mode: RebootMode::Auto,
                disk: Report::new(Outcome::Failed, "Storage unavailable"),
                cycle: Some(cycle),
                last_steps: Default::default(),
                providers: vec![],
                schedules: vec![],
                docker: Some(list()),
                podman: None,
                notifications: serde_json::from_value(
                    json!({"schema_version":1,"stale_queued":false,
                    "events":[{"kind":"heartbeat","at":now,"delivered":false,"attempts":1}]}),
                )
                .unwrap(),
                legacy_units: vec![],
            };
            for width in WIDTHS {
                let mut v = View::new(terminal(width));
                v.status(ctx, &s);
                fits(&v.text, width);
                assert!(v.text.contains(expected), "{}", v.text);
                assert!(v.text.contains("Storage unavailable"));
                assert!(v.text.contains("Delivery failed"));
            }
        }
    })
}

#[test]
fn schedule_states_and_times_are_explicit() {
    use crate::schedule::{Entry, Job, JobReboot};
    let job = Job {
        random_delay_sec: 0,
        schema_version: 1,
        generation: "one".into(),
        calendar: "daily".into(),
        run: crate::Step::Disk,
        reboot: JobReboot::Never,
        enabled: true,
    };
    let schedules = [
        Entry {
            name: "daily".into(),
            job: job.clone(),
            next_run: None,
            last_attempt: None,
        },
        Entry {
            name: "weekly".into(),
            job: Job {
                enabled: false,
                ..job
            },
            next_run: None,
            last_attempt: None,
        },
    ];
    for width in WIDTHS {
        let mut v = View::new(terminal(width));
        v.schedules(&schedules);
        fits(&v.text, width);
        assert!(v.text.contains("SCHEDULE NAME"));
        assert!(v.text.contains("Paused"));
        assert!(v.text.contains("foreman schedule show daily"));
        if width >= 80 {
            assert!(v.text.contains("Unavailable"))
        }
    }
}

#[test]
fn compose_preview_exposes_image_and_cleanup_details() {
    fixture(|ctx| {
        let preview = Report::new(Outcome::Completed, "Reviewed stack").detail(json!({
            "stacks":[{"id":"caddy","outcome":"would_change","reason":"New image",
                "changes":[{"service":"web","reference":"image","old_version":"1","new_version":"2"}]}],
            "cleanup":["Would review unused images"]
        }));
        let mut v = View::new(ctx.out);
        v.report(ctx, None, &preview);
        for text in [
            "Planned",
            "Stack ID",
            "caddy",
            "1 → 2",
            "Would review unused images",
        ] {
            assert!(v.text.contains(text));
        }
    });
}

#[test]
fn podman_inventory_fits_all_widths_and_combines_workload_reports() {
    use crate::{
        PodmanFilter,
        podman::{PodmanMode, UnitList, UnitStatus},
    };
    let ansi = regex::Regex::new("\x1b\\[[0-9;]*m").unwrap();
    let unit =
        |id: &str, scope: &str, name: &str, eligibility: &'static str, enrolled: bool| UnitStatus {
            id: id.into(),
            scope: scope.into(),
            name: name.into(),
            service_unit: format!("{name}.service"),
            container_name: name.into(),
            quadlet_path: Some(
                format!("/home/{scope}/.config/containers/systemd/{name}.container").into(),
            ),
            image: Some("ghcr.io/home-assistant/home-assistant:stable".into()),
            local_image: false,
            auto_update_label: Some("registry".into()),
            mode: if enrolled { "enrolled" } else { "unenrolled" },
            update_policy: if enrolled { "automatic" } else { "none" },
            enrolled,
            enabled: enrolled,
            monitoring: enrolled,
            health: "healthy".into(),
            eligibility,
            reason: None,
            warnings: vec![],
            last_checked: None,
            last_result: None,
            recovery_pending: eligibility == "recovery_pending",
        };
    let units = UnitList {
        schema_version: 1,
        mode: PodmanMode::Managed,
        discovery_error: None,
        units: vec![
            unit("chromebook/caddy", "chromebook", "caddy", "eligible", true),
            unit(
                "chromebook/homeassistant",
                "chromebook",
                "homeassistant",
                "config_drift",
                true,
            ),
            unit(
                "root/watchtower",
                "root",
                "watchtower",
                "not_enrolled",
                false,
            ),
        ],
    };
    for width in WIDTHS {
        let mut term = terminal(width);
        let mut plain_view = View::new(term);
        plain_view.podman_units(term, &units, units.units.len());
        fits(&plain_view.text, width);
        assert!(plain_view.text.contains("UNIT ID"));
        if width >= 60 {
            assert!(
                plain_view
                    .text
                    .contains("foreman podman unit show chromebook/homeassistant")
            );
        }
        term.color = true;
        let mut color_view = View::new(term);
        color_view.podman_units(term, &units, units.units.len());
        assert_eq!(ansi.replace_all(&color_view.text, ""), plain_view.text);
    }

    let attention = PodmanFilter {
        attention: true,
        ..Default::default()
    };
    let enrolled = PodmanFilter {
        enrolled: true,
        ..Default::default()
    };
    assert!(attention.matches(&units.units[1]));
    assert!(!attention.matches(&units.units[0]));
    assert!(enrolled.matches(&units.units[0]));
    assert!(!enrolled.matches(&units.units[2]));

    fixture(|ctx| {
        let combined = Report::new(
            Outcome::Completed,
            "docker: Reviewed 1 enrolled Docker stack; podman: Would update 1 Podman Quadlet(s) (managed mode)",
        )
        .detail(json!({
            "stacks": [{"id": "web", "outcome": "current", "reason": "Current"}],
            "quadlets": [{
                "id": "chromebook/caddy",
                "outcome": "would_change",
                "reason": "Newer image available",
                "health": "healthy",
                "image": "docker.io/library/caddy:2-alpine"
            }],
            "cleanup": []
        }));
        let mut v = View::new(ctx.out);
        v.report(ctx, Some("workloads"), &combined);
        assert!(v.text.contains("Planned"));
        assert!(v.text.contains("Stack ID"));
        assert!(v.text.contains("Unit ID"));
        assert!(v.text.contains("chromebook/caddy"));
    });
}

#[test]
fn failure_stderr_details_show_only_in_verbose_output() {
    fixture(|ctx| {
        let report = Report::new(
            Outcome::Failed,
            "APT kernel purge failed. Review /var/log/apt/term.log. E: Unable to locate package foo",
        )
        .detail(json!({
            "stderr": [
                "Reading package lists...",
                "E: Unable to locate package foo"
            ]
        }));
        let mut quiet = View::new(terminal(80));
        quiet.report(ctx, Some("kernels"), &report);
        assert!(quiet.text.contains("Unable to locate package foo"));
        assert!(!quiet.text.contains("Error output"));
        let mut verbose = View::new(Terminal {
            verbose: true,
            ..terminal(80)
        });
        verbose.report(ctx, Some("kernels"), &report);
        assert!(verbose.text.contains("Error output"));
        assert!(verbose.text.contains("Reading package lists..."));

        let err = Terminal::error(crate::Colors::Never, false, true);
        assert!(err.verbose);
        let quiet_err = Terminal::error(crate::Colors::Never, false, false);
        assert!(!quiet_err.verbose);
    });
}

#[test]
fn migration_pending_shows_rollback_guidance_and_narrow_tables_never_underflow() {
    let mut stacks = list();
    stacks.stacks[0].migration_pending = true;
    stacks.stacks[0].recovery_pending = true;
    stacks.stacks[0].eligibility = "migration_pending";
    stacks.stacks[0].reason =
        Some("Unfinished migration requires sudo foreman docker stack rollback caddy".into());

    for width in [24, 32, 40, 80] {
        let mut v = View::new(terminal(width));
        v.stacks(terminal(width), &stacks, stacks.stacks.len());
        assert!(v.text.contains("Migration pending"), "{}", v.text);
    }

    fixture(|ctx| {
        let i = Inspection {
            stack: stacks.stacks.remove(0),
            profiles: vec![],
            env_file: None,
            trusted_inputs: vec![],
            holds: vec![],
            recovery: None,
            discovery_error: None,
        };
        let mut v = View::new(ctx.out);
        v.inspection(ctx, &i);
        assert!(v.text.contains("Migration pending"), "{}", v.text);
        assert!(
            v.text.contains("sudo foreman docker stack rollback caddy"),
            "{}",
            v.text
        );
    });
}
