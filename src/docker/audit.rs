//! Static inspection only. Never include environment values or parser diagnostics.
use super::*;
use serde_yaml::Value;
use std::os::unix::fs::MetadataExt;

#[derive(Debug, Serialize, JsonSchema, Ord, PartialOrd, Eq, PartialEq)]
pub(crate) struct Finding {
    pub service: String,
    pub risk: &'static str,
    pub message: &'static str,
}
impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} · {} · {}", self.risk, self.service, self.message)
    }
}

fn sensitive_host_mount(src: &str) -> bool {
    if src.is_empty() {
        return false;
    }
    let normalized = src.trim_end_matches('/');
    if src == "/" || normalized.is_empty() {
        return true;
    }
    if normalized.ends_with("/docker.sock") || normalized == "docker.sock" {
        return true;
    }
    [
        "/etc",
        "/proc",
        "/sys",
        "/dev",
        "/run",
        "/var/run",
        "/var/lib/docker",
    ]
    .iter()
    .any(|prefix| {
        normalized == *prefix
            || normalized
                .strip_prefix(*prefix)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn is_root_or_default_user(value: &Value) -> bool {
    if value.is_null() {
        return true;
    }
    if value.as_u64() == Some(0) {
        return true;
    }
    if let Some(s) = value.as_str() {
        let uid = s.split(':').next().unwrap_or(s).trim();
        return uid.is_empty() || uid == "root" || uid == "0";
    }
    false
}

pub(super) fn summary(
    files: &[PathBuf],
    workdir: Option<&Path>,
    env_file: Option<&Path>,
) -> Vec<Finding> {
    let mut result = BTreeSet::new();
    let mut env_paths = BTreeSet::new();
    if let Some(dir) = workdir {
        env_paths.insert(dir.join(".env"));
    }
    if let Some(env) = env_file {
        env_paths.insert(env.to_path_buf());
    }
    for env in env_paths {
        if input::exists(&env).unwrap_or(true)
            && input::trusted(&env, false)
                .ok()
                .is_none_or(|m| m.mode & 0o077 != 0)
        {
            result.insert(Finding {
                service: "project".into(),
                risk: "review",
                message: "Restrict .env to root with mode 0600",
            });
        }
    }
    for file in files {
        let mut add = |service: &str, risk, message| {
            result.insert(Finding {
                service: service.into(),
                risk,
                message,
            });
        };
        if input::trusted(file, false).is_err() {
            add(
                "project",
                "high",
                "Untrusted input or parent directory. Review ownership, links and write access",
            );
            if input::safe_regular(file).is_err() {
                continue;
            }
        }
        if fs::symlink_metadata(file).is_ok_and(|m| m.mode() & 0o007 != 0) {
            add(
                "project",
                "review",
                "Compose input accessible to other users",
            );
        }
        let Some(mut doc) = input::read(file)
            .ok()
            .and_then(|s| serde_yaml::from_str::<Value>(&s).ok())
        else {
            add("project", "high", "Cannot safely parse the Compose input");
            continue;
        };
        if doc.apply_merge().is_err() || doc.get("include").is_some() {
            add("project", "high", "Unsupported merge or include");
            continue;
        }
        let Some(services) = doc["services"].as_mapping() else {
            continue;
        };
        for (name, v) in services {
            let Some(s) = name.as_str().filter(|s| input::service_name(s)) else {
                continue;
            };
            if v["privileged"].as_bool() == Some(true) {
                add(s, "high", "Privileged container")
            }
            if ["pid", "ipc", "network_mode", "uts"]
                .iter()
                .any(|k| v[*k] == "host")
            {
                add(s, "high", "Shares a host namespace")
            }
            if ["devices", "cap_add"].iter().any(|k| v.get(*k).is_some()) {
                add(s, "high", "Extra devices or capabilities")
            }
            if ["build", "extends", "provider", "post_start", "pre_stop"]
                .iter()
                .any(|k| v.get(*k).is_some())
            {
                add(
                    s,
                    "high",
                    "Custom build, provider, extension or lifecycle hook",
                )
            }
            if let Some(volumes) = v["volumes"].as_sequence() {
                for volume in volumes {
                    let src = volume
                        .as_str()
                        .and_then(|s| s.split(':').next())
                        .or_else(|| volume["source"].as_str())
                        .unwrap_or("");
                    if sensitive_host_mount(src) {
                        add(s, "high", "Docker socket or sensitive host mount")
                    }
                }
            }
            if v.get("image").is_none() {
                continue;
            }
            if is_root_or_default_user(&v["user"]) {
                add(s, "review", "Root or image-default user")
            }
            if v.get("ports").is_some() {
                add(s, "review", "Review published ports and host addresses")
            }
            if v.get("environment").is_some() {
                add(s, "review", "Check inline environment for credentials")
            }
            if v["read_only"] != true {
                add(s, "review", "Writable container filesystem")
            }
            if v.get("healthcheck").is_none() {
                add(s, "review", "No explicit Compose health check")
            }
            if v.get("restart").is_none() {
                add(s, "review", "No restart policy")
            }
            if v.get("mem_limit").is_none() && v["deploy"].get("resources").is_none() {
                add(s, "review", "No explicit resource limits")
            }
            if v["image"].as_str().is_some_and(|i| !i.contains('@')) {
                add(s, "review", "Mutable image reference")
            }
        }
    }
    result.into_iter().collect()
}

pub(super) fn show(ctx: &Context, id: &str) -> AppResult<Report> {
    crate::require_root()?;
    let row = inspect(ctx, id)?.stack;
    if row.files.is_empty() {
        return Err(Error::blocked("No local Compose files to audit"));
    }
    let mut report = Report::new(
        Outcome::Unchanged,
        format!(
            "{id} · {} static findings across source files",
            row.audit.len()
        ),
    )
    .detail(serde_json::json!({"audit":row.audit}));
    report.warnings = row.audit.iter().map(ToString::to_string).collect();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_sensitive_host_mount_prefixes_and_root_uid_gid_strings() {
        assert!(sensitive_host_mount("/etc/shadow"));
        assert!(sensitive_host_mount("/var/run/docker.sock"));
        assert!(sensitive_host_mount("/dev/sda"));
        assert!(sensitive_host_mount("/"));
        assert!(!sensitive_host_mount("/etcetera/app"));
        assert!(!sensitive_host_mount("/srv/app/data"));

        assert!(is_root_or_default_user(&Value::Null));
        assert!(is_root_or_default_user(&Value::String("0:0".into())));
        assert!(is_root_or_default_user(&Value::String("root:root".into())));
        assert!(is_root_or_default_user(&Value::String("0:1000".into())));
        assert!(!is_root_or_default_user(&Value::String("1000:1000".into())));
        assert!(!is_root_or_default_user(&Value::String("app:app".into())));
    }

    #[test]
    fn audits_user_owned_regular_compose_files_for_service_risks() {
        let dir = tempfile::tempdir().unwrap();
        let compose = dir.path().canonicalize().unwrap().join("compose.yaml");
        fs::write(
            &compose,
            "services:\n  web:\n    image: nginx:latest\n    privileged: true\n    user: '0:0'\n    volumes:\n      - /etc/shadow:/host-shadow:ro\n",
        )
        .unwrap();
        let findings = summary(&[compose], Some(dir.path()), None);
        assert!(
            findings
                .iter()
                .any(|f| f.service == "web" && f.message == "Privileged container")
        );
        assert!(
            findings
                .iter()
                .any(|f| f.service == "web" && f.message == "Docker socket or sensitive host mount")
        );
    }
}
