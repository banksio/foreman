use std::process::Command;

fn cli() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_foreman"));
    command
        .env_remove("NO_COLOR")
        .env_remove("FORCE_COLOR")
        .env("COLUMNS", "80");
    command
}

#[test]
fn flags_and_json_contract() {
    let invalid = cli()
        .args(["docker", "stacks", "--enrolled", "--attention"])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    let preview = cli().args(["run", "--json", "--dry-run"]).output().unwrap();
    assert_eq!(preview.status.code(), Some(2));
    assert!(preview.stdout.is_empty());
}

#[test]
fn help_respects_streams_and_width() {
    for args in [
        &["run", "--help"][..],
        &["schedule", "add", "--help"],
        &["updates", "migrate", "--help"],
        &["docker", "stacks", "--help"],
        &["docker", "stack", "enroll", "--help"],
        &["podman", "units", "--help"],
        &["podman", "unit", "enroll", "--help"],
    ] {
        let plain = cli().args(args).output().unwrap();
        assert!(plain.status.success());
        assert!(!plain.stdout.contains(&27));
        for line in String::from_utf8(plain.stdout).unwrap().lines() {
            assert!(line.len() <= 80, "{line}")
        }
        for width in [40, 60] {
            let narrow = cli()
                .env("COLUMNS", width.to_string())
                .args(args)
                .output()
                .unwrap();
            for line in String::from_utf8(narrow.stdout).unwrap().lines() {
                assert!(line.len() <= width, "{line}");
            }
        }
        let colored = cli()
            .args(["--color", "always"])
            .args(args)
            .output()
            .unwrap();
        assert!(colored.stdout.contains(&27));
        let disabled = cli()
            .env("NO_COLOR", "1")
            .env("FORCE_COLOR", "1")
            .args(args)
            .output()
            .unwrap();
        assert!(!disabled.stdout.contains(&27));
    }
}

#[test]
fn migration_and_filter_flags_are_unambiguous() {
    for args in [
        "docker stacks --managed --in-place",
        "docker stack migrate app --dry-run --apply /root/p",
        "docker stack migrate app --save-plan /root/p --dry-run",
        "docker stack migrate app --harden app=drop-all --apply /root/p",
        "docker stack policy app --auto-update --check-only",
        "docker stack enroll compose.yaml --auto-update --check-only",
        "podman units --enrolled --attention",
        "podman unit enroll root/caddy --auto-update --check-only",
        "podman unit policy root/caddy --auto-update --check-only",
    ] {
        let out = cli().args(args.split_whitespace()).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args}");
    }
    let help = cli()
        .args(["docker", "stack", "migrate", "--help"])
        .output()
        .unwrap();
    let text = String::from_utf8(help.stdout).unwrap();
    for flag in [
        "--apply",
        "--dry-run",
        "--in-place",
        "--save-plan",
        "--harden",
    ] {
        assert!(text.contains(flag));
    }
}

#[test]
fn updates_status_and_exclusive_flags() {
    let status = cli()
        .args(["updates", "status", "--json"])
        .output()
        .unwrap();
    assert!(status.status.success());
    let data: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(data["schema_version"], 1);
    assert!(data["categories"].is_array());
    for args in [
        &[
            "updates",
            "migrate",
            "--apply",
            "/root/plan",
            "--policy",
            "full",
        ][..],
        &[
            "updates",
            "migrate",
            "--save-plan",
            "/root/plan",
            "--dry-run",
        ],
        &["updates", "migrate", "--json"],
        &["run", "updates", "--reboot-now", "--dry-run"],
        &["run", "upgrade", "--category", "packages", "--dry-run"],
        &["run", "upgrade", "--unit", "root/caddy", "--dry-run"],
    ] {
        let result = cli().args(args).output().unwrap();
        assert_eq!(result.status.code(), Some(2), "{args:?}");
    }

    let podman_units = cli().args(["podman", "units", "--json"]).output().unwrap();
    assert!(podman_units.status.success());
    let podman_json: serde_json::Value = serde_json::from_slice(&podman_units.stdout).unwrap();
    assert_eq!(podman_json["schema_version"], 1);
    assert_eq!(podman_json["mode"], "managed");
    assert!(podman_json["units"].is_array());
}
