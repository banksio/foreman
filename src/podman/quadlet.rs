use crate::{AppResult, Error, host};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const ROOTFUL_DIR: &str = "/etc/containers/systemd";

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Scope {
    Rootful,
    Rootless(String),
}

impl Scope {
    pub fn label(&self) -> &str {
        match self {
            Self::Rootful => "root",
            Self::Rootless(user) => user,
        }
    }

    pub fn dir(&self) -> Option<PathBuf> {
        match self {
            Self::Rootful => Some(PathBuf::from(ROOTFUL_DIR)),
            Self::Rootless(user) => {
                host::lookup_user(user).map(|info| info.home.join(".config/containers/systemd"))
            }
        }
    }

    pub fn is_rootless(&self) -> bool {
        matches!(self, Self::Rootless(_))
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct UnitId {
    pub scope: Scope,
    pub name: String,
}

impl UnitId {
    pub fn parse(raw: &str) -> AppResult<Self> {
        let Some((scope_raw, name)) = raw.split_once('/') else {
            return Err(Error::invalid(
                "Invalid Podman unit ID. Use root/<name> or <user>/<name>",
            ));
        };
        if !valid_unit_stem(name) {
            return Err(Error::invalid("Invalid Podman Quadlet name"));
        }
        let scope = if scope_raw == "root" {
            Scope::Rootful
        } else if host::valid_username(scope_raw) {
            Scope::Rootless(scope_raw.to_owned())
        } else {
            return Err(Error::invalid("Invalid Podman unit scope"));
        };
        Ok(Self {
            scope,
            name: name.to_owned(),
        })
    }

    pub fn display(&self) -> String {
        format!("{}/{}", self.scope.label(), self.name)
    }

    pub fn service_unit(&self) -> String {
        format!("{}.service", self.name)
    }
}

pub fn valid_unit_stem(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('-')
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-@".contains(&b))
}

pub fn valid_unit_id(id: &str) -> bool {
    UnitId::parse(id).is_ok()
}

pub fn is_local_image(reference: &str) -> bool {
    reference
        .split_once('/')
        .is_some_and(|(registry, _)| registry.eq_ignore_ascii_case("localhost"))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Quadlet {
    pub id: UnitId,
    pub path: PathBuf,
    pub service_unit: String,
    pub container_name: String,
    pub image: Option<String>,
    pub auto_update: Option<String>,
    pub has_health_cmd: bool,
    pub config_hash: String,
}

impl Quadlet {
    pub fn is_local(&self) -> bool {
        self.image.as_deref().is_some_and(is_local_image)
    }
}

pub fn parse_container_file(id: UnitId, path: PathBuf, contents: &str) -> Quadlet {
    let mut section = String::new();
    let mut container_name = None;
    let mut image = None;
    let mut auto_update = None;
    let mut has_health_cmd = false;

    let mut logical_lines = Vec::new();
    let mut current = String::new();
    for raw in contents.lines() {
        let trimmed_end = raw.trim_end_matches('\r');
        if let Some(prefix) = trimmed_end.strip_suffix('\\') {
            current.push_str(prefix);
            current.push(' ');
        } else {
            current.push_str(trimmed_end);
            logical_lines.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        logical_lines.push(current);
    }

    for line in logical_lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('[')
            && let Some(header) = rest.strip_suffix(']')
        {
            section = header.trim().to_owned();
            continue;
        }
        if section != "Container" {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "Image" if !value.is_empty() => image = Some(value.to_owned()),
            "ContainerName" if !value.is_empty() => container_name = Some(value.to_owned()),
            "AutoUpdate" if !value.is_empty() => auto_update = Some(value.to_owned()),
            "HealthCmd" if !value.is_empty() => has_health_cmd = true,
            _ => {}
        }
    }

    let hash = format!("{:x}", Sha256::digest(contents.as_bytes()));
    let service_unit = id.service_unit();
    let container_name = container_name.unwrap_or_else(|| format!("systemd-{}", id.name));
    Quadlet {
        id,
        path,
        service_unit,
        container_name,
        image,
        auto_update,
        has_health_cmd,
        config_hash: hash,
    }
}

pub fn discover_in_dir(scope: &Scope, dir: &Path) -> Vec<Quadlet> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut quadlets = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("container") {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !valid_unit_stem(stem) {
            continue;
        }
        let Ok(contents) = fs::read_to_string(&path) else {
            continue;
        };
        let id = UnitId {
            scope: scope.clone(),
            name: stem.to_owned(),
        };
        quadlets.push(parse_container_file(id, path, &contents));
    }
    quadlets.sort_by(|left, right| left.id.cmp(&right.id));
    quadlets
}

pub fn read_unit(id: &UnitId) -> AppResult<Option<Quadlet>> {
    let Some(dir) = id.scope.dir() else {
        return Ok(None);
    };
    let path = dir.join(format!("{}.container", id.name));
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() => {
            return Err(Error::blocked(format!(
                "Quadlet file {} must be a regular file",
                path.display()
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let contents = fs::read_to_string(&path)?;
    Ok(Some(parse_container_file(id.clone(), path, &contents)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quadlet_container_unit_and_detects_local_images() {
        let unit = "\
[Unit]
Description=Caddy reverse proxy

[Container]
Image=docker.io/library/caddy:2-alpine
ContainerName=caddy
AutoUpdate=registry
HealthCmd=curl -f http://localhost:2019/metrics

[Install]
WantedBy=default.target
";
        let id = UnitId::parse("chromebook/caddy").unwrap();
        let parsed = parse_container_file(id, PathBuf::from("/tmp/caddy.container"), unit);
        assert_eq!(parsed.id.display(), "chromebook/caddy");
        assert_eq!(parsed.service_unit, "caddy.service");
        assert_eq!(parsed.container_name, "caddy");
        assert_eq!(
            parsed.image.as_deref(),
            Some("docker.io/library/caddy:2-alpine")
        );
        assert_eq!(parsed.auto_update.as_deref(), Some("registry"));
        assert!(parsed.has_health_cmd);
        assert!(!parsed.is_local());

        let local = "\
[Container]
Image=localhost/custom-homeassistant:latest
";
        let local_id = UnitId::parse("root/homeassistant").unwrap();
        let local_parsed = parse_container_file(
            local_id,
            PathBuf::from("/etc/containers/systemd/homeassistant.container"),
            local,
        );
        assert_eq!(local_parsed.container_name, "systemd-homeassistant");
        assert!(local_parsed.is_local());
        assert!(is_local_image("LOCALHOST/app:1"));
        assert!(!is_local_image("ghcr.io/localhost/app:1"));
    }

    #[test]
    fn validates_unit_ids_and_discovers_container_files() {
        assert!(valid_unit_id("root/caddy"));
        assert!(valid_unit_id("chromebook/home-assistant"));
        assert!(!valid_unit_id("caddy"));
        assert!(!valid_unit_id("root/../escape"));
        assert!(!valid_unit_id("BadUser/caddy"));

        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("caddy.container"),
            "[Container]\nImage=localhost/caddy:dev\n",
        )
        .unwrap();
        fs::write(dir.path().join("ignored.network"), "[Network]\n").unwrap();
        let found = discover_in_dir(&Scope::Rootless("chromebook".into()), dir.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id.display(), "chromebook/caddy");
    }
}
