<img src="website/static/img/foreman.svg" alt="" align="right" width="92">

# Foreman

Foreman runs local maintenance on Debian-family hosts. Preview package changes, schedule maintenance with systemd, coordinate required reboots, and enroll Docker Compose projects or Podman Quadlets for image updates.
Run `foreman updates status` to review [automatic updates](website/docs/updates.md) and choose whether to keep system scheduling or transfer it to Foreman.


## Quick start

On a supported 64-bit Debian-family host with Bash and administrative access:

```bash
sudo apt-get install -y ca-certificates curl openssl jq netcat-openbsd
curl -fsSL https://raw.githubusercontent.com/banksio/foreman/v0.8.0/install.sh | bash
foreman --version
foreman status
sudo foreman run --dry-run --no-reboot
```

The installer verifies the signed release and installs standalone Foreman. Use `sudo foreman self update` for later upgrades. Recurring maintenance is opt-in.

For an existing Debian package, see [switch to standalone](https://banksio.github.io/foreman/recovery/#switch-from-the-debian-package-to-standalone).

## Inspect maintenance

Use `foreman status --verbose` to review saved phase results and provider availability. For Compose, start with `foreman docker stacks`, then use the **STACK ID** in `foreman docker stack show ID`. For Podman Quadlets, start with `foreman podman units`, then use the **UNIT ID** (`root/<name>` or `<user>/<name>`) in `foreman podman unit show ID`. Preview managed Docker adoption with `sudo foreman docker stack migrate ID --dry-run`. New in-place enrollments check images and service health by default. See the [migration guide](website/docs/migration.md) and [Podman Quadlets guide](website/docs/podman.md) for permissions, cutover and recovery. Use `--no-truncate` to see complete paths and `--json` on supported commands for scripts.

## Documentation

- [Quick start](https://banksio.github.io/foreman/quick-start/)
- [Compatibility and host profiles](https://banksio.github.io/foreman/compatibility/)
- [Maintenance and reboots](https://banksio.github.io/foreman/maintenance/)
- [Schedules](https://banksio.github.io/foreman/schedules/)
- [Docker Compose](https://banksio.github.io/foreman/docker/)
- [Podman Quadlets](https://banksio.github.io/foreman/podman/)
- [Configuration](https://banksio.github.io/foreman/configuration/)
- [CLI reference](https://banksio.github.io/foreman/cli/)

The documentation source lives in [website/docs](website/docs). Tagged builds and package checksums are available under [GitHub Releases](https://github.com/banksio/foreman/releases). See [AGENTS.md](AGENTS.md) for the repository workflow.

Contributors and coding agents should read the [design system](DESIGN.md) before changing the interface.
