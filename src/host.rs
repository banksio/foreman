mod apt;
pub(crate) use apt::automation::Apt;
mod kernel;
mod luks;
mod power;
mod storage;

use crate::{AppResult, Context, Error, Outcome, Report, process};
use regex::Regex;
use schemars::JsonSchema;
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, CString, OsString},
    fs,
    net::{Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    str::FromStr,
    sync::LazyLock,
    thread,
    time::{Duration, Instant},
};

pub use apt::{upgrade, verify_apt_plan};
pub use kernel::kernels;
pub use luks::available as luks_available;
pub(crate) use luks::has_keyscript as luks_has_keyscript;
pub use power::available as power_available;
pub use storage::available as storage_health_available;

const MIB: u64 = 1024 * 1024;
const BOOT: &str = "/boot/firmware";
const BOOT_MOUNTS: &[&str] = &["/boot", "/boot/efi"];
const READ_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UserInfo {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
}

pub(crate) fn valid_username(user: &str) -> bool {
    let bytes = user.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && (bytes[0].is_ascii_lowercase() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(*b, b'_' | b'-'))
}

pub(crate) fn lookup_user(user: &str) -> Option<UserInfo> {
    if !valid_username(user) {
        return None;
    }
    let name = CString::new(user).ok()?;
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buf = vec![0u8; 4096];
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    loop {
        let rc = unsafe {
            libc::getpwnam_r(
                name.as_ptr(),
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut result,
            )
        };
        if rc == libc::EINTR {
            continue;
        }
        if rc == libc::ERANGE && buf.len() < 65536 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 || result.is_null() {
            return None;
        }
        let entry = unsafe { pwd.assume_init() };
        if entry.pw_dir.is_null() {
            return None;
        }
        let home_bytes = unsafe { CStr::from_ptr(entry.pw_dir) }.to_bytes().to_vec();
        return Some(UserInfo {
            name: user.to_owned(),
            uid: entry.pw_uid,
            gid: entry.pw_gid,
            home: PathBuf::from(OsString::from_vec(home_bytes)),
        });
    }
}

#[derive(Clone, Debug, JsonSchema, Serialize)]
pub struct Host {
    pub profile: &'static str,
    pub systemd: bool,
    pub hostname: String,
    pub kernel: String,
    pub architecture: &'static str,
    pub os: String,
    pub pi_model: Option<String>,
    pub bootloader: Option<String>,
}

fn detect_profile(
    linux: bool,
    keys: &BTreeMap<&str, &str>,
    pi_model: Option<&str>,
    rpi_issue: bool,
) -> &'static str {
    let id = keys.get("ID").copied().unwrap_or_default();
    let id_like = |family: &str| {
        keys.get("ID_LIKE")
            .is_some_and(|families| families.split_whitespace().any(|item| item == family))
    };
    let pi_os = pi_model.is_some()
        && (id == "raspbian"
            || id == "debian"
                && (rpi_issue
                    || keys
                        .get("PRETTY_NAME")
                        .is_some_and(|name| name.contains("Raspberry Pi"))));
    if !linux {
        "unsupported"
    } else if pi_os {
        "raspberry-pi-os"
    } else if id == "ubuntu" || id_like("ubuntu") {
        "ubuntu"
    } else if id == "debian" || id == "raspbian" || id_like("debian") {
        "debian"
    } else {
        "linux"
    }
}

impl Host {
    pub fn detect() -> Self {
        let release = fs::read_to_string("/etc/os-release")
            .or_else(|_| fs::read_to_string("/usr/lib/os-release"))
            .unwrap_or_default();
        let keys: BTreeMap<_, _> = release
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key, value.trim_matches(['"', '\''])))
            .collect();
        let pi_model = fs::read_to_string("/proc/device-tree/model")
            .ok()
            .map(|model| model.trim_matches('\0').trim().to_owned())
            .filter(|model| model.starts_with("Raspberry Pi"));
        let profile = detect_profile(
            cfg!(target_os = "linux"),
            &keys,
            pi_model.as_deref(),
            Path::new("/etc/rpi-issue").exists(),
        );
        let bootloader = (profile == "raspberry-pi-os")
            .then(|| command_text("vcgencmd", &["bootloader_version"]))
            .flatten()
            .and_then(|output| output.lines().next().map(str::to_owned));
        Self {
            profile,
            systemd: cfg!(target_os = "linux") && Path::new("/run/systemd/system").is_dir(),
            hostname: command_text("hostname", &[]).unwrap_or_else(|| "(unknown)".into()),
            kernel: command_text("uname", &["-r"]).unwrap_or_else(|| "(unknown)".into()),
            architecture: std::env::consts::ARCH,
            os: keys
                .get("PRETTY_NAME")
                .copied()
                .unwrap_or(std::env::consts::OS)
                .into(),
            pi_model,
            bootloader,
        }
    }

    pub fn is_debian(&self) -> bool {
        matches!(self.profile, "debian" | "ubuntu" | "raspberry-pi-os")
    }
}

fn pi_profile(ctx: &Context<'_>) -> bool {
    ctx.host.profile == "raspberry-pi-os" && ctx.module_enabled("raspberry-pi-os")
}

pub(crate) fn ubuntu_profile(ctx: &Context<'_>) -> bool {
    ctx.host.profile == "ubuntu" && ctx.module_enabled("ubuntu")
}

fn command_text(name: &str, args: &[&str]) -> Option<String> {
    process::run(name, args, READ_TIMEOUT)
        .ok()
        .filter(|result| result.success)
        .map(|result| result.stdout.trim().into())
        .filter(|text: &String| !text.is_empty())
}

fn pi_power(ctx: &Context<'_>, warnings: &mut Vec<String>) -> AppResult<()> {
    if !pi_profile(ctx) {
        return Ok(());
    }
    let flags = command_text("vcgencmd", &["get_throttled"]).and_then(|output| {
        output
            .strip_prefix("throttled=0x")
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
    });
    match flags {
        Some(flags) if flags & 1 != 0 => Err(Error::blocked("Raspberry Pi undervoltage is active")),
        Some(flags) if flags & (1 << 16) != 0 => {
            warnings.push("Raspberry Pi recorded undervoltage earlier in this boot".into());
            Ok(())
        }
        Some(_) => Ok(()),
        None => Err(Error::blocked(
            "Cannot verify Raspberry Pi power with vcgencmd get_throttled",
        )),
    }
}

pub fn check_power(ctx: &Context<'_>, warnings: &mut Vec<String>) -> AppResult<()> {
    pi_power(ctx, warnings)?;
    power::check(ctx, warnings)
}

fn synchronized() -> Option<bool> {
    if !process::available("timedatectl") {
        return None;
    }
    command_text("timedatectl", &["show", "-p", "NTPSynchronized", "--value"]).and_then(|value| {
        match value.as_str() {
            "yes" => Some(true),
            "no" => Some(false),
            _ => None,
        }
    })
}

fn clock_safety(ctx: &Context<'_>, wait: Duration) -> AppResult<()> {
    if !ctx.config.preflight.require_clock_sync {
        return Ok(());
    }
    let deadline = Instant::now() + wait;
    loop {
        if process::interrupted() {
            return Err(Error::failed("Foreman was interrupted"));
        }
        match synchronized() {
            Some(true) => return Ok(()),
            None if !pi_profile(ctx) && !ctx.host.systemd => return Ok(()),
            _ if Instant::now() >= deadline => {
                return Err(Error::blocked(
                    "Cannot verify that the system clock is synchronized",
                ));
            }
            _ => thread::sleep(
                Duration::from_secs(2).min(deadline.saturating_duration_since(Instant::now())),
            ),
        }
    }
}

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Endpoint {
    host: String,
    port: u16,
}

fn endpoint(input: &str, default_port: u16) -> Option<Endpoint> {
    let authority = input.split('/').next()?.rsplit('@').next()?;
    let (host, port, is_ipv6) = if let Some(ipv6) = authority.strip_prefix('[') {
        let (host, suffix) = ipv6.split_once(']')?;
        let port = if suffix.is_empty() {
            default_port
        } else {
            suffix.strip_prefix(':')?.parse().ok()?
        };
        (host, port, true)
    } else if Ipv6Addr::from_str(authority).is_ok() {
        (authority, default_port, true)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        (host, port.parse().ok()?, false)
    } else {
        (authority, default_port, false)
    };
    if host.is_empty()
        || port == 0
        || host.starts_with('-')
        || (!is_ipv6 && host.contains(':'))
        || (is_ipv6 && Ipv6Addr::from_str(host).is_err())
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".:-_".contains(&byte))
    {
        return None;
    }
    Some(Endpoint {
        host: host.into(),
        port,
    })
}

fn endpoints(ctx: &Context<'_>) -> AppResult<BTreeSet<Endpoint>> {
    let mut targets = BTreeSet::new();
    for configured in &ctx.config.preflight.network_hosts {
        targets.insert(endpoint(configured, 443).ok_or_else(|| {
            Error::invalid("preflight.network_hosts requires hostnames or host:port entries")
        })?);
    }
    if !ctx.host.is_debian() {
        return Ok(targets);
    }
    let result = process::run(
        "apt-get",
        &[
            "-o",
            "Dir::Cache::pkgcache=",
            "-o",
            "Dir::Cache::srcpkgcache=",
            "indextargets",
            "--no-release-info",
            "--format",
            "$(REPO_URI)",
        ],
        Duration::from_secs(30),
    )?;
    if !result.success {
        return Err(Error::blocked(
            "APT could not enumerate configured repository targets",
        ));
    }
    for repository in result
        .stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if repository.starts_with("file:")
            || repository.starts_with("copy:")
            || repository.starts_with("cdrom:")
        {
            continue;
        }
        let (scheme, address) = repository
            .split_once("://")
            .ok_or_else(|| Error::blocked("APT repository transport could not be checked"))?;
        let port = match scheme {
            "http" | "mirror+http" => 80,
            "https" | "mirror+https" => 443,
            "ftp" => 21,
            _ => {
                return Err(Error::blocked(
                    "APT repository transport could not be checked",
                ));
            }
        };
        targets.insert(endpoint(address, port).ok_or_else(|| {
            Error::blocked("APT repository network address could not be checked")
        })?);
    }
    Ok(targets)
}

fn interleave_addrs(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let (mut v6, mut v4): (Vec<_>, Vec<_>) = addrs.into_iter().partition(SocketAddr::is_ipv6);
    v6.reverse();
    v4.reverse();
    let mut ordered = Vec::with_capacity(v6.len() + v4.len());
    while !v6.is_empty() || !v4.is_empty() {
        if let Some(addr) = v4.pop() {
            ordered.push(addr);
        }
        if let Some(addr) = v6.pop() {
            ordered.push(addr);
        }
    }
    ordered
}

fn probe_endpoint(target: &Endpoint) -> bool {
    let Ok(addrs) = (target.host.as_str(), target.port).to_socket_addrs() else {
        return false;
    };
    for addr in interleave_addrs(addrs.collect()).into_iter().take(4) {
        if process::interrupted() {
            return false;
        }
        if TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok() {
            return true;
        }
    }
    false
}

fn network_safety(ctx: &Context<'_>, wait: Duration) -> AppResult<()> {
    let targets = endpoints(ctx)?;
    let deadline = Instant::now() + wait;
    let mut unreachable = Vec::new();
    for target in targets {
        loop {
            if process::interrupted() {
                return Err(Error::failed("Foreman was interrupted"));
            }
            if probe_endpoint(&target) {
                break;
            }
            if process::interrupted() {
                return Err(Error::failed("Foreman was interrupted"));
            }
            if Instant::now() >= deadline {
                unreachable.push(format!("{}:{}", target.host, target.port));
                break;
            }
            thread::sleep(
                Duration::from_secs(2).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
    if unreachable.is_empty() {
        Ok(())
    } else {
        Err(Error::blocked(format!(
            "Cannot reach {}",
            unreachable.join(", ")
        )))
    }
}

pub fn preflight(ctx: &Context<'_>) -> AppResult<Report> {
    let mut warnings = Vec::new();
    if ctx.host.is_debian() {
        for tool in ["apt-get", "apt-cache", "apt-mark", "dpkg", "dpkg-query"] {
            if !process::available(tool) {
                return Err(Error::blocked(format!(
                    "The Debian provider requires {tool}"
                )));
            }
        }
    }
    warnings.extend(crate::updates::warnings(ctx));
    check_power(ctx, &mut warnings)?;
    storage::check(ctx, &mut warnings)?;
    luks::preflight(ctx, &mut warnings)?;
    clock_safety(ctx, Duration::ZERO)?;
    network_safety(ctx, Duration::ZERO)?;
    let required = ctx.config.preflight.min_free_mb.saturating_mul(MIB);
    let mut root = filesystem("/")?;
    let mut cache_hint = false;
    if root.free_bytes < required && ctx.host.is_debian() {
        if ctx.dry_run {
            cache_hint = true;
        } else {
            apt::clean(ctx)?;
            root = filesystem("/")?;
        }
    }
    let root_device = root.device;
    if let Err(mut err) = enforce_space("/", root, required) {
        if cache_hint {
            err.message.push_str(
                ". An APT cache clean may make enough space. Preview leaves the cache intact.",
            );
        }
        return Err(err);
    }
    let boot_required = ctx.config.preflight.min_free_boot_mb.saturating_mul(MIB);
    let mut checked_devices = BTreeSet::from([root_device]);
    if pi_profile(ctx) && Path::new(BOOT).is_dir() {
        let fs = filesystem(BOOT)?;
        checked_devices.insert(fs.device);
        enforce_space(BOOT, fs, boot_required)?;
    }
    for mount in BOOT_MOUNTS {
        if Path::new(mount).is_dir() {
            let fs = filesystem(mount)?;
            if checked_devices.insert(fs.device) {
                enforce_space(mount, fs, boot_required)?;
            }
        }
    }
    let mut report = Report::new(Outcome::Completed, "Preflight checks passed");
    report.warnings = warnings;
    Ok(report)
}

pub fn boot_id() -> AppResult<String> {
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map_err(|_| Error::blocked("Cannot read the Linux boot ID"))?;
    let id = id.trim();
    if id.is_empty() {
        return Err(Error::blocked("The Linux boot ID is empty"));
    }
    Ok(id.into())
}

pub fn record_kernel_upgrade(ctx: &Context<'_>) -> AppResult<()> {
    let id = boot_id()?;
    crate::store::atomic_write(
        &ctx.paths.observation("kernel-updated-boot"),
        id.as_bytes(),
        0o644,
    )
}

#[derive(Debug, JsonSchema, Serialize)]
pub struct RebootStatus {
    pub needed: bool,
    pub reason: String,
    pub expected_kernel: Option<String>,
}

pub fn reboot_status(ctx: &Context<'_>) -> RebootStatus {
    let newest = ctx
        .host
        .is_debian()
        .then(|| kernel::newest_bootable(&ctx.host.kernel))
        .flatten();
    let newer = newest
        .as_ref()
        .is_some_and(|version| version != &ctx.host.kernel);
    let kernel_updated = boot_id().ok().is_some_and(|id| {
        fs::read_to_string(ctx.paths.state_dir.join("kernel-updated-boot"))
            .is_ok_and(|marker| marker.trim() == id)
    });
    let reason = if Path::new("/run/reboot-required").exists() {
        "The system flagged a reboot as required".into()
    } else if pi_profile(ctx)
        && [BOOT, "/boot"].iter().any(|base| {
            Path::new(base).join("pieeprom.upd").is_file()
                && Path::new(base).join("pieeprom.sig").is_file()
        })
    {
        "A Raspberry Pi bootloader update is staged".into()
    } else if kernel_updated {
        format!("The package for {} was updated", ctx.host.kernel)
    } else if newer {
        format!(
            "Running {}, newest bootable kernel is {}",
            ctx.host.kernel,
            newest.as_deref().unwrap_or_default()
        )
    } else {
        String::new()
    };
    RebootStatus {
        needed: !reason.is_empty(),
        reason,
        expected_kernel: newest
            .or_else(|| (ctx.host.kernel != "(unknown)").then(|| ctx.host.kernel.clone())),
    }
}

pub fn reboot_clock_safety(ctx: &Context<'_>) -> AppResult<()> {
    clock_safety(
        ctx,
        if pi_profile(ctx) {
            Duration::from_secs(60)
        } else {
            Duration::ZERO
        },
    )
}

const STDERR_TAIL_LINES: usize = 8;
const STDERR_LINE_LIMIT: usize = 240;
const STDERR_SUMMARY_LIMIT: usize = 160;

pub(crate) fn redact_urls(text: &str) -> String {
    static URL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"([a-zA-Z][a-zA-Z0-9+.-]*://)[^\s'"]+"#)
            .expect("valid repository URL expression")
    });
    URL.replace_all(text, |caps: &regex::Captures<'_>| {
        let authority = caps[0].split_once("://").map_or("", |(_, right)| {
            right
                .split(['/', '?', '#'])
                .next()
                .unwrap_or_default()
                .rsplit('@')
                .next()
                .unwrap_or_default()
        });
        format!("{}{authority}", &caps[1])
    })
    .into_owned()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let mut shortened: String = prefix.chars().take(max_chars.saturating_sub(1)).collect();
        shortened.push('…');
        shortened
    } else {
        prefix
    }
}

pub(crate) fn stderr_tail(stderr: &str) -> Vec<String> {
    static ANSI: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").expect("valid ANSI CSI expression")
    });
    let mut lines: Vec<String> = stderr
        .lines()
        .map(|line| {
            let stripped = ANSI.replace_all(line, "");
            crate::ui::literal(&stripped.replace(['\t', '\r'], " "))
        })
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() > STDERR_TAIL_LINES {
        lines.drain(..lines.len() - STDERR_TAIL_LINES);
    }
    lines
        .into_iter()
        .map(|line| truncate_chars(&redact_urls(&line), STDERR_LINE_LIMIT))
        .collect()
}

pub(crate) fn error_with_stderr(outcome: Outcome, summary: &str, stderr: &str) -> Error {
    let tail = stderr_tail(stderr);
    let message = match tail.last() {
        Some(last) => {
            let concise = truncate_chars(last, STDERR_SUMMARY_LIMIT);
            if summary.ends_with('.') {
                format!("{summary} {concise}")
            } else {
                format!("{summary}: {concise}")
            }
        }
        None => summary.to_owned(),
    };
    let error = Error {
        outcome,
        message,
        details: serde_json::Value::Null,
    };
    if tail.is_empty() {
        error
    } else {
        error.detail(serde_json::json!({ "stderr": tail }))
    }
}

fn missing_run_sshd(stderr: &str) -> bool {
    stderr.contains("Missing privilege separation directory") && stderr.contains("/run/sshd")
}

fn unreadable_sshd_hostkeys(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("no hostkeys available")
        || (lower.contains("host key") && lower.contains("permission denied"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SshdFallback {
    CreateAndRetry,
    WarnDryRun,
    Fail,
}

fn sshd_fallback(
    stderr: &str,
    socket_active_or_enabled: bool,
    service_inactive: bool,
    dry_run: bool,
    root: bool,
) -> SshdFallback {
    if !missing_run_sshd(stderr) || !socket_active_or_enabled || !service_inactive {
        return SshdFallback::Fail;
    }
    if dry_run || !root {
        SshdFallback::WarnDryRun
    } else {
        SshdFallback::CreateAndRetry
    }
}

fn unit_active_state(unit: &str) -> Option<String> {
    command_text(
        "systemctl",
        &["show", "-p", "ActiveState", "--value", "--", unit],
    )
}

fn ensure_run_sshd() -> AppResult<()> {
    let parent = Path::new("/run");
    let parent_meta = fs::symlink_metadata(parent)?;
    if !parent_meta.is_dir() || parent_meta.uid() != 0 || parent_meta.mode() & 0o022 != 0 {
        return Err(Error::blocked("Untrusted /run directory"));
    }
    let path = Path::new("/run/sshd");
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.is_dir() || meta.uid() != 0 {
                return Err(Error::blocked(
                    "/run/sshd exists and is not a root-owned directory",
                ));
            }
            return Ok(());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    match fs::DirBuilder::new().mode(0o755).create(path) {
        Ok(()) => {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(path)?;
            if !meta.is_dir() || meta.uid() != 0 {
                return Err(Error::blocked(
                    "/run/sshd exists and is not a root-owned directory",
                ));
            }
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

fn validate_sshd(ctx: &Context<'_>, warnings: &mut Vec<String>) -> AppResult<()> {
    if !process::available("sshd") {
        return Ok(());
    }
    let result = process::run("sshd", &["-t"], READ_TIMEOUT)?;
    if result.success {
        return Ok(());
    }
    if !crate::is_root() && ctx.dry_run && unreadable_sshd_hostkeys(&result.stderr) {
        warnings.push(
            "Skipped sshd -t host-key check during unprivileged preview; run with sudo to verify sshd_config and host keys".into(),
        );
        return Ok(());
    }
    let socket_ready = unit_active_state("ssh.socket").as_deref() == Some("active")
        || enabled_at_boot("ssh.socket");
    let service_inactive = unit_active_state("ssh.service").as_deref() == Some("inactive");
    match sshd_fallback(
        &result.stderr,
        socket_ready,
        service_inactive,
        ctx.dry_run,
        crate::is_root(),
    ) {
        SshdFallback::WarnDryRun => {
            warnings.push(
                "Skipped sshd -t validation because /run/sshd is absent while ssh.socket is waiting for connections; apply mode creates /run/sshd to validate sshd_config".into(),
            );
            Ok(())
        }
        SshdFallback::CreateAndRetry => {
            ensure_run_sshd()?;
            let retry = process::run("sshd", &["-t"], READ_TIMEOUT)?;
            if retry.success {
                Ok(())
            } else {
                Err(error_with_stderr(
                    Outcome::Blocked,
                    "sshd configuration failed validation",
                    &retry.stderr,
                ))
            }
        }
        SshdFallback::Fail => Err(error_with_stderr(
            Outcome::Blocked,
            "sshd configuration failed validation",
            &result.stderr,
        )),
    }
}

fn has_unit_suffix(unit: &str) -> bool {
    const SUFFIXES: &[&str] = &[
        ".service",
        ".socket",
        ".timer",
        ".target",
        ".mount",
        ".path",
        ".slice",
        ".scope",
        ".swap",
        ".automount",
        ".device",
    ];
    SUFFIXES.iter().any(|suffix| unit.ends_with(suffix))
}

pub fn reboot_safety(ctx: &Context<'_>) -> AppResult<Vec<String>> {
    if !ctx.host.systemd {
        return Err(Error::blocked("Reboot requires a running systemd host"));
    }
    let mut warnings = Vec::new();
    check_power(ctx, &mut warnings)?;
    luks::reboot_safety(ctx)?;
    reboot_clock_safety(ctx)?;
    for service in &ctx.config.reboot.watch_services {
        if !valid_unit(service) {
            return Err(Error::invalid(
                "reboot.watch_services contains an invalid systemd unit name",
            ));
        }
        if !enabled_at_boot(service)
            && (has_unit_suffix(service) || !enabled_at_boot(&format!("{service}.socket")))
        {
            return Err(Error::blocked(format!("{service} is not enabled at boot")));
        }
    }
    for (user, units) in &ctx.config.reboot.watch_user_services {
        if !valid_username(user) {
            return Err(Error::invalid(
                "reboot.watch_user_services contains an invalid Linux username",
            ));
        }
        if units.is_empty() {
            continue;
        }
        if lookup_user(user).is_none() {
            return Err(Error::blocked(format!(
                "Watched user {user} does not exist"
            )));
        }
        if command_text(
            "loginctl",
            &["show-user", "-p", "Linger", "--value", "--", user],
        )
        .as_deref()
            != Some("yes")
        {
            return Err(Error::blocked(format!(
                "User {user} does not have systemd lingering enabled (enable with sudo loginctl enable-linger {user})"
            )));
        }
        for unit in units {
            if !valid_unit(unit) {
                return Err(Error::invalid(
                    "reboot.watch_user_services contains an invalid systemd unit name",
                ));
            }
            if !user_enabled_at_boot(user, unit)
                && (has_unit_suffix(unit) || !user_enabled_at_boot(user, &format!("{unit}.socket")))
            {
                return Err(Error::blocked(format!(
                    "User service {user}/{unit} is not enabled at boot"
                )));
            }
        }
    }
    validate_sshd(ctx, &mut warnings)?;
    Ok(warnings)
}

fn enabled_at_boot(unit: &str) -> bool {
    let state = command_text("systemctl", &["is-enabled", "--", unit]);
    match state.as_deref() {
        Some("enabled" | "generated" | "static") => true,
        Some("alias") => matches!(
            command_text("systemctl", &["show", "-p", "Id", "--value", "--", unit])
                .filter(|id| id != unit && valid_unit(id))
                .and_then(|id| command_text("systemctl", &["is-enabled", "--", &id]))
                .as_deref(),
            Some("enabled" | "generated" | "static")
        ),
        _ => false,
    }
}

fn user_enabled_at_boot(user: &str, unit: &str) -> bool {
    let machine = format!("{user}@.host");
    let state = command_text(
        "systemctl",
        &["--machine", &machine, "--user", "is-enabled", "--", unit],
    );
    match state.as_deref() {
        Some("enabled" | "generated" | "static") => true,
        Some("alias") => matches!(
            command_text(
                "systemctl",
                &[
                    "--machine",
                    &machine,
                    "--user",
                    "show",
                    "-p",
                    "Id",
                    "--value",
                    "--",
                    unit,
                ],
            )
            .filter(|id| id != unit && valid_unit(id))
            .and_then(|id| {
                command_text(
                    "systemctl",
                    &["--machine", &machine, "--user", "is-enabled", "--", &id],
                )
            })
            .as_deref(),
            Some("enabled" | "generated" | "static")
        ),
        _ => false,
    }
}

fn user_unit_active(user: &str, unit: &str) -> bool {
    let machine = format!("{user}@.host");
    command_text(
        "systemctl",
        &["--machine", &machine, "--user", "is-active", "--", unit],
    )
    .is_some_and(|state| state == "active")
}

pub(crate) fn valid_unit(unit: &str) -> bool {
    !unit.is_empty()
        && !unit.starts_with('-')
        && unit
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-:@".contains(&b))
}

pub(crate) fn detect_watchable_services(systemd: bool) -> Vec<String> {
    if !systemd {
        return vec!["ssh".into()];
    }
    let mut found = Vec::new();
    for candidate in ["ssh", "tailscaled", "NetworkManager", "systemd-networkd"] {
        let enabled = enabled_at_boot(candidate)
            || (!has_unit_suffix(candidate) && enabled_at_boot(&format!("{candidate}.socket")));
        if enabled {
            found.push(candidate.to_owned());
        }
    }
    if let Some(output) = command_text(
        "systemctl",
        &[
            "list-units",
            "--type=service",
            "--state=active",
            "--no-legend",
            "--no-pager",
            "wg-quick@*.service",
        ],
    ) {
        for line in output.lines() {
            if let Some(unit) = line.split_whitespace().next()
                && valid_unit(unit)
                && enabled_at_boot(unit)
                && !found.iter().any(|existing| existing == unit)
            {
                found.push(unit.to_owned());
            }
        }
    }
    if found.is_empty() {
        found.push("ssh".into());
    }
    found
}

pub fn verify(ctx: &Context<'_>, expected: Option<&str>) -> AppResult<Report> {
    if let Some(expected) = expected
        && expected != ctx.host.kernel
    {
        return Err(Error::failed(format!(
            "Booted {}, expected {expected}",
            ctx.host.kernel
        )));
    }
    clock_safety(ctx, Duration::from_secs(60)).map_err(|err| {
        if process::interrupted() {
            err
        } else {
            Error::failed("Clock never synchronized after reboot")
        }
    })?;
    network_safety(ctx, Duration::from_secs(120)).map_err(|err| {
        if process::interrupted() {
            err
        } else {
            Error::failed("Required network endpoints did not recover after reboot")
        }
    })?;
    for service in &ctx.config.reboot.watch_services {
        if !valid_unit(service) {
            return Err(Error::invalid(
                "reboot.watch_services contains an invalid systemd unit name",
            ));
        }
        let active = |unit: &str| {
            command_text("systemctl", &["is-active", "--", unit])
                .is_some_and(|state| state == "active")
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if process::interrupted() {
                return Err(Error::failed("Foreman was interrupted"));
            }
            if active(service)
                || (!has_unit_suffix(service) && active(&format!("{service}.socket")))
            {
                break;
            }
            if Instant::now() >= deadline {
                return Err(Error::failed(format!("{service} is inactive after reboot")));
            }
            thread::sleep(
                Duration::from_secs(2).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
    for (user, units) in &ctx.config.reboot.watch_user_services {
        if !valid_username(user) {
            return Err(Error::invalid(
                "reboot.watch_user_services contains an invalid Linux username",
            ));
        }
        for unit in units {
            if !valid_unit(unit) {
                return Err(Error::invalid(
                    "reboot.watch_user_services contains an invalid systemd unit name",
                ));
            }
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                if process::interrupted() {
                    return Err(Error::failed("Foreman was interrupted"));
                }
                let active = user_unit_active(user, unit)
                    || (!has_unit_suffix(unit)
                        && user_unit_active(user, &format!("{unit}.socket")));
                if active {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(Error::failed(format!(
                        "User service {user}/{unit} is inactive after reboot"
                    )));
                }
                thread::sleep(
                    Duration::from_secs(2).min(deadline.saturating_duration_since(Instant::now())),
                );
            }
        }
    }
    Ok(Report::new(
        Outcome::Completed,
        format!("Verified boot of {}", ctx.host.kernel),
    ))
}

#[derive(Debug, Serialize)]
struct Filesystem {
    path: String,
    #[serde(skip)]
    device: u64,
    total_bytes: u64,
    free_bytes: u64,
    used_bytes: u64,
    used_percent: u64,
    inode_count: Option<u64>,
    free_inodes: Option<u64>,
    inode_used_percent: Option<u64>,
}

fn usage_percent(used: u64, available: u64) -> u64 {
    let total = u128::from(used) + u128::from(available);
    if total == 0 {
        0
    } else {
        (u128::from(used) * 100).div_ceil(total) as u64
    }
}

#[allow(clippy::unnecessary_cast)]
fn filesystem(path: &str) -> AppResult<Filesystem> {
    let filename = CString::new(Path::new(path).as_os_str().as_bytes())
        .map_err(|_| Error::invalid("Disk path contains a null byte"))?;
    let device = fs::metadata(path)
        .map_err(|err| Error::failed(format!("Cannot read filesystem for {path}: {err}")))?
        .dev();
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // statvfs initializes the structure only on success.
    if unsafe { libc::statvfs(filename.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(Error::failed(format!(
            "Cannot measure {path}: {}",
            std::io::Error::last_os_error()
        )));
    }
    let stats = unsafe { stats.assume_init() };
    let block_size = if stats.f_frsize > 0 {
        stats.f_frsize as u64
    } else {
        (stats.f_bsize as u64).max(1)
    };
    let total_bytes = (stats.f_blocks as u64).saturating_mul(block_size);
    let used_bytes =
        (stats.f_blocks.saturating_sub(stats.f_bfree) as u64).saturating_mul(block_size);
    let free_bytes = (stats.f_bavail as u64).saturating_mul(block_size);
    let inodes_supported =
        stats.f_files > 0 && stats.f_ffree <= stats.f_files && stats.f_favail <= stats.f_files;
    let inode_count = inodes_supported.then_some(stats.f_files as u64);
    let free_inodes = inodes_supported.then_some(stats.f_favail as u64);
    let inode_used_percent = free_inodes
        .map(|free| usage_percent(stats.f_files.saturating_sub(stats.f_ffree) as u64, free));
    Ok(Filesystem {
        path: path.into(),
        device,
        total_bytes,
        free_bytes,
        used_bytes,
        used_percent: usage_percent(used_bytes, free_bytes),
        inode_count,
        free_inodes,
        inode_used_percent,
    })
}

fn enforce_space(path: &str, space: Filesystem, required: u64) -> AppResult<()> {
    if space.free_bytes < required {
        return Err(Error::blocked(format!(
            "{path} has {} MiB free, needs {} MiB",
            space.free_bytes / MIB,
            required.div_ceil(MIB)
        )));
    }
    if space.free_inodes == Some(0) {
        return Err(Error::blocked(format!("{path} has no free inodes")));
    }
    Ok(())
}

pub fn disk_live(ctx: &Context<'_>) -> AppResult<Report> {
    disk_report(ctx, false)
}

pub fn disk(ctx: &Context<'_>) -> AppResult<Report> {
    disk_report(ctx, true)
}

fn disk_report(ctx: &Context<'_>, measure_consumers: bool) -> AppResult<Report> {
    let settings = &ctx.config.disk;
    let mut paths = settings.paths.clone();
    if settings.paths == crate::config::DiskConfig::default().paths
        && let Ok(root) = filesystem("/")
    {
        for mount in BOOT_MOUNTS {
            if Path::new(mount).is_dir()
                && !paths.iter().any(|existing| existing == mount)
                && let Ok(fs) = filesystem(mount)
                && fs.device != root.device
            {
                paths.push((*mount).to_owned());
            }
        }
    }
    if ctx.module_enabled("docker")
        && process::available("docker")
        && let Some(path) = command_text("docker", &["info", "--format", "{{.DockerRootDir}}"])
        && Path::new(&path).is_absolute()
    {
        paths.push(path);
    }
    let mut seen = BTreeSet::new();
    let mut rows = Vec::new();
    let mut warnings = Vec::new();
    for path in paths {
        match filesystem(&path) {
            Ok(row) if seen.insert(row.device) => {
                for (resource, percent) in [
                    ("space", Some(row.used_percent)),
                    ("inodes", row.inode_used_percent),
                ] {
                    if let Some(percent) =
                        percent.filter(|percent| *percent >= settings.warn_percent)
                    {
                        let severity = if percent >= settings.critical_percent {
                            "critical"
                        } else {
                            "warning"
                        };
                        warnings.push(format!(
                            "{} {resource} usage is {percent}% ({severity})",
                            row.path
                        ));
                    }
                }
                rows.push(row);
            }
            Err(_) if path != BOOT || Path::new(BOOT).exists() => {
                warnings.push(format!("Cannot measure filesystem at {path}"));
            }
            _ => {}
        }
    }
    let mut consumers = Vec::new();
    if measure_consumers {
        let deadline = Instant::now() + Duration::from_secs(180);
        for path in &settings.consumers {
            if !Path::new(path).exists() {
                continue;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                warnings.push("Directory measurement deadline reached".into());
                break;
            }
            let result = process::run(
                "du",
                &["-sxk", "--", path],
                remaining.min(Duration::from_secs(60)),
            );
            if let Ok(result) = result {
                if let Some(kib) = result
                    .stdout
                    .split_whitespace()
                    .next()
                    .and_then(|value| value.parse::<u64>().ok())
                {
                    consumers.push((path, kib.saturating_mul(1024)));
                }
                if !result.success {
                    warnings.push(format!(
                        "Directory measurement for {path} may be incomplete"
                    ));
                }
            } else {
                warnings.push(format!("Cannot measure directory {path}"));
            }
        }
        consumers.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    }
    let summary = if rows.is_empty() {
        "No readable filesystems".into()
    } else {
        rows.iter()
            .map(|row| format!("{} {}% full", row.path, row.used_percent))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut report = Report::new(Outcome::Completed, summary).detail(serde_json::json!({
        "filesystems": rows,
        "consumers": consumers.into_iter().map(|(path, bytes)| serde_json::json!({"path": path, "bytes": bytes})).collect::<Vec<_>>()
    }));
    report.warnings = warnings;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_repository_credentials_and_handles_custom_ports() {
        assert_eq!(
            endpoint("user:password@[2001:db8::1]:8000/mirror", 443),
            Some(Endpoint {
                host: "2001:db8::1".into(),
                port: 8000
            })
        );
        assert_eq!(
            endpoint("2001:db8::1", 443),
            Some(Endpoint {
                host: "2001:db8::1".into(),
                port: 443
            })
        );
        assert!(endpoint("bad:host:80", 443).is_none());
        assert!(endpoint("[not-ipv6]:443", 443).is_none());
        assert!(endpoint("-bad.example", 443).is_none());
        assert!(endpoint("example.net:0", 443).is_none());
    }

    #[test]
    fn redacts_query_and_fragment_secrets_without_slash() {
        assert_eq!(
            redact_urls("https://user:pass@hooks.example?token=secret#frag"),
            "https://hooks.example"
        );
        assert_eq!(
            redact_urls("https://hooks.example#secret"),
            "https://hooks.example"
        );
    }

    #[test]
    fn detects_standard_systemd_unit_suffixes() {
        assert!(has_unit_suffix("ssh.service"));
        assert!(has_unit_suffix("ssh.socket"));
        assert!(!has_unit_suffix("ssh"));
        assert!(!has_unit_suffix("nginx-1.24"));
        assert!(!has_unit_suffix("org.cups.cupsd"));
    }

    #[test]
    fn inode_pressure_is_rounded_up_and_handles_overflow() {
        assert_eq!(usage_percent(849, 151), 85);
        assert_eq!(usage_percent(u64::MAX, u64::MAX), 50);
        assert_eq!(usage_percent(0, 0), 0);
    }

    #[test]
    fn sshd_privsep_fallback_respects_socket_activation_and_dry_run() {
        let missing = "Missing privilege separation directory: /run/sshd\n";
        assert_eq!(
            sshd_fallback(missing, true, true, false, true),
            SshdFallback::CreateAndRetry
        );
        assert_eq!(
            sshd_fallback(missing, true, true, true, true),
            SshdFallback::WarnDryRun
        );
        assert_eq!(
            sshd_fallback(missing, true, true, false, false),
            SshdFallback::WarnDryRun
        );
        assert_eq!(
            sshd_fallback(missing, false, true, false, true),
            SshdFallback::Fail
        );
        assert_eq!(
            sshd_fallback(missing, true, false, false, true),
            SshdFallback::Fail
        );
        assert_eq!(
            sshd_fallback(
                "/etc/ssh/sshd_config line 4: Bad configuration option",
                true,
                true,
                false,
                true
            ),
            SshdFallback::Fail
        );
    }

    #[test]
    fn stderr_tail_caps_lines_redacts_urls_and_attaches_to_reports() {
        let raw = (1..=12)
            .map(|i| format!("line {i} https://user:secret@mirror.example/private/path?token=1"))
            .collect::<Vec<_>>()
            .join("\n");
        let raw = format!("\n\x1b[31m{raw}\x1b[0m\n   \n");
        let error = error_with_stderr(
            Outcome::Failed,
            "APT kernel purge failed. Review /var/log/apt/term.log.",
            &raw,
        );
        assert!(error.message.starts_with(
            "APT kernel purge failed. Review /var/log/apt/term.log. line 12 https://mirror.example"
        ));
        assert!(!error.message.contains("secret"));
        assert!(!error.message.contains("token"));
        let report = Report::from_result(Err(error));
        let lines = report.details["stderr"].as_array().unwrap();
        assert_eq!(lines.len(), STDERR_TAIL_LINES);
        assert_eq!(lines[0], "line 5 https://mirror.example");
        assert_eq!(lines[7], "line 12 https://mirror.example");
    }

    #[test]
    fn detects_ubuntu_debian_and_pi_profiles_from_os_release() {
        let ubuntu = BTreeMap::from([("ID", "ubuntu"), ("ID_LIKE", "debian")]);
        assert_eq!(detect_profile(true, &ubuntu, None, false), "ubuntu");
        let derivative = BTreeMap::from([("ID", "linuxmint"), ("ID_LIKE", "ubuntu debian")]);
        assert_eq!(detect_profile(true, &derivative, None, false), "ubuntu");
        let debian = BTreeMap::from([("ID", "debian")]);
        assert_eq!(detect_profile(true, &debian, None, false), "debian");
        let pi = BTreeMap::from([("ID", "debian"), ("PRETTY_NAME", "Debian GNU/Linux")]);
        assert_eq!(
            detect_profile(true, &pi, Some("Raspberry Pi 5 Model B"), true),
            "raspberry-pi-os"
        );
        let other = BTreeMap::from([("ID", "fedora")]);
        assert_eq!(detect_profile(true, &other, None, false), "linux");
        assert_eq!(detect_profile(false, &ubuntu, None, false), "unsupported");
    }

    #[test]
    fn validates_usernames_and_looks_up_root() {
        assert!(valid_username("chromebook"));
        assert!(valid_username("_service-1"));
        assert!(!valid_username(""));
        assert!(!valid_username("-bad"));
        assert!(!valid_username("Alice"));
        assert!(!valid_username("a@b"));
        let root = lookup_user("root").unwrap();
        assert_eq!(root.uid, 0);
        assert!(lookup_user("foreman-no-such-user-999").is_none());
    }
}
