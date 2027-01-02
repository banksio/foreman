# Changelog

## 0.7.0

- Add the interactive OOBE setup wizard (`sudo foreman setup` and `foreman setup --dry-run`) with a zero-dependency Clack-style inline timeline renderer (`src/ui/wizard.rs`) supporting arrow-key selection, multi-select checkboxes, live inline validation, masked secret inputs, narrow SSH wrapping, monochrome `NO_COLOR`, and pure-ASCII `TERM=dumb` fallback.
- Support modular *Set up now or Skip for now* onboarding and idempotent section re-entry via `foreman setup host`, `foreman setup schedule`, `foreman setup updates`, `foreman setup docker`, and `foreman setup notifications`.
- Auto-detect enabled critical system services (`ssh`, `wg-quick@*`, `tailscaled`, `NetworkManager`, `systemd-networkd`), conditional Ubuntu `needrestart`, LUKS `keyscript=`, and laptop battery safeguards, window-aligned systemd maintenance schedules, native `unattended-upgrades` handover or acknowledgement, and non-disruptive check-only Docker Compose project enrollment.
- Preserve existing `config.toml` comments and formatting with `toml_edit`, warn on `/etc/foreman/conf.d/*.toml` overrides, store webhook and heartbeat URLs in `0600` files inside `/etc/foreman/secrets` (`0700`), enable `foreman-notify.timer`, and offer an opt-in HTTPS test ping.
- Offer an interactive `/dev/tty` handoff to `sudo foreman setup` at the end of `install.sh` when a terminal is attached, with `--no-setup` for non-interactive automation.

## 0.6.1

- Fix CLI and terminal UX issues: pass `--verbose` through to top-level `Error` rendering, ignore zero-width PTY queries, prevent underflow on very narrow tables, retry guided prompt polling on `SIGWINCH`, clear trailing APT progress characters, show schedule detail examples, display `updates` blockers and restore commands even without a detected engine, and distinguish `migration_pending` from image `recovery_pending`.
- Harden process, systemd, and cycle stability: protect `APT::Status-Fd=3` when standard FDs are closed, avoid re-signaling reaped child PIDs, drain process pipes completely without spurious exit-0 overflow failures, isolate `systemd-inhibit` in its own process group with early startup checks, guard reboot handoff against `SIGTERM` races and bogus cooldown writes, enforce Raspberry Pi and battery power checks across standalone steps and full cycles, and preserve `Outcome::Busy` and reloaded config across scheduled runs.
- Fix host, APT, kernel, LUKS, power, and storage-health edge cases: replace external `nc` probing with native dual-stack TCP probing, redact URL query/fragment secrets, skip `sshd -t` host-key errors during unprivileged `--dry-run`, detect `/etc/os-release` fallback and `static` systemd units, retry `watch_services` after reboot, parse Debian backports/686-pae/unsigned kernel packages and boot space accurately, block interactive TPM2 PIN LUKS tokens while preserving LUKS1+Clevis detection, skip absent battery slots, and warn on reserved or unreadable eMMC health attributes.
- Fix automatic-updates, schedule, updater, and packaging bugs: validate persisted state before upgrades, stage standalone updates and installer binaries safely on `noexec /tmp` hosts, prevent `updates restore` deadlocks and spurious `updates_recovered` alerts during in-progress or busy runs, fix schedule rollback and `reconcile` races, validate `notifications.stale_reboot_days` and `watch_services`, prevent notification retry starvation across channels, and harden Debian `prerm`/`postrm` scripts.
- Fix Docker provider stability and security issues: open Compose inputs with `O_NOFOLLOW | O_NONBLOCK` and strip UTF-8 BOMs in `.env`, parse OCI attestation manifests with null/omitted platform fields, block unenrolling stacks with pending recovery or migration, refresh live health after updates/rollbacks, fix dangling registry image cleanup and expired hold removal, allow `--ignore` for inactive services, audit user-owned regular Compose files and sensitive mount prefixes, and fix managed migration database `--check-only`, bind-mount normalization, `setgid` directory creation, and rollback preview checks.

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
