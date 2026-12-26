use super::*;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
pub(super) const OVERRIDE: &str = "compose.foreman.yaml";
pub(super) const RULES: [(&str, &str); 3] = [
    ("no-new-privileges", "Prevent privilege escalation"),
    (
        "drop-all",
        "Drop all Linux capabilities (can break startup)",
    ),
    (
        "read-only",
        "Make the root filesystem read-only (requires writable mounts for state)",
    ),
];

#[derive(Default)]
pub(super) struct Bundle {
    data: BTreeMap<PathBuf, (Vec<u8>, u32)>,
    fingerprint: String,
}
impl Bundle {
    pub fn hash(&self) -> &str {
        &self.fingerprint
    }
    pub fn describe(&self, dest: &Path, live: &[Container]) -> Vec<String> {
        let mut lines = vec![format!("Destination · {}", dest.display())];
        for name in self.data.keys() {
            lines.push(format!("Copy · {}", name.display()))
        }
        for c in live {
            for m in c.mounts() {
                let source = if m.kind == "volume" {
                    &m.name
                } else {
                    &m.source
                };
                lines.push(format!(
                    "{} · {} {} → {} ({})",
                    c.service().unwrap_or_default(),
                    m.kind,
                    source,
                    m.destination,
                    if m.writable { "rw" } else { "ro" }
                ))
            }
        }
        lines
    }
    pub fn write(&self, dir: &Path, overlay: Option<&[u8]>) -> AppResult<()> {
        for (name, (data, mode)) in &self.data {
            let path = dir.join(name);
            ensure_dir(path.parent().unwrap(), 0o750)?;
            store::atomic_write(&path, data, *mode)?;
        }
        if let Some(overlay) = overlay {
            store::atomic_write(&dir.join(OVERRIDE), overlay, 0o640)?
        }
        Ok(())
    }
}
pub(super) fn relative<'a>(e: &Enrollment, file: &'a Path) -> AppResult<&'a Path> {
    file.strip_prefix(&e.workdir).ok().filter(|p|!p.as_os_str().is_empty())
        .ok_or_else(|| Error::blocked(
            "Keep deployment inputs inside the project directory. External files require manual review"
        ))
}
pub(super) fn ensure_dir(path: &Path, mode: u32) -> AppResult<()> {
    if !input::exists(path)? {
        let parent = path
            .parent()
            .ok_or_else(|| Error::blocked("Missing storage root"))?;
        ensure_dir(parent, mode)?;
        fs::DirBuilder::new().mode(mode).create(path)?;
        if crate::is_root() {
            std::os::unix::fs::chown(path, Some(0), Some(0))?;
        }
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
        fs::File::open(parent)?.sync_all()?;
    }
    input::trusted(path, true)?;
    Ok(())
}
pub(super) fn check_destination(e: &Enrollment, dest: &Path) -> AppResult<()> {
    if dest.starts_with(&e.workdir) || e.workdir.starts_with(dest) || input::exists(dest)? {
        return Err(Error::blocked(
            "Choose a new managed destination outside the source directory. Existing paths are never replaced",
        ));
    }
    for path in dest.ancestors().skip(1) {
        if input::exists(path)? {
            input::trusted(path, true)?;
            break;
        }
    }
    Ok(())
}

pub(super) fn collect(e: &Enrollment) -> AppResult<Bundle> {
    let mut bundle = Bundle::default();
    let mut hash = Sha256::new();
    let mut remaining = 16 * 1024 * 1024u64;
    let mut paths = BTreeSet::new();
    for item in input::audit(e)? {
        paths.insert(item.path);
    }
    for path in paths {
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            continue;
        }
        let name = relative(e, &path)?;
        if !e.policy.managed && name.starts_with(OVERRIDE) {
            return Err(Error::blocked(
                "The generated override filename is reserved",
            ));
        }
        let mode = if e.files.contains(&path) && e.env_file.as_ref() != Some(&path) {
            0o640
        } else {
            0o600
        };
        if e.policy.managed {
            for parent in path
                .ancestors()
                .skip(1)
                .take_while(|p| p.starts_with(&e.workdir))
            {
                let m = fs::metadata(parent)?;
                if m.mode() & 0o7777 != 0o750 || m.gid() != 0 {
                    return Err(Error::blocked("Managed directory permissions changed"));
                }
            }
            if meta.mode() & 0o7777 != mode || meta.gid() != 0 || meta.nlink() != 1 {
                return Err(Error::blocked("Managed file permissions or links changed"));
            }
        }
        let mut data = vec![];
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        if !file.metadata()?.is_file() {
            return Err(Error::blocked(
                "Only regular deployment files can be copied",
            ));
        }
        file.take(remaining + 1).read_to_end(&mut data)?;
        remaining = remaining
            .checked_sub(data.len() as u64)
            .ok_or_else(|| Error::blocked("Deployment inputs exceed 16 MiB"))?;
        hash.update(serde_json::to_vec(&(
            name,
            meta.uid(),
            meta.gid(),
            meta.mode(),
            data.len(),
        ))?);
        hash.update(&data);
        bundle.data.insert(name.to_owned(), (data, mode));
    }
    bundle.fingerprint = format!("{:x}", hash.finalize());
    Ok(bundle)
}

pub(in crate::docker) fn verify_integrity(e: &Enrollment) -> AppResult<()> {
    if e.policy.integrity.as_deref() != Some(collect(e)?.hash()) {
        return Err(Error::blocked(
            "Managed inputs changed. Review the files and permissions before further updates",
        ));
    }
    Ok(())
}

pub(super) fn model(engine: &Engine, e: &Enrollment) -> AppResult<Value> {
    input::audit(e)?;
    let doc: Value = engine.json(
        &e.compose_args(["config", "--format", "json"]),
        60,
        "Cannot validate the Compose deployment",
    )?;
    if doc["name"] != e.project || !doc["services"].is_object() {
        return Err(Error::blocked("Compose project identity changed"));
    }
    Ok(doc)
}

pub(super) fn check_live(
    engine: &Engine,
    e: &Enrollment,
    live: &[Container],
    model: &Value,
) -> AppResult<()> {
    update::check_drift(engine, e, live)?;
    let services = model["services"]
        .as_object()
        .ok_or_else(|| Error::blocked("No services"))?;
    let counts = health::inventory(live);
    if services.keys().collect::<BTreeSet<_>>() != counts.keys().collect() {
        return Err(Error::blocked(
            "Running services differ from Compose. Review profiles and inactive services",
        ));
    }
    for (name, svc) in services {
        if [
            "build",
            "develop",
            "provider",
            "post_start",
            "pre_stop",
            "volumes_from",
        ]
        .iter()
        .any(|k| svc.get(k).is_some())
            || svc["pull_policy"] == "always"
        {
            return Err(Error::blocked(
                "Builds, forced pulls, lifecycle hooks, inherited volumes and external providers require manual migration",
            ));
        }
        let reference = svc["image"]
            .as_str()
            .filter(|s| engine::image_ref(s))
            .ok_or_else(|| Error::blocked("Missing or invalid image reference"))?;
        let image = engine.image(reference)?;
        for c in live.iter().filter(|c| c.service() == Some(name)) {
            if c.image_id != image.id {
                return Err(Error::blocked(
                    "The local image tag differs from the running image",
                ));
            }
            for m in c.mounts() {
                if m.kind == "volume"
                    && model["volumes"]
                        .as_object()
                        .is_none_or(|v| !v.values().any(|vol| vol["name"] == m.name))
                {
                    return Err(Error::blocked(
                        "Anonymous volumes need explicit names before safe recreation",
                    ));
                }
            }
        }
    }
    Ok(())
}

// Only persist reviewed flags and volume references, never a resolved environment.
pub(super) fn overlay(r: &Review) -> AppResult<Vec<u8>> {
    let mut out = json!({"services":{}});
    for (name, svc) in r.model["services"].as_object().unwrap() {
        if let Some(volumes) = svc["volumes"].as_array() {
            let mut binds = vec![];
            for volume in volumes.iter().filter(|v| v["type"] == "bind") {
                let src = volume["source"]
                    .as_str()
                    .filter(|s| s.starts_with('/') && !s.contains('$'))
                    .ok_or_else(|| Error::blocked("Unsupported dynamic bind mount"))?;
                if !input::exists(Path::new(src))?
                    || r.destination.starts_with(src)
                    || Path::new(src).starts_with(&r.destination)
                {
                    return Err(Error::blocked(
                        "Missing bind source or bind overlaps managed storage",
                    ));
                }
                binds.push(volume);
            }
            if !binds.is_empty() {
                out["services"][name]["volumes"] = json!(binds)
            }
        }
    }
    for option in &r.choices.hardening {
        let (name, rule) = option
            .split_once('=')
            .ok_or_else(|| Error::invalid("Use SERVICE=RULE"))?;
        let svc = r.model["services"]
            .get(name)
            .ok_or_else(|| Error::invalid("Unknown hardening service"))?;
        let patch = &mut out["services"][name];
        match rule {
            "no-new-privileges" => patch["security_opt"] = json!(["no-new-privileges:true"]),
            "drop-all" if svc.get("cap_add").is_none() && svc["privileged"] != true => {
                patch["cap_drop"] = json!(["ALL"])
            }
            "drop-all" => {
                return Err(Error::blocked(
                    "Review privileged mode or explicit cap_add before dropping capabilities",
                ));
            }
            "read-only" => patch["read_only"] = json!(true),
            _ => return Err(Error::invalid("Unknown hardening rule")),
        }
    }
    serde_yaml::to_string(&out)
        .map(String::into_bytes)
        .map_err(|_| Error::failed("Cannot encode hardening override"))
}

pub(super) fn validate_copy(r: &Review, e: &Enrollment, engine: &Engine) -> AppResult<()> {
    let mut before = r.model.clone();
    let after = model(engine, e)?;
    for key in ["secrets", "configs"] {
        if let Some(resources) = before.get_mut(key).and_then(Value::as_object_mut) {
            for item in resources.values_mut() {
                if let Some(path) = item["file"].as_str() {
                    let name = relative(&r.source, Path::new(path))?;
                    item["file"] = json!(e.workdir.join(name));
                }
            }
        }
    }
    for choice in &r.choices.hardening {
        let (name, rule) = choice.split_once('=').unwrap();
        let svc = &mut before["services"][name];
        if rule == "read-only" {
            svc["read_only"] = json!(true);
            continue;
        }
        let (key, flag) = if rule == "drop-all" {
            ("cap_drop", "ALL")
        } else {
            ("security_opt", "no-new-privileges:true")
        };
        let mut values = svc[key].as_array().cloned().unwrap_or_default();
        if !values.iter().any(|v| v == flag) {
            values.push(json!(flag))
        }
        svc[key] = Value::Array(values);
    }
    if before != after {
        return Err(Error::blocked(
            "Rendered deployment changed beyond the approved edits. Original stack left in place",
        ));
    }
    Ok(())
}
