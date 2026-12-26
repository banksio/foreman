---
title: CLI reference
description: Foreman commands, exit codes, and JSON output.
---

Run `foreman --help` for the global options and a command with `--help` for its accepted arguments. Administrative commands should run through `sudo` or as root. Read access to Docker and some host observations depends on local permissions.

## Commands

| Command | Purpose |
| --- | --- |
| `foreman run` | Start or continue a maintenance cycle. |
| `foreman run preflight` | Check maintenance prerequisites. |
| `foreman run upgrade` | Check prerequisites and upgrade host packages. |
| `foreman run reboot` | Apply the reboot policy to a standalone reboot request. |
| `foreman run kernels` | Review and clean up eligible old kernels. |
| `foreman run workloads` | Run eligible workload providers (`docker`, `podman`, or both in sequence). |
| `foreman run compose [--stack ID]` | Run Compose maintenance for eligible projects or a single enrollment. |
| `foreman run podman [--unit ID]` | Run Podman Quadlet maintenance for eligible units or a single enrollment. |
| `foreman run disk` | Report filesystem and directory usage. |
| `foreman cycle abort` | Close an inactive pending cycle. |
| `foreman status [--json]` | Inspect host, provider, disk, reboot, and recent run information. |
| `foreman updates status [--json]` | Inspect [automatic updates](./updates.md). Use `sudo foreman updates migrate` or `sudo foreman updates restore` to review ownership. |
| `sudo foreman run updates [--category packages] [--dry-run]` | Run the enrolled update policy. |
| `foreman schedule [list]` | Show named jobs. Use `show`, `add`, `edit`, `enable`, `disable` or `remove` for one job. |
| `foreman docker stacks` | Discover running Compose projects and list enrollments. |
| `sudo foreman docker stack migrate ID` | [Walk through migration](./migration.md). Use `--dry-run` to preview, `--save-plan PATH` to record decisions or `--apply PATH` to execute them. |
| `foreman docker stack health ID` | Check replica counts and Docker health. |
| `sudo foreman docker stack audit ID` | Review static Compose risks. |
| `sudo foreman docker stack policy ID` | Change update, health and notification settings. |
| `sudo foreman docker stack rollback ID` | Review restoration. Add `--confirm ID` to restore. |
| `foreman docker stack` | Use `enroll`, `show`, `enable`, `disable`, `retry` or `unenroll` for one project. Use `show` for discovered projects too. |
| `foreman podman units` | Discover rootful and rootless [Podman Quadlets](./podman.md) and list enrollments. |
| `foreman podman unit` | Use `show`, `enroll`, `policy`, `enable`, `disable`, `retry`, or `unenroll` for one Quadlet unit ID (`root/<name>` or `<user>/<name>`). |
| `foreman modules list` | Inspect installed providers. Use `modules enable` or `modules disable` to change activation where supported. |
| `foreman self version`, `foreman --version` | Print the installed binary's version. |
| `foreman self update [--check]` | Check or install the latest signed stable release for a standalone installation. Updating requires root. Existing Debian installations can switch to standalone with `install.sh --migrate-deb`. |

Use `--dry-run` with `run` to preview. The mutually exclusive `--no-reboot` and `--reboot-now` flags apply to `run`. `--verbose` increases detail and `--no-progress` suppresses activity indicators and live APT progress. Interactive runs show download and package application percentages reported by APT. Set `--color auto|always|never` for terminal output. Automatic color respects redirected output and `NO_COLOR`.

## Reading the output

- `foreman status` summarises the host. Use `foreman status --verbose` for recorded phases, provider selection and detailed inventories.
- Use **STACK ID** with `foreman docker stack show ID`, **UNIT ID** with `foreman podman unit show ID`, **SCHEDULE NAME** with `foreman schedule show NAME` and **MODULE ID** with `sudo foreman modules enable ID`.
- Lists adapt to the terminal. Wider windows show more columns. A middle ellipsis shortens paths. Use `--no-truncate` for complete values, including directories on narrow terminals.
- Green indicates success or enrollment, cyan marks information, yellow calls for attention and red marks failures or critical conditions. Read the labels for the exact state. Explicit colour settings override the environment. In auto mode, nonempty `NO_COLOR` takes precedence over `FORCE_COLOR`.
- Redirected human output keeps full paths. Progress and diagnostics use standard error. Use JSON for scripts that need stable field names.

Choose one of `--managed`, `--in-place`, `--enrolled`, `--unenrolled` or `--attention` on `docker stacks`, or one of `--enrolled`, `--unenrolled` or `--attention` on `podman units`. Filters also work with `--json`. [Reading the Docker inventory](./docker.md#find-a-stack-id) · [Podman Quadlets](./podman.md#find-a-unit-id)

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Completed, unchanged, ordinary resource skip, or successful reboot handoff. |
| `1` | Execution or reboot verification failed. |
| `2` | Invalid arguments or settings. |
| `3` | A safety or policy check blocked the operation. |
| `4` | Continuation is waiting. |
| `5` | A lock or pending cycle owns the work. |

Foreman's systemd units mark `3`, `4`, and `5` as controlled outcomes. Check Foreman's status for the reason.

## Machine-readable output

```bash
foreman status --json
foreman updates status --json
foreman schedule list --json
foreman docker stacks --json
foreman podman units --json
foreman modules list --json
```

These commands emit one JSON document with a `schema_version` field. Timestamps include a time zone. Consumers should tolerate additional fields within a schema version and check the version before interpreting outcomes. [JSON schemas](https://github.com/banksio/foreman/tree/main/schemas)
