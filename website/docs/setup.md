---
title: Interactive setup
description: Guide a new host through Foreman setup or reconfigure individual sections.
---

`foreman setup` walks through initial host onboarding on an inline timeline in your SSH terminal. It inspects the detected operating system, active modules, running services, schedules, native `unattended-upgrades`, and running Docker Compose projects, then reviews every planned change before writing anything.

## Run full guided setup

```bash
sudo foreman setup
```

To explore the prompts and review the resulting plan without modifying files, secrets, or systemd timers (no root privileges required):

```bash
foreman setup --dry-run
```

During full onboarding, Foreman walks through essentials first (**Host & reboots** and **Recurring schedule**) and asks **Set up now or Skip for now** before optional areas (**Automatic updates**, **Docker Compose**, and **Notifications**). Any skipped section prints its exact command under **Next steps** so you can configure it whenever you are ready.

## Reconfigure one section directly

Re-running `foreman setup` or targeting one section pre-selects your current configuration and saved enrollments so you can adjust a single setting idempotently:

```bash
sudo foreman setup host
sudo foreman setup schedule
sudo foreman setup updates
sudo foreman setup docker
sudo foreman setup notifications
```

| Section | What it configures |
| --- | --- |
| `host` | `[reboot]` mode (`auto` or `never`), maintenance window, `watch_services` (auto-detecting enabled units such as `ssh`, `wg-quick@*`, `tailscaled`, `NetworkManager`, and `systemd-networkd`), and conditional safeguards for Ubuntu (`[apt] needrestart_mode`), custom LUKS keyscripts (`[luks] require_paths`), and laptop batteries (`[power]`). |
| `schedule` | Named recurring systemd timer (`weekly`, `daily`, or custom expression and maintenance step), automatically aligned inside your reboot maintenance window. |
| `updates` | Native `unattended-upgrades` inspection, system acknowledgement, or handover to Foreman under **Standard** or **Full** policy. To undo a handover later, run `sudo foreman updates restore`. |
| `docker` | Non-disruptive **check-only** enrollment for discovered local Compose projects and `[compose] prune_dangling`. To cut an enrolled stack over to Foreman-managed automatic image updates later, run `sudo foreman docker stack migrate ID`. |
| `notifications` | HTTPS webhook alerts and dead-man's-switch schedule heartbeats, protected credential files under `/etc/foreman/secrets/`, `foreman-notify.timer` activation, and an optional one-off test ping. |

## Installer handoff and non-interactive automation

When `install.sh` runs in an interactive terminal (including `curl ... | bash` when `/dev/tty` is available and `CI` is unset), it offers to launch `sudo foreman setup` automatically after verifying the binary.

To suppress the prompt in provisioning scripts or automated deployments, pass `--no-setup`:

```bash
curl -fsSL https://raw.githubusercontent.com/banksio/foreman/v0.7.0/install.sh | bash -s -- --no-setup
```

## Configuration comments, drop-ins, and secret files

- **Preserved comments:** `foreman setup` edits `/etc/foreman/config.toml` with `toml_edit`, preserving existing comments, formatting, and untouched tables.
- **`conf.d` precedence:** Drop-in files under `/etc/foreman/conf.d/*.toml` override `/etc/foreman/config.toml` in lexical order. If a drop-in defines a table modified during setup, Foreman warns you during the review step before applying changes.
- **Protected credentials:** Webhook and heartbeat URLs are masked during input and stored in root-owned `0600` files inside `/etc/foreman/secrets` (`0700`). Re-running `sudo foreman setup notifications` lets you press **Enter** to keep an existing credential file or send a test ping to verify connectivity.
- **Safe cancellation:** Pressing `Esc` or `Ctrl+C`, or declining the final **Apply these changes now?** prompt, restores terminal attributes immediately and exits without acquiring the maintenance lock or writing any files.
