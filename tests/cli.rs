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
        &["docker", "stacks", "--help"],
        &["docker", "stack", "enroll", "--help"],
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
