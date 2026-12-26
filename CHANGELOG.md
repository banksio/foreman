# Changelog

## 0.7.0

- Generalize `Step::Workloads` so `foreman run workloads` and full maintenance cycles run every active workload provider (`docker`, `podman`, or both in sequence) and combine outcomes, warnings, and details.
- Add the bundled `podman` module (`requires: ["linux", "systemd"]`) for rootful (`/etc/containers/systemd/`) and rootless (`~<user>/.config/containers/systemd/`) Podman Quadlets, executing rootless `podman` and `systemctl --user` strictly as the owning non-root user.
- Support `[podman] mode = "managed"` (explicit enrollment via `foreman podman unit ...`, drift checks, health-only monitoring for `localhost/` local images, rollback holds, and image-ID rollback on restart/health failure) and `[podman] mode = "auto-update"` (delegating pulls and native rollback to `podman auto-update`).
- Add `foreman run podman [--unit ID]`, `foreman podman units [--json]`, `foreman podman unit ...`, `schemas/podman-units-v1.json`, and automatic `/var/lib/containers` and rootless container storage reporting in `foreman run disk` and `foreman status`.

## 0.6.0

- Add the `ubuntu` overlay module on `debian` with Ubuntu detection, phased-update visibility, configurable `[apt] needrestart_mode` (defaulting to `"list"` on Ubuntu), and Ubuntu kernel package cleanup gating.
- Harden Linux and systemd maintenance with automatic `/boot` and `/boot/efi` space and disk monitoring, expanded protected packages (`cryptsetup`, `cryptsetup-initramfs`, `lvm2`, `wpasupplicant`, `wireguard-tools`), `systemd-inhibit` sleep/idle/lid locking across mutating runs, and `[reboot.watch_user_services]` lingering user unit checks.
- Add the auto-detected `luks` module for `/etc/crypttab` package protection and pre-reboot unlock verification (passphrase blocking, TPM2/Clevis/keyfile checks, and custom `keyscript=` with `[luks] require_paths` or `allow_unattended_reboot`).
- Add the auto-detected `power` module for battery-backed hosts (`type == Battery`), enforcing `[power] min_battery_percent` and `allow_on_battery` without false blocks on battery-less hardware.
- Add the auto-detected `storage-health` module with an extensible probe interface and eMMC `life_time` / `pre_eol_info` wear thresholds.

## 0.5.1

- Fix APT progress option ordering so `-o APT::Status-Fd=3` always precedes `--` during guarded kernel purges.
- Handle socket-activated `ssh.socket` hosts when `/run/sshd` is absent during reboot validation, creating it in root apply mode and warning without writes in `--dry-run`.
- Clean up Ubuntu kernel header and tools packages (`linux-headers-<base>`, `linux-tools-<base>`, and `linux-tools-<base>-<flavour>`) while preserving shared bases and held packages.
- Redact URLs and surface a capped `stderr` tail in failure summaries, `--verbose` output, and JSON report details for APT, dpkg, and `sshd -t` failures.

## 0.5.0

- Add unified host update status and opt-in scheduling with Standard and Full policies.
- Guide migration from native automatic updates, verify the handover and provide restoration.

## 0.4.0

- Add guided Docker Compose migration with reviewed hardening, protected inputs, live verification and rollback.
- Default new in-place enrollments to image checks. Existing enrollments keep automatic updates. Managed projects default to automatic updates.
- Report replica health during workload maintenance, surface monitoring events and show mode and health alongside the stack ID.

## 0.3.0

- Adapt human-readable tables and maintenance reports to terminal width, with semantic colours and a `--no-truncate` option. Scripts should consume the unchanged versioned JSON interface.
- Inspect discovered Compose projects by stack ID and filter inventories by enrollment or attention.
- Improve installation guidance, command help, operator documentation and the documentation homepage.

## 0.2.1

- Make the signed standalone build the default and only quick-installer target.
- Add an explicit migration from existing Debian packages that keeps operator configuration and state.

## 0.2.0

- Show live APT download and package application progress in interactive runs.
- Add standalone Linux installs with receipt-based, signed release verification and operator-triggered self-update on amd64 and arm64.

## 0.1.1

- Added an administrator-controlled, per-project exception for user-owned Docker Compose inputs. Foreman warns when the exception is active.

## 0.1.0

- Added the Rust Foreman CLI and bundled host, systemd, and Docker providers.
- Added maintenance previews, saved reboot continuation, and named maintenance schedules.
- Added explicit Compose enrollment, image maintenance, and rollback tracking.
- Added versioned JSON output, webhooks, and scheduled-job heartbeats.
- Added Debian packages for arm64 and amd64, a Bash installer, and a GitHub Pages documentation site.
