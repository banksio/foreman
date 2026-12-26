use crate::{AppResult, Context, Error, process};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

const CRYPTTAB: &str = "/etc/crypttab";
const READ_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, Eq, PartialEq)]
struct Entry {
    target: String,
    source: String,
    key_file: String,
    options: Vec<(String, Option<String>)>,
}

impl Entry {
    fn has_option(&self, name: &str) -> bool {
        self.options.iter().any(|(key, _)| key == name)
    }

    fn option_value(&self, name: &str) -> Option<&str> {
        self.options
            .iter()
            .find(|(key, _)| key == name)
            .and_then(|(_, value)| value.as_deref())
    }
}

fn parse_crypttab(text: &str) -> Vec<Entry> {
    let mut entries = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut fields = trimmed.split_whitespace();
        let Some(target) = fields.next() else {
            continue;
        };
        let Some(source) = fields.next() else {
            continue;
        };
        let key_file = fields.next().unwrap_or("none");
        let options: Vec<(String, Option<String>)> = fields
            .next()
            .unwrap_or_default()
            .split(',')
            .filter(|option| !option.is_empty())
            .map(|option| match option.split_once('=') {
                Some((key, value)) => (key.to_owned(), Some(value.to_owned())),
                None => (option.to_owned(), None),
            })
            .collect();
        if options.iter().any(|(key, _)| key == "noauto") {
            continue;
        }
        entries.push(Entry {
            target: target.to_owned(),
            source: source.to_owned(),
            key_file: key_file.to_owned(),
            options,
        });
    }
    entries
}

fn active_entries(path: &Path) -> Vec<Entry> {
    fs::read_to_string(path)
        .map(|text| parse_crypttab(&text))
        .unwrap_or_default()
}

pub fn available() -> bool {
    !active_entries(Path::new(CRYPTTAB)).is_empty()
}

pub fn is_protected(package: &str) -> bool {
    matches!(package, "cryptsetup" | "cryptsetup-initramfs" | "lvm2")
}

fn resolve_keyscript(script: &str) -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = if Path::new(script).is_absolute() {
        vec![PathBuf::from(script)]
    } else {
        vec![
            Path::new("/lib/cryptsetup/scripts").join(script),
            Path::new("/usr/lib/cryptsetup/scripts").join(script),
        ]
    };
    candidates.into_iter().find(|path| {
        fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    })
}

fn resolve_source_device(source: &str) -> Option<PathBuf> {
    if let Some(uuid) = source.strip_prefix("UUID=") {
        Some(Path::new("/dev/disk/by-uuid").join(uuid.trim_matches('"')))
    } else if let Some(partuuid) = source.strip_prefix("PARTUUID=") {
        Some(Path::new("/dev/disk/by-partuuid").join(partuuid.trim_matches('"')))
    } else if let Some(label) = source.strip_prefix("LABEL=") {
        Some(Path::new("/dev/disk/by-label").join(label.trim_matches('"')))
    } else if let Some(partlabel) = source.strip_prefix("PARTLABEL=") {
        Some(Path::new("/dev/disk/by-partlabel").join(partlabel.trim_matches('"')))
    } else if Path::new(source).is_absolute() {
        Some(PathBuf::from(source))
    } else {
        None
    }
}

fn glob_matches(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star, mut backtrack) = (None, 0usize);
    while t < txt.len() {
        if p < pat.len() && (pat[p] == '?' || pat[p] == txt[t]) {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star = Some(p);
            p += 1;
            backtrack = t;
        } else if let Some(star_pos) = star {
            p = star_pos + 1;
            backtrack += 1;
            t = backtrack;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == '*' {
        p += 1;
    }
    p == pat.len()
}

pub(crate) fn path_pattern_present(pattern: &str) -> bool {
    if !pattern.starts_with('/') {
        return false;
    }
    if !pattern.contains(['*', '?']) {
        return Path::new(pattern).exists();
    }
    let segments: Vec<&str> = pattern
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.is_empty() {
        return Path::new("/").exists();
    }
    fn walk(current: &Path, segments: &[&str]) -> bool {
        let Some((head, tail)) = segments.split_first() else {
            return current.exists();
        };
        if !head.contains(['*', '?']) {
            let next = current.join(head);
            return next.exists() && walk(&next, tail);
        }
        let Ok(entries) = fs::read_dir(current) else {
            return false;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_str().is_some_and(|text| glob_matches(head, text))
                && walk(&entry.path(), tail)
            {
                return true;
            }
        }
        false
    }
    walk(Path::new("/"), &segments)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HeaderToken {
    Tpm2,
    Clevis,
    None,
    Unreadable,
}

fn inspect_luks_tokens(source: &str) -> HeaderToken {
    let Some(device) = resolve_source_device(source).filter(|path| path.exists()) else {
        return HeaderToken::Unreadable;
    };
    let Some(device_str) = device.to_str() else {
        return HeaderToken::Unreadable;
    };
    if process::available("cryptsetup")
        && let Ok(output) =
            process::run("cryptsetup", &["luksDump", "--", device_str], READ_TIMEOUT)
        && output.success
    {
        let lower = output.stdout.to_ascii_lowercase();
        if lower.contains("systemd-tpm2") || lower.contains("tpm2-hash-pcrs") {
            return HeaderToken::Tpm2;
        }
        if lower.contains("clevis") {
            return HeaderToken::Clevis;
        }
        return HeaderToken::None;
    }
    if process::available("clevis")
        && let Ok(output) =
            process::run("clevis", &["luks", "list", "-d", device_str], READ_TIMEOUT)
        && output.success
        && !output.stdout.trim().is_empty()
    {
        return HeaderToken::Clevis;
    }
    HeaderToken::Unreadable
}

fn tpm2_device_present(spec: Option<&str>) -> bool {
    match spec {
        None | Some("auto") => Path::new("/dev/tpmrm0").exists() || Path::new("/dev/tpm0").exists(),
        Some(path) => Path::new(path).exists(),
    }
}

fn evaluate_entry(
    entry: &Entry,
    require_paths: &[String],
    allow_unattended_reboot: bool,
    keyscript_ok: impl Fn(&str) -> bool,
    path_present: impl Fn(&str) -> bool,
    tpm_present: impl Fn(Option<&str>) -> bool,
    header_token: impl Fn(&str) -> HeaderToken,
) -> Result<(), String> {
    if let Some(script) = entry.option_value("keyscript") {
        if !keyscript_ok(script) {
            return Err(format!(
                "LUKS mapping {} references missing or non-executable keyscript {script}",
                entry.target
            ));
        }
        if !require_paths.is_empty() {
            let missing: Vec<&str> = require_paths
                .iter()
                .map(String::as_str)
                .filter(|pattern| !path_present(pattern))
                .collect();
            if !missing.is_empty() {
                return Err(format!(
                    "LUKS mapping {} requires missing unlock path(s): {}",
                    entry.target,
                    missing.join(", ")
                ));
            }
            return Ok(());
        }
        if allow_unattended_reboot {
            return Ok(());
        }
        return Err(format!(
            "LUKS mapping {} uses keyscript {script}; configure [luks] require_paths or allow_unattended_reboot = true before unattended reboots",
            entry.target
        ));
    }

    if entry.has_option("tpm2-device") {
        let spec = entry.option_value("tpm2-device");
        if !tpm_present(spec) {
            return Err(format!(
                "LUKS mapping {} requires TPM2 device ({}), which is unavailable",
                entry.target,
                spec.unwrap_or("auto")
            ));
        }
        return Ok(());
    }

    if entry.has_option("clevis") {
        return Ok(());
    }

    if !matches!(entry.key_file.as_str(), "none" | "-") {
        if path_present(&entry.key_file) {
            return Ok(());
        }
        return Err(format!(
            "LUKS mapping {} keyfile {} is missing",
            entry.target, entry.key_file
        ));
    }

    match header_token(&entry.source) {
        HeaderToken::Tpm2 => {
            if tpm_present(None) {
                Ok(())
            } else {
                Err(format!(
                    "LUKS mapping {} has a TPM2 token but no TPM2 device is present",
                    entry.target
                ))
            }
        }
        HeaderToken::Clevis => Ok(()),
        HeaderToken::None => Err(format!(
            "LUKS mapping {} requires an interactive passphrase (no TPM2, Clevis, or keyfile configured)",
            entry.target
        )),
        HeaderToken::Unreadable => Err(format!(
            "LUKS mapping {} uses passphrase unlock and no TPM2 or Clevis token could be verified",
            entry.target
        )),
    }
}

pub fn preflight(ctx: &Context<'_>, warnings: &mut Vec<String>) -> AppResult<()> {
    if !ctx.module_enabled("luks") {
        return Ok(());
    }
    let entries = active_entries(Path::new(CRYPTTAB));
    if entries.is_empty() {
        return Ok(());
    }
    if !process::available("cryptsetup") {
        warnings
            .push("Active /etc/crypttab entries detected, but cryptsetup is unavailable".into());
    }
    for entry in &entries {
        if let Err(reason) = evaluate_entry(
            entry,
            &ctx.config.luks.require_paths,
            ctx.config.luks.allow_unattended_reboot,
            |script| resolve_keyscript(script).is_some(),
            path_pattern_present,
            tpm2_device_present,
            inspect_luks_tokens,
        ) {
            warnings.push(format!("Unattended reboot would be blocked: {reason}"));
        }
    }
    Ok(())
}

pub fn reboot_safety(ctx: &Context<'_>) -> AppResult<()> {
    if !ctx.module_enabled("luks") {
        return Ok(());
    }
    let entries = active_entries(Path::new(CRYPTTAB));
    for entry in &entries {
        if let Err(reason) = evaluate_entry(
            entry,
            &ctx.config.luks.require_paths,
            ctx.config.luks.allow_unattended_reboot,
            |script| resolve_keyscript(script).is_some(),
            path_pattern_present,
            tpm2_device_present,
            inspect_luks_tokens,
        ) {
            return Err(Error::blocked(reason));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_active_crypttab_entries_and_ignores_comments_and_noauto() {
        let text = "\
# comment
cryptroot UUID=1111-2222 none luks,discard,keyscript=/usr/local/sbin/unlock.sh
backup UUID=3333-4444 none luks,noauto
data /dev/sdb1 /etc/keys/data.key luks
";
        let entries = parse_crypttab(text);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].target, "cryptroot");
        assert_eq!(
            entries[0].option_value("keyscript"),
            Some("/usr/local/sbin/unlock.sh")
        );
        assert_eq!(entries[1].target, "data");
        assert_eq!(entries[1].key_file, "/etc/keys/data.key");
    }

    #[test]
    fn evaluates_passphrase_tpm_clevis_keyfile_and_keyscript_policies() {
        let pass = &parse_crypttab("cryptroot UUID=1 none luks")[0];
        assert!(
            evaluate_entry(
                pass,
                &[],
                true,
                |_| true,
                |_| true,
                |_| true,
                |_| HeaderToken::None
            )
            .is_err()
        );
        assert!(
            evaluate_entry(
                pass,
                &[],
                false,
                |_| true,
                |_| true,
                |_| true,
                |_| HeaderToken::Tpm2
            )
            .is_ok()
        );
        assert!(
            evaluate_entry(
                pass,
                &[],
                false,
                |_| true,
                |_| true,
                |_| false,
                |_| HeaderToken::Tpm2
            )
            .is_err()
        );
        assert!(
            evaluate_entry(
                pass,
                &[],
                false,
                |_| true,
                |_| true,
                |_| false,
                |_| HeaderToken::Clevis
            )
            .is_ok()
        );

        let tpm = &parse_crypttab("cryptroot UUID=1 none luks,tpm2-device=auto")[0];
        assert!(
            evaluate_entry(
                tpm,
                &[],
                false,
                |_| false,
                |_| false,
                |spec| spec == Some("auto"),
                |_| HeaderToken::None
            )
            .is_ok()
        );

        let keyfile = &parse_crypttab("data UUID=2 /etc/luks/data.key luks")[0];
        assert!(
            evaluate_entry(
                keyfile,
                &[],
                false,
                |_| false,
                |p| p == "/etc/luks/data.key",
                |_| false,
                |_| HeaderToken::None
            )
            .is_ok()
        );
        assert!(
            evaluate_entry(
                keyfile,
                &[],
                false,
                |_| false,
                |_| false,
                |_| false,
                |_| HeaderToken::None
            )
            .is_err()
        );

        let keyscript =
            &parse_crypttab("cryptroot UUID=3 none luks,keyscript=/usr/local/sbin/usb-key.sh")[0];
        // Missing script blocks even when allow_unattended_reboot is true.
        assert!(
            evaluate_entry(
                keyscript,
                &[],
                true,
                |_| false,
                |_| true,
                |_| false,
                |_| HeaderToken::None
            )
            .is_err()
        );
        // Script present but neither require_paths nor allow_unattended_reboot -> blocked.
        assert!(
            evaluate_entry(
                keyscript,
                &[],
                false,
                |_| true,
                |_| true,
                |_| false,
                |_| HeaderToken::None
            )
            .is_err()
        );
        // Script present + allow_unattended_reboot -> allowed.
        assert!(
            evaluate_entry(
                keyscript,
                &[],
                true,
                |_| true,
                |_| false,
                |_| false,
                |_| HeaderToken::None
            )
            .is_ok()
        );
        // Script present + require_paths all present -> allowed; missing -> blocked.
        let req = vec!["/dev/disk/by-id/usb-SMI-part1".to_owned()];
        assert!(
            evaluate_entry(
                keyscript,
                &req,
                false,
                |_| true,
                |p| p == "/dev/disk/by-id/usb-SMI-part1",
                |_| false,
                |_| HeaderToken::None
            )
            .is_ok()
        );
        assert!(
            evaluate_entry(
                keyscript,
                &req,
                true,
                |_| true,
                |_| false,
                |_| false,
                |_| HeaderToken::None
            )
            .is_err()
        );
    }

    #[test]
    fn glob_matches_device_patterns_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let disk = dir.path().join("usb-SMI_DISK-0:0-part1");
        fs::write(&disk, b"").unwrap();
        let exact = disk.to_str().unwrap();
        assert!(path_pattern_present(exact));
        let wildcard = format!("{}/usb-SMI_*-part?", dir.path().display());
        assert!(path_pattern_present(&wildcard));
        let missing = format!("{}/usb-OTHER_*-part1", dir.path().display());
        assert!(!path_pattern_present(&missing));
    }
}
