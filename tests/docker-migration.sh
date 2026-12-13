#!/bin/sh
# Run as root inside a fresh disposable test container attached to an isolated
# Docker daemon. The local fixture image needs sh, grep and sleep.
set -eu
test "${FOREMAN_DISPOSABLE_DOCKER_TEST:-}" = yes
test "$(id -u)" = 0
test ! -e /etc/foreman/config.toml
test ! -e /opt/demo
test ! -e /var/lib/foreman
test ! -e /srv/foreman
test -z "$(docker ps -aq --filter label=com.docker.compose.project=foremanlab)"
if docker volume inspect foremanlab_data >/dev/null 2>&1; then exit 1; fi
mkdir -p /etc/foreman
mkdir -p /opt/demo
cd /opt/demo
cat >/etc/foreman/config.toml <<'CONFIG'
[compose]
settle=1
health_timeout=8
prune_dangling=false
CONFIG
echo "MY_SECRET=hiddenvalue" > .env
chmod 600 .env
cat > compose.yaml <<'YAML'
services:
  app:
    image: foreman-lab:local
    environment:
      - MY_SECRET=${MY_SECRET}
      - FAIL=${FAIL:-no}
    command: [sh, -c, "if [ $$FAIL = yes ] && grep -q 'NoNewPrivs:.*1' /proc/self/status; then exit 1; fi; exec sleep 600"]
    stop_grace_period: 1s
    network_mode: none
    volumes:
      - data:/var/test
volumes:
  data:
YAML
dc(){ docker compose -p foremanlab -f /opt/demo/compose.yaml "$@"; }
trap 'dc down -t 1 -v' EXIT
if test "${TEST_FAILED_CUTOVER:-no}" = yes; then echo "FAIL=yes" >> .env; fi
dc up -d --pull never
sleep 1
stack(){ foreman docker stack "$@"; }
migrate(){ stack migrate foremanlab "$@"; }
expect_failure(){
    if "$@"; then echo "Unexpected success" >&2; exit 1; fi
}
if test "${TEST_FAILED_CUTOVER:-no}" = yes; then
    migrate --harden app=no-new-privileges --save-plan /opt/failure
    expect_failure migrate --apply /opt/failure
    test ! -e /var/lib/foreman/migrations/foremanlab.pending
    test -e /srv/foreman/foremanlab/compose.foreman.yaml
    foreman docker stacks --unenrolled --json | grep -q /opt/demo
    stack health foremanlab
    exit 0
fi
before=$(dc ps -q)
migrate --dry-run
test ! -e /srv/foreman
migrate --save-plan /opt/stale
echo '# changed' >> compose.yaml
expect_failure migrate --apply /opt/stale
test ! -e /srv/foreman
stack enroll /opt/demo/compose.yaml
foreman docker stacks --in-place --json | grep -q check_only
stack policy foremanlab --expect app=2
expect_failure stack health foremanlab
stack policy foremanlab --refresh-expected
test "$before" = "$(dc ps -q)"
dc stop -t 1
expect_failure stack health foremanlab
expect_failure foreman run compose --stack foremanlab
foreman docker stacks --attention --json | grep -q degraded
dc start
sleep 1
stack health foremanlab
migrate --harden app=no-new-privileges --harden app=drop-all --harden app=read-only --save-plan /opt/review
test "$(stat -c %a /opt/review)" = 600
expect_failure grep -q hiddenvalue /opt/review
migrate --apply /opt/review
managed=/srv/foreman/foremanlab
test "$(stat -c %a "$managed")" = 750
test "$(stat -c %a "$managed/compose.yaml")" = 640
test "$(stat -c %a "$managed/.env")" = 600
test "$before" != "$(dc ps -q)"
foreman docker stacks --managed --json | grep -q eligible
stack health foremanlab
chmod 644 "$managed/.env"
foreman docker stacks --attention --json | grep -q config_drift
chmod 600 "$managed/.env"
stack rollback foremanlab
expect_failure stack rollback foremanlab --confirm other
stack rollback foremanlab --confirm foremanlab
foreman docker stacks --in-place --json | grep -q check_only
stack health foremanlab
