---
title: Configuration
description: Configure host policy, provider settings, and Foreman data paths.
---

Use `/etc/foreman/config.toml` or a TOML drop-in under `/etc/foreman/conf.d/`. A fresh installation uses built-in defaults. The package includes the example at `/etc/foreman/config.example.toml`. [Example configuration](https://github.com/banksio/foreman/blob/main/config.example.toml)

Foreman reads the main file, then drop-ins in lexical order, then the dedicated module enablement file. Later settings override earlier ones at the key level. Arrays are replaced as a unit. Privileged runs require administrator-controlled inputs.

## Defaults

| Section | Key | Default |
| --- | --- | --- |
| `preflight` | `min_free_mb`, `min_free_boot_mb` | 500 MiB on root and 100 MiB on `/boot/firmware` (on Raspberry Pi OS) plus separate `/boot` and `/boot/efi` mounts when distinct from `/`. The estimated transaction can raise these requirements. |
| `preflight` | `network_hosts`, `require_clock_sync` | Repository checks plus an empty list of extra hosts. Clock sync is required when the host can report it. |
| `apt` | `max_removals`, `protected_packages` | Zero allowed removals and baseline protected packages (including `cryptsetup`, `cryptsetup-initramfs`, `lvm2`, `wpasupplicant`, and `wireguard-tools`). An operator can add protected names. |
| `apt` | `needrestart_mode` | `"auto"`, `"list"`, or `"host"` (maps to `NEEDRESTART_MODE=a`, `l`, or unset). Defaults to `"list"` when the `ubuntu` overlay is active and `"auto"` otherwise. |
| `reboot` | `mode`, `window` | `"auto"` and `"03:00-05:00"` local time. A window can cross midnight. |
| `reboot` | `watch_services`, `cooldown_hours`, `pending_days` | Watch `ssh`, with 24 hours between managed attempts and a seven-day pending cycle lifetime. |
| `reboot` | `watch_user_services` | Per-user map of lingering systemd user units (`[reboot.watch_user_services]`). Drop-ins merge per user without replacing `reboot.watch_services`. |
| `kernels` | `remove_old`, `keep_previous` | Cleanup enabled with the newest and one older kernel per flavour retained. The running kernel remains protected. |
| `luks` | `require_paths`, `allow_unattended_reboot` | Empty path/glob list and `false`. Used by the `luks` module when `/etc/crypttab` has active `keyscript=` entries. Passphrase-only entries always block unattended reboots; TPM2, Clevis, and present static keyfiles are allowed automatically. |
| `power` | `allow_on_battery`, `min_battery_percent` | `true` and `30`. While a system battery is discharging, mutating phases and reboots block below the threshold (or always when `allow_on_battery = false`) and warn at or above it. |
| `compose` | `enabled`, `exclude`, `allow_databases` | Enabled where Docker and Compose are available. Enrollment, exclusions and database opt-ins start empty. |
| `compose` | `managed_root` | Dedicated root-controlled directory, default `/srv/foreman`. Set before migration. Moving the configured root invalidates existing managed paths. |
| `compose` | `registry_config` | Optional absolute path to a root-controlled Docker configuration directory. |
| `compose` | `health_timeout`, `settle`, `boot_settle` | 180 seconds to reach stable health, 15 seconds of observation, and a 60-second Docker boot settle period. |
| `compose` | `prune_dangling`, `prune_tagged_days` | Dangling cleanup enabled for eligible runs. A value of zero disables age-based tagged cleanup. |
| `podman` | `enabled`, `mode` | Enabled where `podman` and `systemd` are available. Mode defaults to `"managed"` (explicit Quadlet enrollment with drift checks and image-ID rollback); `"auto-update"` delegates pulls and rollback to `podman auto-update`. |
| `podman` | `users`, `exclude` | Empty lists. `users` explicitly selects rootless Linux users to inspect and maintain (otherwise lingering users with Quadlets are discovered automatically); `exclude` skips matching `<scope>/<name>` unit IDs. |
| `podman` | `health_timeout`, `settle`, `prune_dangling` | 180 seconds to reach stable health, 15 seconds of settle observation, and dangling image pruning after eligible updates. |
| `disk` | `paths`, `warn_percent`, `critical_percent` | Root, `/boot/firmware` if present, and any separate `/boot` or `/boot/efi` mounts under default paths (plus `/var/lib/containers` and rootless Podman storage when `podman` is active), with thresholds at 85% and 95% for both byte and inode use. |
| `disk` | `consumers` | `/var/cache/apt`, `/var/log`, `/var/lib/docker`, `/home`, `/root`, and `/tmp`, plus active Podman storage directories when present. |
| `maintenance` | `workloads_after_host_failure` | Disabled. |
| `notifications` | credential file paths and `heartbeat_schedule` | Disabled until configured. |
| `notifications` | `stale_reboot_days` | Three days. |

For example, watch lingering user units, require a USB keyfile device before unattended reboots on a LUKS host, configure Podman Quadlet mode, and set a battery floor:

```toml
[apt]
needrestart_mode = "list"

[reboot.watch_user_services]
operator = ["caddy.service"]

[luks]
require_paths = ["/dev/disk/by-id/usb-example-part1"]

[power]
allow_on_battery = true
min_battery_percent = 30

[podman]
mode = "managed"
users = ["operator"]
```

## Data on disk

| Path | Contents |
| --- | --- |
| `/etc/foreman/config.toml`, `/etc/foreman/conf.d/` | Main settings and overrides. |
| `/etc/foreman/modules.toml` | Module enablement. |
| `/etc/foreman/schedules/`, `/etc/foreman/stacks.d/`, `/etc/foreman/podman.d/` | Named jobs, explicit Compose enrollments, and explicit Podman Quadlet enrollments. |
| `/var/lib/foreman/` | Versioned cycle and run records, schedule outcomes, reboot observations, notification state, and Docker/Podman image recovery records. |

Use the CLI for schedule, enrollment and module changes. Keep credentials in individually protected files or container credentials configured under the administrative trust boundary.
