---
title: Podman Quadlets
description: Discover, enroll, monitor, and update rootful and rootless Podman Quadlet containers.
---

Foreman discovers rootful Quadlets under `/etc/containers/systemd/*.container` and rootless Quadlets under `~<user>/.config/containers/systemd/*.container`, enforcing a strict privilege boundary so rootless `podman` and `systemctl --user` commands always execute as the owning user.

## Find a unit ID

```bash
foreman podman units
foreman podman units --attention
foreman podman unit show chromebook/caddy
```

Unit IDs use `<scope>/<name>`:

- `root/<name>` for rootful Quadlets in `/etc/containers/systemd/<name>.container`
- `<user>/<name>` for rootless Quadlets in `~<user>/.config/containers/systemd/<name>.container`

Use `--enrolled`, `--unenrolled`, or `--attention` to filter the table or `foreman podman units --json`.

## Operating modes

Configure `[podman] mode` in `/etc/foreman/config.toml` or a drop-in under `/etc/foreman/conf.d/`:

### `managed` mode (default)

Explicit opt-in enrollment mirrors Foreman's Docker workflow:

```bash
sudo foreman podman unit enroll chromebook/caddy
sudo foreman podman unit enroll chromebook/caddy --auto-update
sudo foreman run podman --unit chromebook/caddy --dry-run
sudo foreman run podman --unit chromebook/caddy
```

- **Check-only by default:** Enrolling without `--auto-update` monitors running/health state and checks remote manifests without pulling or restarting.
- **Drift protection:** Foreman hashes the `.container` file and records its `Image=` reference at enrollment. If the file changes or the running container's image differs from `Image=`, maintenance blocks until you review the file and run:

  ```bash
  sudo foreman podman unit policy chromebook/caddy --refresh-config
  ```

- **Locally built images (`localhost/`):** Images prefixed with `localhost/` are never pulled from a remote registry. Foreman still monitors the systemd unit and container health state during maintenance cycles.
- **Image-ID rollback:** Before pulling an update, Foreman records the current image ID with a temporary rollback hold tag (`localhost/foreman-rollback-<scope>-<name>:<short-id>`). If `systemctl restart` or the health/settle check fails, Foreman re-tags the previous image ID back onto the Quadlet's `Image=` reference, restarts the service, verifies recovery, and records a recovery lock.

### `auto-update` mode

Delegate image pulls and native rollback to `podman auto-update` while Foreman retains locking, scheduling, notifications, and reporting:

```toml
[podman]
mode = "auto-update"
users = ["chromebook"]
```

Rootless users must have systemd lingering enabled (`loginctl enable-linger <user>`) and Quadlets should declare `AutoUpdate=registry` in their `[Container]` section.

## Privilege boundary

When Foreman runs as root (for example during a scheduled cycle or via `sudo foreman run podman`), rootless operations drop privileges before executing `podman` or `systemctl --user`:

- Supplementary groups, GID, and UID are dropped to the owning user (`UID != 0` is enforced).
- `HOME`, `USER`, `LOGNAME`, `XDG_RUNTIME_DIR=/run/user/<uid>`, `DBUS_SESSION_BUS_ADDRESS`, `XDG_CONFIG_HOME`, and `XDG_DATA_HOME` are scoped to that user.
- Foreman never runs rootless `podman` or `systemctl --user` as root.

## Storage reporting

When the `podman` module is active, `foreman run disk` and `foreman status` automatically include `/var/lib/containers` (when present) and rootless container storage (`~<user>/.local/share/containers/storage`) in filesystem monitoring and directory consumer usage.

## Recovery and retry

If a candidate image fails health checks and triggers rollback in `managed` mode:

1. Inspect the unit and rollback state:

   ```bash
   foreman podman unit show chromebook/caddy
   ```

2. Verify the restored container is healthy and inspect logs (`journalctl --user -u caddy.service` or `journalctl -u caddy.service`).
3. Once you have resolved the upstream issue or want to permit retrying updates, clear the remembered failure:

   ```bash
   sudo foreman podman unit retry chromebook/caddy
   ```

To pause maintenance without removing enrollment, run `sudo foreman podman unit disable <ID>`. To remove Foreman's enrollment while leaving Quadlet files, containers, and images untouched, run `sudo foreman podman unit unenroll <ID>`.
