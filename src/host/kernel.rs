use super::apt;
use crate::{AppResult, Context, Error, Outcome, Report, process};
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::LazyLock,
    time::Duration,
};

static RELEASE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([0-9]+(?:\.[0-9]+)+(?:[-+](?:rpt[0-9]*|(?:0\.)?deb[0-9]+(?:\.[0-9]+)*|bpo|[0-9]+))*)[-+]([a-zA-Z][a-zA-Z0-9.+-]*)$")
        .expect("valid kernel release expression")
});
static RELEASE_686: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([0-9]+(?:\.[0-9]+)+(?:[-+](?:rpt[0-9]*|(?:0\.)?deb[0-9]+(?:\.[0-9]+)*|bpo|[0-9]+))*)[-+](686(?:-pae)?)$")
        .expect("valid 686 kernel release expression")
});

#[derive(Debug, Eq, PartialEq)]
struct Release<'a> {
    name: &'a str,
    base: &'a str,
    flavour: &'a str,
}

impl<'a> Release<'a> {
    fn parse(name: &'a str) -> Option<Self> {
        let fields = RELEASE_686
            .captures(name)
            .or_else(|| RELEASE.captures(name))?;
        Some(Self {
            name,
            base: fields.get(1)?.as_str(),
            flavour: fields.get(2)?.as_str(),
        })
    }
}

fn newer<'a>(current: &'a str, installed: impl Iterator<Item = &'a str>) -> Option<Release<'a>> {
    let running = Release::parse(current)?;
    installed
        .filter_map(Release::parse)
        .filter(|release| release.flavour == running.flavour)
        .max_by(|left, right| apt::debian_version_cmp(left.base, right.base))
}

fn has_boot_vmlinuz() -> bool {
    fs::read_dir("/boot").ok().is_some_and(|entries| {
        entries
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("vmlinuz-"))
    })
}

pub(super) fn newest_bootable(running: &str) -> Option<String> {
    let modules = fs::read_dir("/lib/modules").ok()?;
    let require_vmlinuz = has_boot_vmlinuz();
    let installed: Vec<_> = modules
        .flatten()
        .filter(|entry| {
            let path = entry.path();
            path.join("modules.builtin").is_file() || path.join("modules.dep").is_file()
        })
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|ver| {
            !require_vmlinuz
                || ver == running
                || Path::new(&format!("/boot/vmlinuz-{ver}")).is_file()
                || Path::new(&format!("/boot/vmlinuz-{ver}-unsigned")).is_file()
        })
        .collect();
    newer(
        running,
        installed
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(running)),
    )
    .map(|release| release.name.into())
}

fn inventory() -> AppResult<BTreeMap<String, bool>> {
    let result = process::run(
        "dpkg-query",
        &["-W", "-f", "${db:Status-Abbrev}\t${Package}\n"],
        Duration::from_secs(60),
    )?;
    if !result.success {
        return Err(Error::blocked("Cannot determine installed kernel packages"));
    }
    let mut packages = BTreeMap::new();
    for line in result.stdout.lines() {
        let (status, package) = line
            .split_once('\t')
            .ok_or_else(|| Error::blocked("Unrecognized dpkg kernel inventory"))?;
        if package.starts_with("linux-") && matches!(status.trim_end(), "ii" | "hi") {
            packages.insert(package.to_owned(), status.starts_with('h'));
        }
    }
    Ok(packages)
}

fn installed_release(package: &str) -> Option<Release<'_>> {
    let rest = package.strip_prefix("linux-image-")?;
    let trimmed = rest
        .strip_prefix("unsigned-")
        .or_else(|| rest.strip_suffix("-unsigned"))
        .unwrap_or(rest);
    Release::parse(trimmed)
}

pub(super) fn image_release_name(package: &str) -> Option<&str> {
    installed_release(package).map(|release| release.name)
}

pub(super) fn versioned_image(package: &str) -> bool {
    installed_release(package).is_some()
}

fn removal_targets(
    packages: &BTreeMap<String, bool>,
    releases: &[Release<'_>],
    kept: &BTreeSet<&str>,
    ubuntu: bool,
) -> Vec<String> {
    let kept_bases: BTreeSet<_> = releases
        .iter()
        .filter(|release| kept.contains(release.name))
        .map(|release| release.base)
        .collect();
    let mut possible = BTreeSet::new();
    for release in releases
        .iter()
        .filter(|release| !kept.contains(release.name))
    {
        for kind in ["image", "headers", "modules", "modules-extra"] {
            possible.insert(format!("linux-{kind}-{}", release.name));
        }
        possible.insert(format!("linux-image-{}-unsigned", release.name));
        possible.insert(format!("linux-image-unsigned-{}", release.name));
        if ubuntu {
            possible.insert(format!("linux-tools-{}", release.name));
        }
        if !kept_bases.contains(release.base) {
            possible.extend([
                format!("linux-headers-{}-common", release.base),
                format!("linux-headers-{}-common-rpi", release.base),
                format!("linux-kbuild-{}", release.base),
            ]);
            if ubuntu {
                possible.extend([
                    format!("linux-headers-{}", release.base),
                    format!("linux-tools-{}", release.base),
                ]);
            }
        }
    }
    possible
        .into_iter()
        .filter(|package| packages.get(package) == Some(&false))
        .collect()
}

fn retained<'a>(
    packages: &BTreeMap<String, bool>,
    releases: &[Release<'a>],
    running: &'a str,
    keep_previous: usize,
    ubuntu: bool,
    protected: &[String],
) -> BTreeSet<&'a str> {
    let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for release in releases {
        groups.entry(release.flavour).or_default().push(release);
    }
    let mut kept = BTreeSet::from([running]);
    for mut group in groups.into_values() {
        group.sort_by(|left, right| apt::debian_version_cmp(right.base, left.base));
        group.dedup_by_key(|release| release.name);
        kept.extend(
            group
                .into_iter()
                .take(keep_previous.saturating_add(1))
                .map(|release| release.name),
        );
    }
    let pinned = |pkg: &str| packages.get(pkg) == Some(&true) || protected.iter().any(|p| p == pkg);
    for release in releases {
        let held_release = ["image", "headers", "modules", "modules-extra"]
            .iter()
            .any(|kind| pinned(&format!("linux-{kind}-{}", release.name)))
            || pinned(&format!("linux-image-{}-unsigned", release.name))
            || pinned(&format!("linux-image-unsigned-{}", release.name))
            || (ubuntu && pinned(&format!("linux-tools-{}", release.name)));
        if held_release {
            kept.insert(release.name);
        }
    }
    kept
}

pub fn kernels(ctx: &Context<'_>) -> AppResult<Report> {
    let settings = &ctx.config.kernels;
    if !settings.remove_old {
        return Ok(Report::new(Outcome::Skipped, "Kernel cleanup is disabled"));
    }
    if !ctx.host.is_debian() {
        return Err(Error::blocked("No kernel cleanup provider is active"));
    }
    let running = ctx.host.kernel.as_str();
    if super::reboot_status(ctx).needed {
        return Ok(Report::new(
            Outcome::Skipped,
            "Kernel cleanup is deferred while a reboot is required",
        ));
    }
    let packages = inventory()?;
    let releases: Vec<_> = packages
        .keys()
        .filter_map(|name| installed_release(name))
        .collect();
    if !releases.iter().any(|release| release.name == running) {
        return Ok(Report::new(
            Outcome::Skipped,
            format!("Running kernel {running} is outside the packaged kernel inventory"),
        ));
    }
    if newer(running, releases.iter().map(|release| release.name))
        .is_none_or(|release| release.name != running)
    {
        return Ok(Report::new(
            Outcome::Skipped,
            "Kernel cleanup is deferred until the newest kernel of the running flavour has booted",
        ));
    }
    if !Path::new("/lib/modules").join(running).is_dir() {
        return Err(Error::blocked(
            "Cannot verify the running kernel module directory",
        ));
    }
    let ubuntu = super::ubuntu_profile(ctx);
    let kept = retained(
        &packages,
        &releases,
        running,
        settings.keep_previous,
        ubuntu,
        &ctx.config.apt.protected_packages,
    );
    let mut targets = removal_targets(&packages, &releases, &kept, ubuntu);
    targets.retain(|package| !ctx.config.apt.protected_packages.contains(package));
    if targets.is_empty() {
        return Ok(
            Report::new(Outcome::Unchanged, "No old kernel packages to remove")
                .detail(serde_json::json!({"retained": kept})),
        );
    }
    apt::guarded_purge(&targets, ctx)?;
    let verb = if ctx.dry_run {
        "Would remove"
    } else {
        "Removed"
    };
    Ok(Report::new(
        Outcome::Completed,
        format!("{verb} {} old kernel packages", targets.len()),
    )
    .detail(serde_json::json!({"retained": kept, "packages": targets})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_running_and_latest_pi_kernels_of_each_flavour_and_retains_shared_files() {
        let packages: BTreeMap<_, _> = [
            ("linux-image-6.12.42+rpt-rpi-2712", false),
            ("linux-image-6.12.41+rpt-rpi-2712", false),
            ("linux-image-6.12.40+rpt-rpi-2712", true),
            ("linux-image-6.12.41+rpt-rpi-v8", false),
            ("linux-image-rpi-v8", false),
            ("linux-headers-6.12.41+rpt-common-rpi", false),
            ("linux-headers-6.12.41+rpt-rpi-2712", false),
        ]
        .into_iter()
        .map(|(name, held)| (name.to_owned(), held))
        .collect();
        let running = "6.12.42+rpt-rpi-2712";
        let releases: Vec<_> = packages
            .keys()
            .filter_map(|name| installed_release(name))
            .collect();
        let kept = retained(&packages, &releases, running, 0, false, &[]);
        assert!(kept.contains("6.12.40+rpt-rpi-2712"));
        assert!(kept.contains("6.12.41+rpt-rpi-v8"));
        assert_eq!(
            removal_targets(&packages, &releases, &kept, false),
            [
                "linux-headers-6.12.41+rpt-rpi-2712",
                "linux-image-6.12.41+rpt-rpi-2712"
            ]
        );
    }

    #[test]
    fn chooses_the_newest_release_in_the_running_debian_flavour() {
        let releases = ["6.1.0-30-arm64", "6.1.0-3-arm64", "6.1.0-40-cloud-arm64"];
        assert_eq!(
            newer("6.1.0-3-arm64", releases.into_iter()).unwrap().name,
            "6.1.0-30-arm64"
        );
        // Backports ABI and 686-pae flavours parse accurately.
        let bpo = Release::parse("6.1.0-0.deb11.21-amd64").unwrap();
        assert_eq!(bpo.base, "6.1.0-0.deb11.21");
        assert_eq!(bpo.flavour, "amd64");
        let pae = Release::parse("6.1.0-30-686-pae").unwrap();
        assert_eq!(pae.base, "6.1.0-30");
        assert_eq!(pae.flavour, "686-pae");
    }

    #[test]
    fn removes_ubuntu_headers_and_tools_while_preserving_shared_bases() {
        let packages: BTreeMap<_, _> = [
            ("linux-image-6.8.0-51-generic", false),
            ("linux-headers-6.8.0-51", false),
            ("linux-headers-6.8.0-51-generic", false),
            ("linux-tools-6.8.0-51", false),
            ("linux-tools-6.8.0-51-generic", false),
            ("linux-image-6.8.0-50-generic", false),
            ("linux-headers-6.8.0-50", false),
            ("linux-headers-6.8.0-50-generic", false),
            ("linux-image-6.8.0-50-lowlatency", false),
            ("linux-headers-6.8.0-50-lowlatency", false),
            ("linux-tools-6.8.0-50", false),
            ("linux-tools-6.8.0-50-generic", false),
            ("linux-image-6.8.0-49-generic", false),
            ("linux-modules-6.8.0-49-generic", false),
            ("linux-modules-extra-6.8.0-49-generic", false),
            ("linux-headers-6.8.0-49", false),
            ("linux-headers-6.8.0-49-generic", false),
            ("linux-tools-6.8.0-49", false),
            ("linux-tools-6.8.0-49-generic", false),
            ("linux-image-6.8.0-48-generic", false),
            ("linux-tools-6.8.0-48", false),
            ("linux-tools-6.8.0-48-generic", true),
        ]
        .into_iter()
        .map(|(name, held)| (name.to_owned(), held))
        .collect();
        let running = "6.8.0-51-generic";
        let releases: Vec<_> = packages
            .keys()
            .filter_map(|name| installed_release(name))
            .collect();
        let kept = retained(&packages, &releases, running, 0, true, &[]);
        // 6.8.0-50-lowlatency is the latest of its flavour, so base 6.8.0-50 stays shared.
        assert!(kept.contains("6.8.0-50-lowlatency"));
        // 6.8.0-48-generic has a held linux-tools package, so the release is retained.
        assert!(kept.contains("6.8.0-48-generic"));
        assert_eq!(
            removal_targets(&packages, &releases, &kept, true),
            [
                "linux-headers-6.8.0-49",
                "linux-headers-6.8.0-49-generic",
                "linux-headers-6.8.0-50-generic",
                "linux-image-6.8.0-49-generic",
                "linux-image-6.8.0-50-generic",
                "linux-modules-6.8.0-49-generic",
                "linux-modules-extra-6.8.0-49-generic",
                "linux-tools-6.8.0-49",
                "linux-tools-6.8.0-49-generic",
                "linux-tools-6.8.0-50-generic",
            ]
        );
        // With the ubuntu overlay disabled, Ubuntu-only header/tools packages are left untouched.
        let debian_targets = removal_targets(&packages, &releases, &kept, false);
        assert!(!debian_targets.iter().any(|p| p == "linux-headers-6.8.0-49"));
        assert!(!debian_targets.iter().any(|p| p.starts_with("linux-tools-")));

        // Protecting one package in a release retains the entire release atomically.
        let protected = vec!["linux-image-6.8.0-49-generic".to_owned()];
        let kept_protected = retained(&packages, &releases, running, 0, true, &protected);
        assert!(kept_protected.contains("6.8.0-49-generic"));
        let targets_protected = removal_targets(&packages, &releases, &kept_protected, true);
        assert!(!targets_protected.iter().any(|p| p.contains("6.8.0-49")));
    }

    #[test]
    fn recognizes_both_debian_and_ubuntu_unsigned_kernel_images() {
        assert_eq!(
            image_release_name("linux-image-unsigned-6.8.0-51-generic"),
            Some("6.8.0-51-generic")
        );
        assert_eq!(
            image_release_name("linux-image-6.1.0-30-amd64-unsigned"),
            Some("6.1.0-30-amd64")
        );
        assert_eq!(image_release_name("linux-image-generic"), None);
    }
}
