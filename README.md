<img src="website/static/img/foreman.svg" alt="" align="right" width="92">

# Foreman

Foreman runs local maintenance on Debian-family hosts. Preview package changes, schedule maintenance with systemd, coordinate required reboots, and enroll Docker Compose projects for image updates.
Run `foreman updates status` to review [automatic updates](website/docs/updates.md) and choose whether to keep system scheduling or transfer it to Foreman.


## Quick start

On a supported 64-bit Debian-family host with Bash and administrative access:

```bash
sudo apt-get install -y ca-certificates curl openssl jq netcat-openbsd
curl -fsSL https://raw.githubusercontent.com/banksio/foreman/v0.7.0/install.sh | bash
sudo foreman setup
foreman status
sudo foreman run --dry-run --no-reboot
```

The installer verifies the signed release, installs standalone Foreman, and offers to launch `sudo foreman setup` in interactive terminals (add `bash -s -- --no-setup` in automated scripts). Re-run `sudo foreman setup` or `sudo foreman setup <section>` (`host`, `schedule`, `updates`, `docker`, `notifications`) anytime. Use `sudo foreman self update` for later upgrades.

For an existing Debian package, see [switch to standalone](https://banksio.github.io/foreman/recovery/#switch-from-the-debian-package-to-standalone).

## Inspect maintenance

Use `foreman status --verbose` to review saved phase results and provider availability. For Compose, start with `foreman docker stacks`, then use the **STACK ID** in `foreman docker stack show ID`. Preview managed adoption with `sudo foreman docker stack migrate ID --dry-run`. New in-place enrollments check images and service health by default. See the [migration guide](website/docs/migration.md) for permissions, cutover and recovery. Use `--no-truncate` to see complete paths and `--json` on supported commands for scripts.

## Documentation

- [Quick start](https://banksio.github.io/foreman/quick-start/)
- [Interactive setup](https://banksio.github.io/foreman/setup/)
- [Compatibility and host profiles](https://banksio.github.io/foreman/compatibility/)
- [Maintenance and reboots](https://banksio.github.io/foreman/maintenance/)
- [Schedules](https://banksio.github.io/foreman/schedules/)
- [Docker Compose](https://banksio.github.io/foreman/docker/)
- [Configuration](https://banksio.github.io/foreman/configuration/)
- [CLI reference](https://banksio.github.io/foreman/cli/)

The documentation source lives in [website/docs](website/docs). Tagged builds and package checksums are available under [GitHub Releases](https://github.com/banksio/foreman/releases). See [AGENTS.md](AGENTS.md) for the repository workflow.

Contributors and coding agents should read the [design system](DESIGN.md) before changing the interface.
