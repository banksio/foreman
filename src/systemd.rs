use crate::{AppResult, Context, Error, process, store};
use chrono::NaiveTime;
use std::path::Path;
use std::time::Duration;

pub const MANAGED: &str = "# Managed by Foreman";
pub const RUNNER: &str = "/usr/bin/foreman";
pub fn runner() -> &'static str {
    if crate::updater::uses_local_binary() {
        crate::updater::EXECUTABLE
    } else {
        RUNNER
    }
}

pub const RESUME: &str = "foreman-resume.service";
pub const WINDOW: &str = "foreman-window.timer";

pub fn systemctl(args: &[&str]) -> AppResult<process::Output> {
    process::run("systemctl", args, Duration::from_secs(45))
}

pub fn checked(args: &[&str]) -> AppResult<()> {
    let output = systemctl(args)?;
    if !output.success {
        let reason = output
            .stderr
            .lines()
            .last()
            .unwrap_or("systemctl did not report a reason");
        let status = output
            .code
            .map_or_else(|| "terminated".into(), |code| format!("exit {code}"));
        return Err(Error::failed(format!(
            "systemctl {} failed ({status}): {reason}",
            args.join(" ")
        )));
    }
    Ok(())
}

pub fn require(ctx: &Context<'_>) -> AppResult<()> {
    if ctx.host.systemd && ctx.module_enabled("systemd") {
        Ok(())
    } else {
        Err(Error::blocked("No active systemd provider on this host"))
    }
}

pub fn require_legacy_resolution(ctx: &Context<'_>) -> AppResult<()> {
    let units = legacy_units(ctx);
    if units.is_empty() {
        return Ok(());
    }
    Err(Error::blocked(format!(
        "Resolve legacy Foreman units first: {}",
        units.join(", ")
    )))
}

pub fn legacy_units(ctx: &Context<'_>) -> Vec<String> {
    let mut legacy = Vec::new();
    if std::fs::symlink_metadata(ctx.paths.units.join(RESUME)).is_ok() {
        legacy.push(RESUME.into());
    }

    let window = ctx.paths.units.join(WINDOW);
    if !is_managed(&window)
        && (std::fs::symlink_metadata(&window).is_ok()
            || (ctx.host.systemd
                && systemctl(&["is-active", "--quiet", "--", WINDOW])
                    .is_ok_and(|output| output.success)))
    {
        legacy.push(WINDOW.into());
    }

    if ctx.host.systemd {
        let timers = systemctl(&[
            "list-unit-files",
            "--type=timer",
            "--no-legend",
            "--no-pager",
            "*foreman*",
        ]);
        if let Ok(output) = timers {
            for line in output.stdout.lines() {
                let mut fields = line.split_whitespace();
                let Some(unit) = fields.next() else { continue };
                if !unit.starts_with("foreman-job-")
                    && !matches!(unit, WINDOW | "foreman-notify.timer")
                    && (fields
                        .next()
                        .is_some_and(|state| state.starts_with("enabled"))
                        || systemctl(&["is-active", "--quiet", "--", unit])
                            .is_ok_and(|output| output.success))
                {
                    legacy.push(unit.into());
                }
            }
        }
    }
    legacy
}

pub fn is_managed(path: &Path) -> bool {
    store::read(path)
        .ok()
        .flatten()
        .is_some_and(|data| data.lines().next() == Some(MANAGED))
}

pub fn check_owned(path: &Path) -> AppResult<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() || !is_managed(path) => Err(Error::blocked(format!(
            "Refusing to replace unowned unit {}",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub fn install_resume(ctx: &Context<'_>) -> AppResult<()> {
    require(ctx)?;
    require_legacy_resolution(ctx)?;
    checked(&["enable", RESUME])
}

pub fn arm_window(ctx: &Context<'_>, at: NaiveTime) -> AppResult<()> {
    install_resume(ctx)?;
    arm_continuation(ctx, &format!("OnCalendar=*-*-* {}", at.format("%H:%M:%S")))
}

pub fn arm_delay(ctx: &Context<'_>, seconds: i64) -> AppResult<()> {
    arm_continuation(ctx, &format!("OnActiveSec={seconds}s"))
}

fn arm_continuation(ctx: &Context<'_>, trigger: &str) -> AppResult<()> {
    let path = ctx.paths.units.join(WINDOW);
    check_owned(&path)?;
    let unit = format!(
        "{MANAGED}\n[Unit]\nDescription=Resume saved Foreman maintenance\n\n[Timer]\n{trigger}\nAccuracySec=1s\nUnit={RESUME}\n\n[Install]\nWantedBy=timers.target\n"
    );
    store::atomic_write(&path, unit.as_bytes(), 0o644)?;
    checked(&["daemon-reload"])?;
    checked(&["enable", WINDOW])?;
    checked(&["restart", WINDOW])
}

pub fn clear_window(ctx: &Context<'_>) -> AppResult<()> {
    let path = ctx.paths.units.join(WINDOW);
    if !is_managed(&path) {
        return Ok(());
    }
    if ctx.host.systemd {
        // A timer can stop while its already-started service completes.
        checked(&["disable", "--now", WINDOW])?;
    }
    store::remove(&path)?;
    if ctx.host.systemd {
        checked(&["daemon-reload"])?;
    }
    Ok(())
}

pub const NOTIFY_TIMER: &str = "foreman-notify.timer";

pub fn notify_timer_enabled(ctx: &Context<'_>) -> bool {
    ctx.host.systemd
        && systemctl(&["is-enabled", "--quiet", "--", NOTIFY_TIMER])
            .is_ok_and(|output| output.success)
}

pub fn enable_notify_timer(ctx: &Context<'_>) -> AppResult<()> {
    require(ctx)?;
    checked(&["enable", "--now", NOTIFY_TIMER])
}

const INHIBIT_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin:/usr/local/sbin:/usr/local/bin";

fn inhibit_args() -> &'static [&'static str] {
    &[
        "--what=sleep:idle:handle-lid-switch",
        "--who=Foreman",
        "--why=Foreman maintenance in progress",
        "--mode=block",
        "--",
        "cat",
    ]
}

pub struct Inhibitor {
    stdin: Option<std::process::ChildStdin>,
    child: std::process::Child,
}

impl Inhibitor {
    fn spawn(program: &str, args: &[&str]) -> std::io::Result<Self> {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        let mut child = Command::new(program)
            .args(args)
            .env_clear()
            .env("PATH", INHIBIT_PATH)
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()?;
        let stdin = child.stdin.take();
        Ok(Self { stdin, child })
    }
}

impl Drop for Inhibitor {
    fn drop(&mut self) {
        // Closing stdin sends EOF to `cat`, causing systemd-inhibit to release cleanly.
        drop(self.stdin.take());
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => break,
            }
        }
        let group = -(self.child.id() as libc::pid_t);
        unsafe {
            libc::kill(group, libc::SIGKILL);
        }
        let _ = self.child.wait();
    }
}

pub fn inhibit(ctx: &Context<'_>) -> Option<Inhibitor> {
    use std::io::Read;
    if ctx.dry_run || !ctx.module_enabled("systemd") || !process::available("systemd-inhibit") {
        return None;
    }
    match Inhibitor::spawn("systemd-inhibit", inhibit_args()) {
        Ok(mut guard) => {
            std::thread::sleep(Duration::from_millis(30));
            if let Ok(Some(status)) = guard.child.try_wait() {
                let mut stderr = String::new();
                if let Some(mut err) = guard.child.stderr.take() {
                    let _ = err.read_to_string(&mut stderr);
                }
                let detail = stderr.lines().last().unwrap_or("").trim();
                let reason = if detail.is_empty() {
                    format!("exited with {status}")
                } else {
                    detail.to_owned()
                };
                ctx.err.warn(&format!(
                    "Could not acquire systemd sleep inhibitor: {reason}"
                ));
                return None;
            }
            // Drop read end of stderr? Keeping it closed avoids blocking if child writes later.
            let _ = guard.child.stderr.take();
            Some(guard)
        }
        Err(error) => {
            ctx.err.warn(&format!(
                "Could not acquire systemd sleep inhibitor: {error}"
            ));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inhibit_args_cover_sleep_idle_and_lid_switch_without_blocking_reboot() {
        let args = inhibit_args();
        assert!(args.contains(&"--what=sleep:idle:handle-lid-switch"));
        assert!(!args.iter().any(|arg| arg.contains("shutdown")));
        assert_eq!(args.last(), Some(&"cat"));
    }

    #[test]
    fn inhibitor_releases_child_promptly_on_drop() {
        let mut guard = Inhibitor::spawn("cat", &[]).unwrap();
        assert!(guard.child.try_wait().unwrap().is_none());
        let pid = guard.child.id() as libc::pid_t;
        drop(guard);
        // Process has already been reaped on Drop; kill(pid, 0) should report ESRCH.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    }
}
