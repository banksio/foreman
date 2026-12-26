---
title: Provider architecture
description: How Foreman assembles maintenance phases and persists a cycle.
---

Foreman uses bundled Rust providers. The core chooses applicable providers, orders maintenance phases and owns the execution lock, reboot decisions, schedules and history. Provider results carry an outcome and observations the core can use in later phases.

| Provider family | Contribution |
| --- | --- |
| Linux | Host and boot identification, preflight observations, separate `/boot` and `/boot/efi` checks, and disk measurements. |
| systemd | Scheduled jobs, suspend and lid-switch inhibition during mutating runs, deferred continuation, lingering user service checks, and boot-time resume. |
| Debian | APT maintenance, package-related reboot signals, and kernel inventory and cleanup. |
| Ubuntu | Thin overlay on `debian` adding phased-update visibility, `needrestart` list default, and Ubuntu kernel header/tools cleanup. |
| Raspberry Pi OS | Pi-specific power and firmware checks on top of the Debian package provider. |
| LUKS | Auto-detected `/etc/crypttab` protection and pre-reboot unlock safety (passphrase, TPM2/Clevis, keyfile, and custom `keyscript=`). |
| Power | Battery-backed host policy enforcing discharge thresholds without affecting battery-less systems. |
| Storage health | Extensible preflight storage wear checks (starting with eMMC `life_time` and `pre_eol_info`). |
| Docker | Compose discovery and enrollment, workload updates, health checks, and image recovery. |
| Podman | Rootful and rootless Quadlet discovery, privilege-dropped execution, `managed` and `auto-update` modes, image-ID rollback, and container storage reporting. |
| Notifications | Configured event delivery and scheduled-job heartbeats. |

A manual run, scheduled job, or preview goes through the same phase definitions. Preview tells providers to plan or observe. When Foreman needs to wait or reboot, it persists the cycle and checks the saved context again before returning to mutation. Independent reporting has its own observations.

Operator settings live under `/etc/foreman`. Mutable results and checkpoints live under `/var/lib/foreman`. The state files and JSON command responses have versioned representations. The JSON command output is the supported integration point for this release. [CLI JSON output](./cli.md#machine-readable-output)

This release ships webhook and heartbeat notification providers. Dedicated ntfy and email providers and external executable modules remain planned. Standalone installations support verified operator-triggered self-updates.

## Automatic updates

The updates coordinator selects a single provider for a category and pins its identity, module, policy and schedule generation. The current provider is APT for packages. Future categories need explicit enrollment. The provider inspects native settings, acquires its native lock, controls the scheduling override and executes the policy. The coordinator checks the maintenance lock, pending cycles, protected files, systemd units and provider settings.

An inactive recovery record precedes the first change. Only a verified handoff becomes active. Restoration marks the record inactive before returning control to the system. A failed rollback retains recovery information. See [Automatic updates](./updates.md) for the operator workflow and `schemas/updates-v1.json` for the status contract.
