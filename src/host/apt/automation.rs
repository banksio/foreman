use super::*;
use crate::{
    store, systemd,
    updates::{Native, Policy, Provider},
};
use sha2::{Digest, Sha256};

pub struct Apt;
const FILE: &str = "/etc/apt/apt.conf.d/99zz-foreman-updates";
const BODY: &str = "// Managed by Foreman\nAPT::Periodic::Unattended-Upgrade \"0\";\n";
fn owns() -> AppResult<bool> {
    let path = Path::new(FILE);
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    }
    store::trusted_file(path)?;
    if fs::read_to_string(path)? != BODY {
        return Err(Error::blocked(
            "Conflicting Foreman APT override. Review the file manually",
        ));
    }
    Ok(true)
}
fn config(raw: &str) -> Native {
    let mut n = Native {
        engine: "unattended-upgrades".into(),
        interval: "0".into(),
        ..Default::default()
    };
    let mut periodic = true;
    let mut hash = Sha256::new();
    let set_blocker = |slot: &mut Option<String>, msg: &str| {
        if slot.is_none() {
            *slot = Some(msg.into());
        }
    };
    for line in raw.lines() {
        let Some((key, v)) = line.split_once(' ') else {
            continue;
        };
        let k = key.to_ascii_lowercase();
        let value = v.trim_end_matches(';').trim_matches('"');
        let lower = value.to_ascii_lowercase();
        let periodic_yes = !matches!(lower.as_str(), "false" | "0" | "no" | "off");
        let explicit_yes = !lower.is_empty() && periodic_yes;
        if k == "apt::periodic::unattended-upgrade" {
            n.interval = value.to_owned();
            continue;
        }
        if k.starts_with("apt::periodic::") || k.starts_with("unattended-upgrade::") {
            hash.update(line.as_bytes());
            hash.update([0]);
        }
        match k.as_str() {
            "apt::periodic::enable" => periodic = periodic_yes,
            "unattended-upgrade::automatic-reboot" => n.reboot = explicit_yes,
            "unattended-upgrade::installonshutdown" if explicit_yes => {
                set_blocker(
                    &mut n.blocker,
                    "Disable installation at shutdown before migration",
                );
            }
            "unattended-upgrade::origins-pattern::"
            | "unattended-upgrade::allowed-origins::"
            | "unattended-upgrade::package-blacklist::"
            | "unattended-upgrade::package-whitelist::"
                if !value.contains("://") && !value.contains('@') =>
            {
                n.rules.push(format!("{key} {value}"))
            }
            _ => (),
        }
    }
    let interval_lower = n.interval.to_ascii_lowercase();
    let (interval_enabled, interval_valid) =
        if matches!(interval_lower.as_str(), "" | "false" | "no" | "off") {
            (false, true)
        } else if interval_lower == "always" {
            (true, true)
        } else if let Ok(days) = n.interval.parse::<u32>() {
            (days > 0, true)
        } else {
            (true, false)
        };
    n.enabled = periodic && interval_enabled;
    if n.reboot {
        set_blocker(
            &mut n.blocker,
            "Disable unattended automatic reboot before migration",
        );
    }
    if !interval_valid {
        set_blocker(&mut n.blocker, "Unsupported periodic update interval");
    }
    n.fingerprint = format!("{:x}", hash.finalize());
    n
}
fn active(unit: &str) -> bool {
    systemd::systemctl(&["show", "-p", "ActiveState", "--value", unit])
        .is_ok_and(|r| matches!(r.stdout.trim(), "active" | "activating" | "deactivating"))
}
impl Provider for Apt {
    fn id(&self) -> &'static str {
        "apt"
    }
    fn category(&self) -> &'static str {
        "packages"
    }
    fn module(&self) -> &'static str {
        "debian"
    }
    fn policies(&self) -> Vec<Policy> {
        vec![Policy::Standard, Policy::Full]
    }
    fn inspect(&self, ctx: &Context) -> AppResult<Native> {
        let result = process::run("apt-config", &["dump"], Duration::from_secs(15))?;
        if !result.success || result.stderr.contains("Permission denied") {
            return Err(Error::blocked(
                "Cannot inspect APT settings. Try sudo foreman updates status",
            ));
        }
        let mut n = config(&result.stdout);
        n.owned = owns()?;
        n.installed = Path::new("/usr/bin/unattended-upgrade").is_file();
        if ctx.host.systemd {
            n.running = active("apt-daily-upgrade.service") || active("apt-daily.service");
            if n.enabled || n.owned {
                let timer = "apt-daily-upgrade.timer";
                let unit = systemd::systemctl(&[
                    "show",
                    "-p",
                    "ExecStart",
                    "-p",
                    "DropInPaths",
                    "apt-daily-upgrade.service",
                ])?;
                if !active(timer)
                    || !systemd::systemctl(&["is-enabled", "--quiet", timer])?.success
                    || !unit
                        .stdout
                        .contains("/usr/lib/apt/apt.systemd.daily install")
                    || unit
                        .stdout
                        .lines()
                        .any(|l| l.starts_with("DropInPaths=") && l != "DropInPaths=")
                {
                    n.blocker =
                        Some("Verify the native APT timer and custom service overrides".into());
                    n.enabled = false
                }
            }
        } else {
            n.blocker = Some("A running systemd manager is required".into());
            n.enabled = false
        }
        if !n.installed {
            n.enabled = false;
            if n.owned || n.interval != "0" {
                n.blocker = Some("unattended-upgrade executable missing".into())
            }
        }
        Ok(n)
    }
    fn lock(&self) -> AppResult<fs::File> {
        let dir = process::run(
            "apt-config",
            &["shell", "STATE", "Dir::State/d"],
            Duration::from_secs(10),
        )?;
        if !dir.success || dir.stdout.trim() != "STATE='/var/lib/apt/'" {
            return Err(Error::blocked(
                "Custom APT state directory requires manual review",
            ));
        }
        store::lock(Path::new("/var/lib/apt/daily_lock")).map_err(|e| {
            if e.outcome == Outcome::Busy {
                Error::busy("APT daily maintenance is running")
            } else {
                e
            }
        })
    }
    fn transfer(&self, enable: bool) -> AppResult<()> {
        let path = Path::new(FILE);
        if enable {
            use std::io::Write;
            use std::os::unix::fs::PermissionsExt;
            let parent = path.parent().unwrap();
            let mut f = tempfile::NamedTempFile::new_in(parent)?;
            store::trusted_file(f.path())?;
            f.write_all(BODY.as_bytes())?;
            f.as_file()
                .set_permissions(fs::Permissions::from_mode(0o644))?;
            f.as_file().sync_all()?;
            f.persist_noclobber(path).map_err(|_| {
                Error::blocked("Cannot install APT override without replacing another file")
            })?;
            fs::File::open(parent)?.sync_all()?;
        } else if owns()? {
            store::remove(path)?
        }
        Ok(())
    }
    fn execute(&self, ctx: &Context, policy: Policy) -> AppResult<Report> {
        if policy == Policy::Full {
            return upgrade_with_retry(ctx, true);
        }
        if ctx.dry_run {
            return Ok(Report::new(
                Outcome::Unchanged,
                "Would refresh indexes and run unattended-upgrade using native selection rules. Package counts unavailable in preview",
            ));
        }
        let env = apt_env(ctx);
        validate_sources(&env)?;
        if audit(&env)? {
            return Err(Error::blocked("Resolve interrupted dpkg operations first"));
        }
        refresh(ctx.progress, true, &env)?;
        let n = self.inspect(ctx)?;
        if n.blocker.is_some() || !n.owned || n.enabled {
            return Err(Error::blocked("Native automation settings changed"));
        }
        let result = process::run_env(
            "/usr/bin/unattended-upgrade",
            &[],
            Duration::from_secs(14400),
            &env,
        )?;
        if !result.success {
            if result.stdout.contains("Cache lock can not be acquired")
                || result.stderr.contains("Lock file is already taken")
            {
                return Err(Error::busy("Package manager busy"));
            }
            return Err(crate::host::error_with_stderr(
                Outcome::Failed,
                "Automatic updates failed. Review /var/log/unattended-upgrades/",
                &result.stderr,
            ));
        }
        if audit(&env)? {
            return Err(Error::failed(
                "Package verification failed. Review dpkg --audit",
            ));
        }
        Ok(Report::new(
            Outcome::Completed,
            "Native package update check completed",
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_settings() {
        let raw = "APT::Periodic::Unattended-Upgrade \"1\";\nUnattended-Upgrade::Origins-Pattern:: \"origin=Debian\";";
        let a = config(raw);
        assert!(a.enabled && a.rules.len() == 1);
        let b = config(&raw.replace('1', "0"));
        assert!(!b.enabled);
        assert_eq!(a.fingerprint, b.fingerprint);
        assert!(
            config("Unattended-Upgrade::Automatic-Reboot \"true\";")
                .blocker
                .is_some()
        );
        assert!(
            config("Unattended-Upgrade::InstallOnShutdown \"1\";")
                .blocker
                .is_some()
        );
        assert!(
            config("Unattended-Upgrade::Automatic-Reboot \"\";")
                .blocker
                .is_none()
        );
        assert!(!config("APT::Periodic::Unattended-Upgrade \"00\";").enabled);
        assert!(!config("APT::Periodic::Unattended-Upgrade \"false\";").enabled);
        assert!(!config("APT::Periodic::Unattended-Upgrade \"\";").enabled);
    }
}
