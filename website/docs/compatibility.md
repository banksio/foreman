---
title: Compatibility and host profiles
description: Supported package architectures and bundled host profiles.
---

## Compatibility matrix

| Operating system | Architectures | Package | Host profile | Coverage |
| --- | --- | --- | --- | --- |
| Debian 12 (Bookworm) with systemd | `amd64`, `arm64` | Yes | `debian` | Release CI builds and exercises package installation and removal on both architectures. |
| Debian 13 (Trixie) with systemd | `amd64`, `arm64` | Yes | `debian` | Supported target for the Debian 12-built package. |
| Ubuntu 24.04 LTS (Noble) with systemd | `amd64`, `arm64` | Yes | `ubuntu` | Supported target with the `ubuntu` overlay on `debian`, `ssh.socket` validation, phased-update reporting, and `needrestart` list mode by default. |
| Raspberry Pi OS Lite 64-bit (Bookworm or Trixie) on Raspberry Pi 5 | `arm64` | Yes | `raspberry-pi-os` | Target for Pi power, firmware and kernel policy. Validate boot continuation on the device before enabling unattended reboots. |
| Other Debian-family distributions with systemd | `amd64`, `arm64` | May install | Usually `debian` or `ubuntu` | Detection is based on `/etc/os-release`. Validate your distribution before enabling scheduled changes. |
| Other Linux distributions | Source build | — | `linux` | Linux observations and disk reporting. APT-based host maintenance requires a Debian-family profile. |
| 32-bit Linux, macOS, and Windows | — | — | — | Outside the published package targets. |

The package is built against Debian 12's glibc baseline. Schedules, managed reboot continuation, and Podman Quadlet maintenance require a running systemd system manager. Docker maintenance requires the local Docker Engine and the Docker Compose plugin; Podman maintenance requires `podman` and systemd Quadlets.

## Bundled profiles and host modules

- **`debian`** combines the shared Linux checks and disk reporting with the Debian APT and kernel providers. systemd features are available when the system manager is running.
- **`ubuntu`** layers Ubuntu-specific APT and kernel behaviour onto `debian`, including phased-update visibility, `needrestart_mode = "list"` by default, and Ubuntu `linux-headers-<base>` / `linux-tools-*` kernel cleanup. Disabling `ubuntu` with `sudo foreman modules disable ubuntu` falls back cleanly to plain `debian` behaviour.
- **`raspberry-pi-os`** layers Pi firmware and power observations onto the Debian profile. It uses the same APT provider. `vcgencmd` must be available for the Pi power check.
- **`luks`** auto-enables when `/etc/crypttab` has active non-`noauto` entries and verifies unattended unlock readiness before reboots.
- **`power`** auto-enables only when a system battery (`type == Battery`) exists under `/sys/class/power_supply/*`, avoiding false blocks on battery-less hardware.
- **`storage-health`** auto-enables when eMMC wear sysfs attributes (`/sys/block/mmcblk*/device/{life_time,pre_eol_info}`) are present, warning at 80%+ wear and blocking at critical end-of-life.
- **`linux`** provides portable Linux host and filesystem observations for a source build. Provider availability depends on the host.
- **`unsupported`** is reported on a non-Linux source build.

Docker and Podman are optional workload modules across Linux profiles (both can run in sequence during `foreman run workloads`). Inspect selection with `foreman modules list`, and inspect the active host profile with `foreman status`.
