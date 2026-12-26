use super::quadlet::Scope;
use crate::{AppResult, Error, host, process};
use serde::Deserialize;
use std::{ffi::CString, time::Duration};

fn supplementary_groups(user: &str, gid: u32) -> Vec<u32> {
    let Ok(name) = CString::new(user) else {
        return vec![gid];
    };
    let mut ngroups: libc::c_int = 32;
    let mut groups = vec![0 as libc::gid_t; ngroups as usize];
    let rc = unsafe {
        libc::getgrouplist(
            name.as_ptr(),
            gid as libc::gid_t,
            groups.as_mut_ptr(),
            &mut ngroups,
        )
    };
    if rc == -1 && ngroups > 0 && ngroups <= 256 {
        groups.resize(ngroups as usize, 0);
        let rc2 = unsafe {
            libc::getgrouplist(
                name.as_ptr(),
                gid as libc::gid_t,
                groups.as_mut_ptr(),
                &mut ngroups,
            )
        };
        if rc2 < 0 {
            return vec![gid];
        }
    } else if rc < 0 {
        return vec![gid];
    }
    groups.truncate(ngroups.max(0) as usize);
    if groups.is_empty() { vec![gid] } else { groups }
}

pub struct Runner {
    scope: Scope,
    user: Option<(host::UserInfo, Vec<u32>)>,
}

impl Runner {
    pub fn for_scope(scope: &Scope) -> AppResult<Self> {
        match scope {
            Scope::Rootful => Ok(Self {
                scope: Scope::Rootful,
                user: None,
            }),
            Scope::Rootless(username) => {
                let info = host::lookup_user(username).ok_or_else(|| {
                    Error::blocked(format!("Rootless Podman user {username} does not exist"))
                })?;
                if info.uid == 0 {
                    return Err(Error::blocked(
                        "Rootless Podman execution refuses UID 0; use the root scope for rootful units",
                    ));
                }
                let euid = unsafe { libc::geteuid() };
                if euid != 0 && euid != info.uid {
                    return Err(Error::blocked(format!(
                        "Managing rootless Podman user {username} requires root or running as {username}"
                    )));
                }
                let groups = supplementary_groups(username, info.gid);
                Ok(Self {
                    scope: scope.clone(),
                    user: Some((info, groups)),
                })
            }
        }
    }

    pub fn exec(
        &self,
        program: &str,
        args: &[&str],
        timeout: Duration,
    ) -> AppResult<process::Output> {
        match &self.user {
            None => process::run(program, args, timeout),
            Some((info, groups)) => {
                let runtime_dir = format!("/run/user/{}", info.uid);
                let dbus = format!("unix:path={runtime_dir}/bus");
                let home = info.home.to_string_lossy().into_owned();
                let xdg_config = format!("{home}/.config");
                let xdg_data = format!("{home}/.local/share");
                let env = [
                    ("HOME", home.as_str()),
                    ("USER", info.name.as_str()),
                    ("LOGNAME", info.name.as_str()),
                    ("XDG_RUNTIME_DIR", runtime_dir.as_str()),
                    ("DBUS_SESSION_BUS_ADDRESS", dbus.as_str()),
                    ("XDG_CONFIG_HOME", xdg_config.as_str()),
                    ("XDG_DATA_HOME", xdg_data.as_str()),
                ];
                let run_as = process::RunAs {
                    uid: info.uid,
                    gid: info.gid,
                    groups: groups.clone(),
                };
                process::run_as(program, args, timeout, &env, &run_as)
            }
        }
    }

    pub fn podman(&self, args: &[&str], timeout: Duration) -> AppResult<process::Output> {
        self.exec("podman", args, timeout)
    }

    pub fn systemctl(&self, args: &[&str], timeout: Duration) -> AppResult<process::Output> {
        let mut full = Vec::with_capacity(args.len() + 1);
        if self.scope.is_rootless() {
            full.push("--user");
        }
        full.extend_from_slice(args);
        self.exec("systemctl", &full, timeout)
    }

    pub fn unit_active(&self, service_unit: &str) -> AppResult<bool> {
        let out = self.systemctl(&["is-active", "--", service_unit], Duration::from_secs(15))?;
        Ok(out.success && out.stdout.trim() == "active")
    }

    pub fn restart_unit(&self, service_unit: &str) -> AppResult<()> {
        let out = self.systemctl(&["restart", "--", service_unit], Duration::from_secs(120))?;
        if !out.success {
            return Err(host::error_with_stderr(
                crate::Outcome::Failed,
                &format!("Failed to restart Quadlet unit {service_unit}"),
                &out.stderr,
            ));
        }
        Ok(())
    }

    pub fn inspect_container(&self, name: &str) -> AppResult<Option<ContainerInfo>> {
        let out = self.podman(
            &["container", "inspect", "--", name],
            Duration::from_secs(20),
        )?;
        if !out.success {
            if out.stderr.contains("no such container")
                || out.stderr.contains("no such object")
                || out.stderr.contains("unable to find")
            {
                return Ok(None);
            }
            return Err(host::error_with_stderr(
                crate::Outcome::Failed,
                &format!("Cannot inspect Podman container {name}"),
                &out.stderr,
            ));
        }
        let mut items: Vec<RawContainer> = serde_json::from_str(&out.stdout)
            .map_err(|_| Error::failed("Unexpected JSON from podman container inspect"))?;
        Ok(items.pop().map(ContainerInfo::from))
    }

    pub fn image_id(&self, reference: &str) -> AppResult<String> {
        let out = self.podman(
            &["image", "inspect", "--format", "{{.Id}}", "--", reference],
            Duration::from_secs(20),
        )?;
        if !out.success {
            return Err(host::error_with_stderr(
                crate::Outcome::Failed,
                &format!("Cannot inspect Podman image {reference}"),
                &out.stderr,
            ));
        }
        let id = out.stdout.trim().to_owned();
        if !valid_image_id(&id) {
            return Err(Error::failed("Podman returned an invalid image ID"));
        }
        Ok(id)
    }

    pub fn image_digest(&self, reference: &str) -> AppResult<Option<String>> {
        let out = self.podman(
            &[
                "image",
                "inspect",
                "--format",
                "{{.Digest}}",
                "--",
                reference,
            ],
            Duration::from_secs(20),
        )?;
        if !out.success {
            return Ok(None);
        }
        let digest = out.stdout.trim();
        Ok((!digest.is_empty() && digest != "<no value>").then(|| digest.to_owned()))
    }

    pub fn remote_manifest_digest(&self, reference: &str) -> AppResult<Option<String>> {
        let out = self.podman(
            &["manifest", "inspect", "--", reference],
            Duration::from_secs(60),
        )?;
        if !out.success {
            return Ok(None);
        }
        let value: serde_json::Value = match serde_json::from_str(&out.stdout) {
            Ok(v) => v,
            Err(_) => return Ok(None),
        };
        if let Some(digest) = value
            .get("config")
            .and_then(|c| c.get("digest"))
            .and_then(|d| d.as_str())
        {
            return Ok(Some(digest.to_owned()));
        }
        let arch = match std::env::consts::ARCH {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            other => other,
        };
        if let Some(manifests) = value.get("manifests").and_then(|m| m.as_array()) {
            for entry in manifests {
                let matches_os = entry["platform"]["os"].as_str() == Some("linux");
                let matches_arch = entry["platform"]["architecture"].as_str() == Some(arch);
                if matches_os
                    && matches_arch
                    && let Some(digest) = entry["digest"].as_str()
                {
                    return Ok(Some(digest.to_owned()));
                }
            }
        }
        Ok(None)
    }

    pub fn pull(&self, reference: &str) -> AppResult<()> {
        let out = self.podman(
            &["pull", "--quiet", "--", reference],
            Duration::from_secs(600),
        )?;
        if !out.success {
            return Err(host::error_with_stderr(
                crate::Outcome::Failed,
                &format!("Podman failed to pull {reference}"),
                &out.stderr,
            ));
        }
        Ok(())
    }

    pub fn tag(&self, source: &str, target: &str) -> AppResult<()> {
        let out = self.podman(
            &["image", "tag", "--", source, target],
            Duration::from_secs(30),
        )?;
        if !out.success {
            return Err(host::error_with_stderr(
                crate::Outcome::Failed,
                &format!("Podman failed to tag {source} as {target}"),
                &out.stderr,
            ));
        }
        Ok(())
    }

    pub fn untag(&self, target: &str) -> AppResult<()> {
        let _ = self.podman(&["image", "rm", "--", target], Duration::from_secs(30))?;
        Ok(())
    }

    pub fn prune_dangling(&self) -> AppResult<bool> {
        let out = self.podman(&["image", "prune", "--force"], Duration::from_secs(120))?;
        Ok(out.success)
    }

    pub fn auto_update(&self, dry_run: bool) -> AppResult<Vec<AutoUpdateEntry>> {
        let mut args = vec!["auto-update", "--format", "json"];
        if dry_run {
            args.push("--dry-run");
        }
        let out = self.podman(&args, Duration::from_secs(1800))?;
        if !out.success {
            return Err(host::error_with_stderr(
                crate::Outcome::Failed,
                &format!("podman auto-update failed for {}", self.scope.label()),
                &out.stderr,
            ));
        }
        parse_auto_update_output(&out.stdout)
    }
}

pub fn valid_image_id(value: &str) -> bool {
    let hex = value.strip_prefix("sha256:").unwrap_or(value);
    hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Clone, Debug)]
pub struct ContainerInfo {
    pub image_id: String,
    pub image_name: String,
    pub running: bool,
    pub health_status: Option<String>,
}

impl ContainerInfo {
    pub fn healthy_or_running(&self) -> bool {
        if !self.running {
            return false;
        }
        matches!(
            self.health_status.as_deref(),
            None | Some("") | Some("none") | Some("healthy")
        )
    }
}

#[derive(Deserialize)]
struct RawContainer {
    #[serde(rename = "Image", default)]
    image_id: String,
    #[serde(rename = "ImageName", default)]
    image_name: String,
    #[serde(rename = "State", default)]
    state: RawState,
    #[serde(rename = "Config", default)]
    config: RawConfig,
}

#[derive(Default, Deserialize)]
struct RawConfig {
    #[serde(rename = "Image", default)]
    image: String,
}

#[derive(Default, Deserialize)]
struct RawState {
    #[serde(rename = "Running", default)]
    running: bool,
    #[serde(rename = "Health", default)]
    health: Option<RawHealth>,
}

#[derive(Default, Deserialize)]
struct RawHealth {
    #[serde(rename = "Status", default)]
    status: String,
}

impl From<RawContainer> for ContainerInfo {
    fn from(raw: RawContainer) -> Self {
        let image_name = if !raw.image_name.is_empty() {
            raw.image_name
        } else {
            raw.config.image
        };
        let health_status = raw
            .state
            .health
            .map(|h| h.status.to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        Self {
            image_id: raw.image_id,
            image_name,
            running: raw.state.running,
            health_status,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct AutoUpdateEntry {
    #[serde(rename = "Unit", default)]
    pub unit: String,
    #[serde(rename = "ContainerName", default)]
    pub container_name: String,
    #[serde(rename = "Image", default)]
    pub image: String,
    #[serde(rename = "Updated", default)]
    pub updated: String,
}

pub fn parse_auto_update_output(stdout: &str) -> AppResult<Vec<AutoUpdateEntry>> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Ok(Vec::new());
    }
    serde_json::from_str(trimmed)
        .map_err(|_| Error::failed("Unexpected JSON output from podman auto-update"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_rootless_execution_as_uid_zero() {
        let err = Runner::for_scope(&Scope::Rootless("root".into()))
            .err()
            .expect("rootless scope must reject uid 0");
        assert!(err.message.contains("UID 0"));
    }

    #[test]
    fn parses_podman_auto_update_json_output() {
        let sample = r#"[
  {
    "Unit": "caddy.service",
    "ContainerName": "caddy",
    "Image": "docker.io/library/caddy:2-alpine",
    "Policy": "registry",
    "Updated": "true"
  },
  {
    "Unit": "app.service",
    "ContainerName": "app",
    "Image": "ghcr.io/example/app:latest",
    "Policy": "registry",
    "Updated": "rolled back"
  }
]"#;
        let entries = parse_auto_update_output(sample).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].unit, "caddy.service");
        assert_eq!(entries[0].updated, "true");
        assert_eq!(entries[1].updated, "rolled back");
        assert!(parse_auto_update_output("").unwrap().is_empty());
        assert!(parse_auto_update_output("null\n").unwrap().is_empty());
    }

    #[test]
    fn validates_podman_image_ids() {
        let hex = "a".repeat(64);
        assert!(valid_image_id(&hex));
        assert!(valid_image_id(&format!("sha256:{hex}")));
        assert!(!valid_image_id("short"));
    }
}
