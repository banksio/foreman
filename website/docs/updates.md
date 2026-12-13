# Automatic updates

Use `foreman updates status` to see who schedules installations. On a Debian-family system, the APT timer normally runs a daily maintenance script. The effective APT interval controls how often it can invoke unattended-upgrade. That program selects eligible packages using local origin and package rules. Some hosts allow more than security fixes. See [Ubuntu's automatic updates guide](https://documentation.ubuntu.com/server/how-to/software/automatic-updates/) and [Debian's unattended-upgrade manual](https://manpages.debian.org/trixie/unattended-upgrades/unattended-upgrade.8.en.html).

Installing Foreman leaves native scheduling alone. For a read-only review, run

```bash
sudo foreman updates status
sudo foreman updates migrate --dry-run
```

## Choose an owner

Run `sudo foreman updates migrate` and review the detected rules.

- **Keep system management** acknowledges the current settings and leaves APT in charge. Foreman still reports activity and conflicts.
- **Standard** schedules the host's unattended-upgrade engine with its existing selection rules. Its settings can also permit package cleanup and service restarts. The new calendar replaces the native installation interval.
- **Full** requires separate consent. It runs Foreman's guarded full package upgrade, including eligible third-party packages and dependency changes. Unattended-upgrade origin restrictions do not apply. Review the [maintenance safeguards](./maintenance.md) first.

The initial category is `packages` with the APT provider. Enrollment pins the category, provider and policy. Firmware, Docker, reboot and self-update are outside this job. Foreman blocks migration if it cannot verify system automation, if automatic reboot or installation at shutdown is configured, or if it finds conflicting files. Inspect other cron jobs and custom automation yourself.

## Choose a calendar

| Choice | Host time | Maximum random delay | Overdue after |
| --- | --- | --- | --- |
| daily (default) | 06:00 | 60 minutes | 48 hours |
| 12h | 06:00 and 18:00 | 15 minutes | 24 hours |
| 6h | Midnight, 06:00, noon and 18:00 | 15 minutes | 12 hours |
| Custom systemd calendar | As specified | None | No fixed threshold |

Check the upcoming starts and any overlapping jobs. Existing cycle and upgrade jobs can still perform broader upgrades. Review them with `foreman schedule list`. Confirm the transfer by typing `automatic-updates`. No packages are installed by the migration. The persistent timer can catch up after downtime. A busy exit triggers a retry after 30 minutes, subject to systemd's limit of four starts per three hours.

Foreman verifies its timer first, then sets only the periodic unattended-install interval to zero in `/etc/apt/apt.conf.d/99zz-foreman-updates`. Both APT timers remain in place. Native metadata maintenance continues and the managed job refreshes indexes before installing.

## Review a saved plan

```bash
sudo foreman updates migrate --category packages --calendar 6h --policy standard --save-plan /root/updates.json
sudo foreman updates migrate --apply /root/updates.json
```

Use a new absolute filename in a protected directory. Keep the root-owned plan at mode 0600. For Full, review `--policy full --dry-run` and explicitly add `--accept-full` when saving. Changes to the reviewed configuration or schedules can invalidate a plan. Save a fresh one after reviewing changes.

## Check and recover

```bash
foreman updates status --json
foreman schedule show automatic-updates
sudo foreman run updates --dry-run
sudo foreman run updates --category packages
```

The last command runs the enrolled policy immediately. A Standard preview describes the action without invoking unattended-upgrade or downloading metadata. Inspect `/var/log/unattended-upgrades/` for engine details. Status shows the last scheduled attempt and last successful managed check. Webhook monitoring reports failures, drift and overdue checks when Foreman runs. An independent monitor is needed if Foreman stops running entirely.

Use `sudo foreman updates restore` to preview a return to system management. Add `--confirm` to remove the matching override, verify native automation and retire Foreman's job. This leaves installed packages in place. Restore before changing policies, disabling required modules or removing the standalone binary.

If interrupted, retain `/var/lib/foreman/updates-v1.json`, check both timers and inspect the reported conflicts. Foreman refuses to overwrite changed files. Resolve local changes and retry restoration. Verify the resulting owner with `sudo foreman updates status`.
