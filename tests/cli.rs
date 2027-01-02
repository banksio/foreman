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
        &["setup", "--help"][..],
        &["run", "--help"],
        &["schedule", "add", "--help"],
        &["updates", "migrate", "--help"],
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

#[test]
fn migration_and_filter_flags_are_unambiguous() {
    for args in [
        "docker stacks --managed --in-place",
        "docker stack migrate app --dry-run --apply /root/p",
        "docker stack migrate app --save-plan /root/p --dry-run",
        "docker stack migrate app --harden app=drop-all --apply /root/p",
        "docker stack policy app --auto-update --check-only",
        "docker stack enroll compose.yaml --auto-update --check-only",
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
    ] {
        let result = cli().args(args).output().unwrap();
        assert_eq!(result.status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn setup_cli_contracts() {
    let json_rejected = cli().args(["setup", "--json"]).output().unwrap();
    assert_eq!(json_rejected.status.code(), Some(2));
    assert!(json_rejected.stdout.is_empty());

    // Piped / non-TTY stdin fails immediately with exit code 2 instead of blocking.
    let non_tty = cli().args(["setup", "--dry-run"]).output().unwrap();
    assert_eq!(non_tty.status.code(), Some(2));
    assert!(non_tty.stdout.is_empty());

    let bad_section = cli()
        .args(["setup", "nonexistent", "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(bad_section.status.code(), Some(2));

    for section in ["host", "schedule", "updates", "docker", "notifications"] {
        let non_tty_sec = cli()
            .args(["setup", section, "--dry-run"])
            .output()
            .unwrap();
        assert_eq!(non_tty_sec.status.code(), Some(2), "{section}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn setup_pty_raw_mode_and_ctrl_c_restore_termios() {
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::FromRawFd;
    use std::process::Stdio;
    use std::thread;
    use std::time::{Duration, Instant};

    fn open_pty() -> (File, File, libc::c_int) {
        let mut master: libc::c_int = -1;
        let mut slave: libc::c_int = -1;
        let ws = libc::winsize {
            ws_row: 24,
            ws_col: 60,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &ws,
            )
        };
        assert_eq!(rc, 0, "openpty failed");
        let check_fd = unsafe { libc::dup(slave) };
        assert!(check_fd >= 0);
        unsafe {
            (
                File::from_raw_fd(master),
                File::from_raw_fd(slave),
                check_fd,
            )
        }
    }

    // 1. Ctrl+C in raw mode cancels cleanly (exit 3) and restores canonical termios flags.
    let (mut master, slave, check_fd) = open_pty();
    let slave_out = slave.try_clone().unwrap();
    let slave_err = slave.try_clone().unwrap();
    let mut child = cli()
        .args(["setup", "host", "--dry-run"])
        .stdin(Stdio::from(slave))
        .stdout(Stdio::from(slave_out))
        .stderr(Stdio::from(slave_err))
        .spawn()
        .unwrap();

    let mut transcript = Vec::new();
    let mut sent_ctrl_c = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buf = [0u8; 512];
    unsafe {
        let flags = libc::fcntl(std::os::fd::AsRawFd::as_raw_fd(&master), libc::F_GETFL);
        libc::fcntl(
            std::os::fd::AsRawFd::as_raw_fd(&master),
            libc::F_SETFL,
            flags | libc::O_NONBLOCK,
        );
    }
    loop {
        match master.read(&mut buf) {
            Ok(n) if n > 0 => {
                transcript.extend_from_slice(&buf[..n]);
                if !sent_ctrl_c
                    && String::from_utf8_lossy(&transcript).contains("Automatic reboot policy")
                {
                    master.write_all(b"\x03").unwrap();
                    let _ = master.flush();
                    sent_ctrl_c = true;
                }
            }
            _ => {}
        }
        if let Some(status) = child.try_wait().unwrap() {
            while let Ok(n) = master.read(&mut buf) {
                if n == 0 {
                    break;
                }
                transcript.extend_from_slice(&buf[..n]);
            }
            assert!(sent_ctrl_c, "prompt never rendered before exit");
            assert_eq!(status.code(), Some(3));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for foreman setup"
        );
        thread::sleep(Duration::from_millis(20));
    }

    let text = String::from_utf8_lossy(&transcript);
    assert!(text.contains("Setup cancelled"), "{text}");

    let mut restored = std::mem::MaybeUninit::<libc::termios>::uninit();
    assert_eq!(
        unsafe { libc::tcgetattr(check_fd, restored.as_mut_ptr()) },
        0
    );
    let restored = unsafe { restored.assume_init() };
    unsafe {
        libc::close(check_fd);
    }
    let expected = libc::ICANON | libc::ECHO | libc::ISIG;
    assert_eq!(
        restored.c_lflag & expected,
        expected,
        "raw mode failed to restore ICANON | ECHO | ISIG"
    );
}
