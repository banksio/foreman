//! Comment-preserving `toml_edit` patcher for `/etc/foreman/config.toml`.

use crate::config::NeedrestartMode;
use crate::model::RebootMode;
use crate::{AppResult, Config, Error, Paths, store};
use std::path::{Path, PathBuf};
use toml_edit::{Array, DocumentMut, Item, Table, Value, value};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ConfigPatch {
    pub reboot_mode: Option<RebootMode>,
    pub reboot_window: Option<String>,
    pub watch_services: Option<Vec<String>>,
    pub needrestart_mode: Option<NeedrestartMode>,
    pub luks_require_paths: Option<Vec<String>>,
    pub luks_allow_unattended_reboot: Option<bool>,
    pub power_allow_on_battery: Option<bool>,
    pub power_min_battery_percent: Option<u8>,
    pub compose_prune_dangling: Option<bool>,
    pub webhook_url_file: Option<Option<PathBuf>>,
    pub heartbeat_url_file: Option<Option<PathBuf>>,
    pub heartbeat_schedule: Option<Option<String>>,
    pub stale_reboot_days: Option<u32>,
}

pub(crate) struct PreparedConfig {
    pub path: PathBuf,
    pub updated_toml: Option<String>,
    pub touched_tables: Vec<&'static str>,
    pub override_warnings: Vec<String>,
}

impl ConfigPatch {
    pub fn touched_tables(&self) -> Vec<&'static str> {
        let mut tables = Vec::new();
        if self.reboot_mode.is_some()
            || self.reboot_window.is_some()
            || self.watch_services.is_some()
        {
            tables.push("reboot");
        }
        if self.needrestart_mode.is_some() {
            tables.push("apt");
        }
        if self.luks_require_paths.is_some() || self.luks_allow_unattended_reboot.is_some() {
            tables.push("luks");
        }
        if self.power_allow_on_battery.is_some() || self.power_min_battery_percent.is_some() {
            tables.push("power");
        }
        if self.compose_prune_dangling.is_some() {
            tables.push("compose");
        }
        if self.webhook_url_file.is_some()
            || self.heartbeat_url_file.is_some()
            || self.heartbeat_schedule.is_some()
            || self.stale_reboot_days.is_some()
        {
            tables.push("notifications");
        }
        tables
    }
}

fn ensure_table<'a>(doc: &'a mut DocumentMut, section: &str) -> AppResult<&'a mut Table> {
    if !doc.contains_key(section) {
        let mut table = Table::new();
        if !doc.as_table().is_empty() {
            table.decor_mut().set_prefix("\n");
        }
        doc.insert(section, Item::Table(table));
    }
    doc.get_mut(section)
        .and_then(Item::as_table_mut)
        .ok_or_else(|| {
            Error::invalid(format!(
                "Expected [{section}] in config.toml to be a TOML table"
            ))
        })
}

fn set_item(table: &mut Table, key: &str, new_val: Value) {
    if let Some(existing) = table.get_mut(key).and_then(Item::as_value_mut) {
        let decor = existing.decor().clone();
        *existing = new_val;
        *existing.decor_mut() = decor;
    } else {
        table.insert(key, value(new_val));
    }
}

fn string_array(items: &[String]) -> Value {
    let mut arr = Array::new();
    for entry in items {
        arr.push(entry.as_str());
    }
    Value::Array(arr)
}

fn path_to_str(path: &Path) -> AppResult<&str> {
    path.to_str()
        .ok_or_else(|| Error::invalid(format!("Path is not valid UTF-8: {}", path.display())))
}

pub(crate) fn apply_to_document(existing: Option<&str>, patch: &ConfigPatch) -> AppResult<String> {
    let mut doc: DocumentMut = existing
        .unwrap_or("")
        .parse()
        .map_err(|_| Error::invalid("Existing config.toml is not valid TOML"))?;

    if patch.reboot_mode.is_some()
        || patch.reboot_window.is_some()
        || patch.watch_services.is_some()
    {
        let table = ensure_table(&mut doc, "reboot")?;
        if let Some(mode) = patch.reboot_mode {
            let text = match mode {
                RebootMode::Auto => "auto",
                RebootMode::Never => "never",
            };
            set_item(table, "mode", Value::from(text));
        }
        if let Some(window) = &patch.reboot_window {
            set_item(table, "window", Value::from(window.as_str()));
        }
        if let Some(services) = &patch.watch_services {
            set_item(table, "watch_services", string_array(services));
        }
    }

    if let Some(mode) = patch.needrestart_mode {
        let table = ensure_table(&mut doc, "apt")?;
        let text = match mode {
            NeedrestartMode::Auto => "auto",
            NeedrestartMode::List => "list",
            NeedrestartMode::Host => "host",
        };
        set_item(table, "needrestart_mode", Value::from(text));
    }

    if patch.luks_require_paths.is_some() || patch.luks_allow_unattended_reboot.is_some() {
        let table = ensure_table(&mut doc, "luks")?;
        if let Some(paths) = &patch.luks_require_paths {
            set_item(table, "require_paths", string_array(paths));
        }
        if let Some(allow) = patch.luks_allow_unattended_reboot {
            set_item(table, "allow_unattended_reboot", Value::from(allow));
        }
    }

    if patch.power_allow_on_battery.is_some() || patch.power_min_battery_percent.is_some() {
        let table = ensure_table(&mut doc, "power")?;
        if let Some(allow) = patch.power_allow_on_battery {
            set_item(table, "allow_on_battery", Value::from(allow));
        }
        if let Some(min_pct) = patch.power_min_battery_percent {
            set_item(
                table,
                "min_battery_percent",
                Value::from(i64::from(min_pct)),
            );
        }
    }

    if let Some(prune) = patch.compose_prune_dangling {
        let table = ensure_table(&mut doc, "compose")?;
        set_item(table, "prune_dangling", Value::from(prune));
    }

    if patch.webhook_url_file.is_some()
        || patch.heartbeat_url_file.is_some()
        || patch.heartbeat_schedule.is_some()
        || patch.stale_reboot_days.is_some()
    {
        let table = ensure_table(&mut doc, "notifications")?;
        if let Some(webhook) = &patch.webhook_url_file {
            match webhook {
                Some(path) => set_item(table, "webhook_url_file", Value::from(path_to_str(path)?)),
                None => {
                    table.remove("webhook_url_file");
                }
            }
        }
        if let Some(heartbeat) = &patch.heartbeat_url_file {
            match heartbeat {
                Some(path) => {
                    set_item(table, "heartbeat_url_file", Value::from(path_to_str(path)?));
                }
                None => {
                    table.remove("heartbeat_url_file");
                }
            }
        }
        if let Some(schedule) = &patch.heartbeat_schedule {
            match schedule {
                Some(name) => set_item(table, "heartbeat_schedule", Value::from(name.as_str())),
                None => {
                    table.remove("heartbeat_schedule");
                }
            }
        }
        if let Some(days) = patch.stale_reboot_days {
            set_item(table, "stale_reboot_days", Value::from(i64::from(days)));
        }
    }

    let mut rendered = doc.to_string();
    if !rendered.is_empty() && !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    Ok(rendered)
}

pub(crate) fn prepare(paths: &Paths, patch: &ConfigPatch) -> AppResult<PreparedConfig> {
    let path = paths.config_dir.join("config.toml");
    let touched_tables = patch.touched_tables();
    if touched_tables.is_empty() {
        return Ok(PreparedConfig {
            path,
            updated_toml: None,
            touched_tables,
            override_warnings: vec![],
        });
    }

    if crate::is_root() && std::fs::symlink_metadata(&path).is_ok() {
        store::trusted_file(&path)?;
    }
    let existing = store::read(&path)?;
    let rendered = apply_to_document(existing.as_deref(), patch)?;

    // Validate config.toml standalone first so a drop-in cannot mask an invalid base value,
    // then validate the merged config with conf.d and modules.toml.
    let standalone: Config = toml::from_str(&rendered)
        .map_err(|err| Error::invalid(format!("Generated config.toml is invalid: {err}")))?;
    standalone.validate()?;

    let stage = tempfile::tempdir()?;
    let staged_paths = Paths {
        config_dir: stage.path().to_path_buf(),
        state_dir: paths.state_dir.clone(),
        lock: paths.lock.clone(),
        units: paths.units.clone(),
    };
    std::fs::write(staged_paths.config_dir.join("config.toml"), &rendered)?;
    copy_optional_toml_dir(
        &paths.config_dir.join("conf.d"),
        &staged_paths.config_dir.join("conf.d"),
    )?;
    let modules_src = paths.config_dir.join("modules.toml");
    if let Some(modules_text) = store::read(&modules_src)? {
        std::fs::write(staged_paths.config_dir.join("modules.toml"), modules_text)?;
    }
    let validated = Config::load(&staged_paths)?;
    validated.validate()?;

    let drop_ins = Config::drop_in_overrides(paths)?;
    let mut override_warnings = Vec::new();
    for &section in &touched_tables {
        if let Some(files) = drop_ins.get(section) {
            let names = files
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            override_warnings.push(format!(
                "[{section}] is also defined in {names}, which overrides config.toml"
            ));
        }
    }

    let changed = existing.as_deref() != Some(rendered.as_str());
    Ok(PreparedConfig {
        path,
        updated_toml: changed.then_some(rendered),
        touched_tables,
        override_warnings,
    })
}

fn copy_optional_toml_dir(src: &Path, dst: &Path) -> AppResult<()> {
    let entries = match std::fs::read_dir(src) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    std::fs::create_dir_all(dst)?;
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "toml") {
            if crate::is_root() {
                store::trusted_file(&path)?;
            }
            if let Some(name) = path.file_name()
                && let Some(content) = store::read(&path)?
            {
                std::fs::write(dst.join(name), content)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_comments_and_untouched_sections() {
        let original = "# Operator header comment\n[apt]\n# Keep custom removal cap\nmax_removals = 3\n\n[reboot]\nmode = \"auto\" # inline note\nwindow = \"03:00-05:00\"\n";
        let patch = ConfigPatch {
            reboot_window: Some("02:00-04:00".into()),
            watch_services: Some(vec!["ssh".into(), "wg-quick@wg0.service".into()]),
            needrestart_mode: Some(NeedrestartMode::List),
            ..Default::default()
        };
        let updated = apply_to_document(Some(original), &patch).unwrap();
        assert!(updated.contains("# Operator header comment"));
        assert!(updated.contains("# Keep custom removal cap"));
        assert!(updated.contains("max_removals = 3"));
        assert!(updated.contains("# inline note"));
        assert!(updated.contains("window = \"02:00-04:00\""));
        assert!(updated.contains("needrestart_mode = \"list\""));
        assert!(updated.contains("wg-quick@wg0.service"));
    }

    #[test]
    fn detects_conf_d_overrides_and_validates_merged_config() {
        let dir = tempfile::tempdir().unwrap();
        let conf_d = dir.path().join("conf.d");
        std::fs::create_dir_all(&conf_d).unwrap();
        std::fs::write(
            conf_d.join("10-local.toml"),
            "[reboot]\nwindow = \"01:00-03:00\"\n",
        )
        .unwrap();
        let paths = Paths {
            config_dir: dir.path().to_path_buf(),
            state_dir: dir.path().join("state"),
            lock: dir.path().join("lock"),
            units: dir.path().join("units"),
        };
        let patch = ConfigPatch {
            reboot_mode: Some(RebootMode::Auto),
            reboot_window: Some("03:00-05:00".into()),
            ..Default::default()
        };
        let prepared = prepare(&paths, &patch).unwrap();
        assert!(prepared.updated_toml.is_some());
        assert_eq!(prepared.override_warnings.len(), 1);
        assert!(prepared.override_warnings[0].contains("[reboot]"));

        // Invalid window is caught before writing anything to config_dir/config.toml.
        let bad_patch = ConfigPatch {
            reboot_window: Some("03:00-03:00".into()),
            ..Default::default()
        };
        assert!(prepare(&paths, &bad_patch).is_err());
        assert!(!paths.config_dir.join("config.toml").exists());
    }
}
