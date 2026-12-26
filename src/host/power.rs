use crate::{AppResult, Context, Error, config::PowerConfig};
use std::{fs, path::Path};

const POWER_SUPPLY: &str = "/sys/class/power_supply";

#[derive(Clone, Debug, Eq, PartialEq)]
struct Battery {
    name: String,
    status: String,
    capacity: Option<u8>,
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn read_u64(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse().ok()
}

fn read_capacity(dir: &Path) -> Option<u8> {
    if let Some(value) = read_trimmed(&dir.join("capacity"))
        && let Ok(percent) = value.parse::<u8>()
    {
        return Some(percent.min(100));
    }
    for (now_file, full_file) in [("energy_now", "energy_full"), ("charge_now", "charge_full")] {
        if let (Some(now), Some(full)) = (
            read_u64(&dir.join(now_file)),
            read_u64(&dir.join(full_file)),
        ) && full > 0
        {
            return Some(((u128::from(now) * 100) / u128::from(full)).min(100) as u8);
        }
    }
    None
}

fn read_batteries(base: &Path) -> Vec<Battery> {
    let Ok(entries) = fs::read_dir(base) else {
        return Vec::new();
    };
    let mut batteries = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if read_trimmed(&path.join("type")).as_deref() != Some("Battery") {
            continue;
        }
        // Skip peripheral batteries (e.g. wireless keyboards/mice) that report scope=Device.
        if read_trimmed(&path.join("scope")).as_deref() == Some("Device") {
            continue;
        }
        // Skip empty removable battery bays or detached slots reporting present=0.
        if read_trimmed(&path.join("present")).as_deref() == Some("0") {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let status = read_trimmed(&path.join("status")).unwrap_or_else(|| "Unknown".into());
        let capacity = read_capacity(&path);
        batteries.push(Battery {
            name,
            status,
            capacity,
        });
    }
    batteries.sort_by(|left, right| left.name.cmp(&right.name));
    batteries
}

pub fn available() -> bool {
    !read_batteries(Path::new(POWER_SUPPLY)).is_empty()
}

fn evaluate(
    batteries: &[Battery],
    config: &PowerConfig,
    warnings: &mut Vec<String>,
) -> AppResult<()> {
    if batteries.is_empty() {
        return Ok(());
    }
    let discharging = batteries
        .iter()
        .any(|battery| battery.status == "Discharging")
        && !batteries.iter().any(|battery| battery.status == "Charging");
    if !discharging {
        return Ok(());
    }
    let percent = batteries
        .iter()
        .filter_map(|battery| battery.capacity)
        .max();
    if !config.allow_on_battery {
        let level = percent.map_or_else(|| "unknown charge".into(), |pct| format!("{pct}%"));
        return Err(Error::blocked(format!(
            "Host is discharging on battery ({level}) and power.allow_on_battery is false"
        )));
    }
    match percent {
        Some(pct) if pct < config.min_battery_percent => Err(Error::blocked(format!(
            "Battery is discharging at {pct}%, below power.min_battery_percent ({}%)",
            config.min_battery_percent
        ))),
        Some(pct) => {
            warnings.push(format!(
                "Host is discharging on battery ({pct}%, threshold {}%)",
                config.min_battery_percent
            ));
            Ok(())
        }
        None => Err(Error::blocked(
            "Host is discharging on battery and battery charge percentage cannot be read",
        )),
    }
}

pub fn check(ctx: &Context<'_>, warnings: &mut Vec<String>) -> AppResult<()> {
    if !ctx.module_enabled("power") {
        return Ok(());
    }
    let batteries = read_batteries(Path::new(POWER_SUPPLY));
    evaluate(&batteries, &ctx.config.power, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_supply(root: &Path, name: &str, files: &[(&str, &str)]) {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        for (file, contents) in files {
            fs::write(dir.join(file), contents).unwrap();
        }
    }

    #[test]
    fn ignores_ac_only_and_peripheral_device_batteries() {
        let dir = tempfile::tempdir().unwrap();
        write_supply(dir.path(), "AC", &[("type", "Mains\n"), ("online", "0\n")]);
        write_supply(
            dir.path(),
            "hidpp_battery_0",
            &[
                ("type", "Battery\n"),
                ("scope", "Device\n"),
                ("status", "Discharging\n"),
                ("capacity", "5\n"),
            ],
        );
        assert!(read_batteries(dir.path()).is_empty());
    }

    #[test]
    fn enforces_discharging_threshold_and_allow_on_battery_policy() {
        let dir = tempfile::tempdir().unwrap();
        write_supply(
            dir.path(),
            "BAT0",
            &[
                ("type", "Battery\n"),
                ("status", "Discharging\n"),
                ("capacity", "25\n"),
            ],
        );
        let low = read_batteries(dir.path());
        assert_eq!(low.len(), 1);
        let default_cfg = PowerConfig::default();
        assert!(evaluate(&low, &default_cfg, &mut Vec::new()).is_err());

        fs::write(dir.path().join("BAT0/capacity"), "45\n").unwrap();
        let mid = read_batteries(dir.path());
        let mut warnings = Vec::new();
        assert!(evaluate(&mid, &default_cfg, &mut warnings).is_ok());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("45%"));

        let strict = PowerConfig {
            allow_on_battery: false,
            min_battery_percent: 30,
        };
        assert!(evaluate(&mid, &strict, &mut Vec::new()).is_err());

        fs::write(dir.path().join("BAT0/status"), "Charging\n").unwrap();
        let charging = read_batteries(dir.path());
        let mut warnings = Vec::new();
        assert!(evaluate(&charging, &strict, &mut warnings).is_ok());
        assert!(warnings.is_empty());
    }
}
