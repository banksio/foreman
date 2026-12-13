---
title: Manage a Compose stack
description: Review a live deployment, move its inputs into managed storage and verify or roll back the change.
---

Use the **STACK ID** from `foreman docker stacks`. These examples use `caddy`.

| Mode | Deployment files | Default cycle behaviour |
| --- | --- | --- |
| Unenrolled | Original directory | Discovery only |
| Enrolled | Original directory | Compare live images and monitor replicas |
| Managed | `/srv/foreman/caddy` | Monitor replicas, verify inputs and apply eligible image updates |

`--enrolled` includes both enrolled modes. A stack's location alone never changes its mode. Direct enrollment before 0.4 retains automatic updates.

## Review first

```bash
sudo foreman docker stack show caddy
sudo foreman docker stack audit caddy
sudo foreman docker stack migrate caddy --dry-run
sudo foreman docker stack migrate caddy
```

The audit reads trusted source files independently. It flags risks such as privileged mode, host namespaces, sensitive mounts, inline environment settings and missing health checks. Review the combined deployment yourself, especially overrides. Findings are advisory. High-risk deployments require separate acknowledgement.

For monitoring only, choose in-place enrollment in the walkthrough or use [direct enrollment](./docker.md#enroll-a-running-project). This works without giving the owner of an editable Compose file control over root maintenance.

## Follow the walkthrough

1. **Inspect the project.** Confirm the directory, services and counts. Choose managed storage or in-place enrollment. An existing in-place enrollment can be promoted.
2. **Review files and mounts.** Foreman copies ordered Compose files, interpolation inputs, referenced environment and label files, configs and secrets. Named volumes stay attached. The generated override keeps bind mounts pointed at their original host paths. Keep the original directory and back up application data separately.
3. **Review security.** Select each hardening change per service. Prevent privilege escalation, drop Linux capabilities or make the root filesystem read-only. These can break applications. Test them with representative data. Foreman records selections in `compose.foreman.yaml` and leaves the originals intact.
4. **Review permissions.** Managed directories use root ownership and mode `0750`, Compose files `0640` and supporting inputs `0600`. Check that services can read file-backed configs and secrets. Foreman leaves application data permissions alone.
5. **Choose cycle settings.** Confirm automatic updates, monitoring, expected services and webhook events. Set up a Docker health check for application-level readiness.
6. **Approve.** Check the summary and type the exact stack ID. A blank answer cancels. Allow downtime for managed migration. Foreman verifies the source again under the maintenance lock and recreates the project with local images, without pulling or building.

Afterward, run `sudo foreman docker stack health caddy` and test the application. Use the new managed paths for subsequent operations. Editing managed files or loosening permissions blocks maintenance. Restore the reviewed inputs before continuing.

## Prerequisites and automation

Use local, running, healthy services with stable images and matching Compose configuration hashes. Include the original profiles with `--profile`. For a custom interpolation file, [enroll](./docker.md#enroll-a-running-project) with `--env-file` first. Select a dedicated `compose.managed_root` before adoption. Existing destinations, links, anonymous volumes, unmatched services, builds, lifecycle hooks, external input files and unsupported Compose references require manual review. The combined input limit is 16 MiB. Database opt-ins and exclusions still apply.

Root must control the source inputs and their parents. The existing per-project `allow_user_owned_projects` exception grants substantial privileges. Use it only for fully trusted operators. Managed inputs always require root protection.

For a noninteractive run, save a plan in an existing root-controlled directory. Review the output before applying. For example, if the service is named `web`, run the following commands.

```bash
sudo foreman docker stack migrate caddy --harden web=no-new-privileges --save-plan /root/caddy.json
sudo foreman docker stack migrate caddy --apply /root/caddy.json
```

Repeat `--harden` for `web=drop-all` or `web=read-only`. Use `--check-only` to defer automatic updates, or `--in-place` to skip the move entirely. Use `--accept-risk` only after reviewing high-risk findings. The plan is a new root-only file, mode `0600`. A changed deployment requires a fresh review.

## Monitor services

```bash
sudo foreman docker stack policy caddy --expect web=2 --watch true
sudo foreman docker stack policy caddy --check-only
sudo foreman run compose --stack caddy --dry-run
sudo foreman docker stacks --attention
```

Use `--ignore SERVICE` for intentionally inactive services, or `--refresh-expected` after intentional scaling to replace counts and clear ignores. Older enrollments learn counts from the first recorded observation. Disabling a project pauses monitoring and updates. Use `--watch false` to disable routine checks while retaining update safety checks.

Each workload phase compares service counts, container state and Docker health. **Healthy** means all expected replicas pass Docker health checks. **Running** means at least one has no check. Missing, stopped, unhealthy, restarting or out-of-memory replicas can fail the cycle. Other stacks are still reviewed. Monitoring never restarts containers. Use [notifications](./notifications.md) for state changes.

## Recover a deployment

```bash
sudo foreman docker stack rollback caddy
sudo foreman docker stack rollback caddy --confirm caddy
```

Foreman checks service counts, mount and image identities, health and stability after recreation. On failure it attempts to restore the original deployment and previous enrollment. An interrupted or failed restoration leaves a pending marker and blocks further Docker changes. Review the rollback command before confirming it. Original inputs and local image tags must still match the backup. Restore them first if they changed.

The last five protected deployment snapshots live under `/var/lib/foreman/backups/ID/`. Recovery markers live under `/var/lib/foreman/migrations/`. Snapshots contain sensitive configuration. They do not contain application data or image layers. A rollback retains the managed copy for review. Archive it outside the destination before migrating again. Unenrolling on its own leaves files and containers in place.
