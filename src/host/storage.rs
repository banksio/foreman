use crate::{AppResult, Context, Error};
use std::{fs, path::PathBuf};

const SYS_BLOCK: &str = "/sys/block";

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Severity {
    Ok,
    Warn,
    Critical,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Finding {
    device: String,
    severity: Severity,
    message: String,
}

trait Probe {
    fn available(&self) -> bool;
    fn check(&self) -> Vec<Finding>;
}

struct EmmcProbe {
    root: PathBuf,
}

impl EmmcProbe {
    fn system() -> Self {
        Self {
            root: PathBuf::from(SYS_BLOCK),
        }
    }

    fn devices(&self) -> Vec<(String, PathBuf)> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("mmcblk") || name.contains("boot") || name.contains("rpmb") {
                continue;
            }
            let device = entry.path().join("device");
            if device.join("life_time").is_file() || device.join("pre_eol_info").is_file() {
                found.push((name, device));
            }
        }
        found.sort_by(|left, right| left.0.cmp(&right.0));
        found
    }
}

fn parse_hex_u8(text: &str) -> Option<u8> {
    let trimmed = text.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    u8::from_str_radix(hex, 16).ok()
}

fn evaluate_emmc(device: &str, pre_eol: Option<u8>, life_time: &[u8]) -> Finding {
    let mut severity = Severity::Ok;
    let mut reserved = false;
    if let Some(eol) = pre_eol {
        let eol_severity = match eol {
            0x03 => Severity::Critical,
            0x02 => Severity::Warn,
            0x04.. => {
                reserved = true;
                Severity::Warn
            }
            _ => Severity::Ok,
        };
        severity = severity.max(eol_severity);
    }
    for &wear in life_time {
        let wear_severity = match wear {
            0x0b => Severity::Critical,
            0x09..=0x0a => Severity::Warn,
            0x0c.. => {
                reserved = true;
                Severity::Warn
            }
            _ => Severity::Ok,
        };
        severity = severity.max(wear_severity);
    }

    let mut metrics = Vec::new();
    if let Some(eol) = pre_eol {
        metrics.push(format!("pre_eol_info=0x{eol:02x}"));
    }
    if !life_time.is_empty() {
        let values = life_time
            .iter()
            .map(|value| format!("0x{value:02x}"))
            .collect::<Vec<_>>()
            .join("/");
        metrics.push(format!("life_time={values}"));
    }
    let detail = metrics.join(", ");
    let message = match severity {
        Severity::Critical => format!(
            "eMMC device {device} reached critical end-of-life ({detail}); replace storage before further writes"
        ),
        Severity::Warn if reserved => format!(
            "eMMC device {device} reported reserved JEDEC health value ({detail}); verify storage health manually"
        ),
        Severity::Warn => format!(
            "eMMC device {device} wear is at or above 80% ({detail}); plan storage replacement"
        ),
        Severity::Ok => format!("eMMC device {device} health is normal ({detail})"),
    };
    Finding {
        device: device.to_owned(),
        severity,
        message,
    }
}

impl Probe for EmmcProbe {
    fn available(&self) -> bool {
        !self.devices().is_empty()
    }

    fn check(&self) -> Vec<Finding> {
        let mut findings = Vec::new();
        for (name, dir) in self.devices() {
            let pre_eol = fs::read_to_string(dir.join("pre_eol_info"))
                .ok()
                .and_then(|text| parse_hex_u8(&text));
            let life_time: Vec<u8> = fs::read_to_string(dir.join("life_time"))
                .ok()
                .map(|text| text.split_whitespace().filter_map(parse_hex_u8).collect())
                .unwrap_or_default();
            if pre_eol.is_some() || !life_time.is_empty() {
                findings.push(evaluate_emmc(&name, pre_eol, &life_time));
            } else {
                findings.push(Finding {
                    device: name.clone(),
                    severity: Severity::Warn,
                    message: format!(
                        "eMMC device {name} health attributes could not be read or parsed"
                    ),
                });
            }
        }
        findings
    }
}

pub fn available() -> bool {
    let probes: [&dyn Probe; 1] = [&EmmcProbe::system()];
    probes.iter().any(|probe| probe.available())
}

pub fn check(ctx: &Context<'_>, warnings: &mut Vec<String>) -> AppResult<()> {
    if !ctx.module_enabled("storage-health") {
        return Ok(());
    }
    let emmc = EmmcProbe::system();
    let probes: [&dyn Probe; 1] = [&emmc];
    evaluate_probes(&probes, warnings)
}

fn evaluate_probes(probes: &[&dyn Probe], warnings: &mut Vec<String>) -> AppResult<()> {
    let mut critical = Vec::new();
    for probe in probes {
        for finding in probe.check() {
            match finding.severity {
                Severity::Ok => {}
                Severity::Warn => warnings.push(finding.message),
                Severity::Critical => critical.push(finding.message),
            }
        }
    }
    if critical.is_empty() {
        Ok(())
    } else {
        Err(Error::blocked(critical.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write_emmc(root: &Path, name: &str, pre_eol: Option<&str>, life_time: Option<&str>) {
        let dir = root.join(name).join("device");
        fs::create_dir_all(&dir).unwrap();
        if let Some(value) = pre_eol {
            fs::write(dir.join("pre_eol_info"), value).unwrap();
        }
        if let Some(value) = life_time {
            fs::write(dir.join("life_time"), value).unwrap();
        }
    }

    #[test]
    fn detects_and_classifies_emmc_wear_thresholds() {
        let dir = tempfile::tempdir().unwrap();
        let probe = EmmcProbe {
            root: dir.path().to_path_buf(),
        };
        assert!(!probe.available());

        // Healthy
        write_emmc(dir.path(), "mmcblk0", Some("0x01\n"), Some("0x02 0x03\n"));
        assert!(probe.available());
        let mut warnings = Vec::new();
        assert!(evaluate_probes(&[&probe], &mut warnings).is_ok());
        assert!(warnings.is_empty());

        // Warning via life_time >= 0x09
        write_emmc(dir.path(), "mmcblk0", Some("0x01\n"), Some("0x09 0x02\n"));
        warnings.clear();
        assert!(evaluate_probes(&[&probe], &mut warnings).is_ok());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("mmcblk0"));

        // Warning via pre_eol_info == 0x02
        write_emmc(dir.path(), "mmcblk0", Some("0x02\n"), Some("0x04 0x04\n"));
        warnings.clear();
        assert!(evaluate_probes(&[&probe], &mut warnings).is_ok());
        assert_eq!(warnings.len(), 1);

        // Critical via pre_eol_info == 0x03
        write_emmc(dir.path(), "mmcblk0", Some("0x03\n"), Some("0x08 0x08\n"));
        assert!(evaluate_probes(&[&probe], &mut Vec::new()).is_err());

        // Critical via life_time >= 0x0b
        write_emmc(dir.path(), "mmcblk0", Some("0x01\n"), Some("0x02 0x0b\n"));
        assert!(evaluate_probes(&[&probe], &mut Vec::new()).is_err());
    }
}
