#!/bin/sh
# Run only on a clean disposable Debian system with native automation enabled.
set -eu
[ "${FOREMAN_DISPOSABLE_VM:-}" = yes ] || exit 77
state=/var/lib/foreman/updates-v1.json
override=/etc/apt/apt.conf.d/99zz-foreman-updates
fixture=/etc/apt/apt.conf.d/98-foreman-test
plans=/root/updates-test
timer=foreman-job-automatic-updates.timer
[ ! -e "$state" ] && [ ! -e "$override" ] && [ ! -e "$fixture" ] || exit 1
mkdir "$plans"
reject() {
    if "$@"; then
        echo "Unexpected success for $*" >&2
        exit 1
    fi
}
foreman updates status
foreman updates migrate --dry-run
reject foreman updates migrate --policy full --save-plan "$plans/full"
foreman updates migrate --save-plan "$plans/standard"
[ "$(stat -c %a "$plans/standard")" = 600 ]
[ ! -e "$state" ]
[ ! -e "$override" ]
echo 'Unattended-Upgrade::Package-Blacklist:: "test-fixture";' > "$fixture"
reject foreman updates migrate --apply "$plans/standard"
rm "$fixture"
foreman updates migrate --apply "$plans/standard"
systemctl is-active --quiet "$timer"
systemctl is-active --quiet apt-daily-upgrade.timer
apt-config dump | grep -F 'APT::Periodic::Unattended-Upgrade "0";'
reject foreman schedule disable automatic-updates
foreman updates restore
[ -f "$state" ]
systemctl stop "$timer"
foreman updates status --json | grep -E '"drift": *true'
systemctl start "$timer"
foreman updates restore --confirm
[ ! -e "$override" ]
[ ! -e "$state" ]
foreman updates migrate --policy full --accept-full --calendar 6h --save-plan "$plans/full"
foreman updates migrate --apply "$plans/full"
foreman updates status --json | grep -E '"policy": *"full"'
foreman updates restore --confirm
[ ! -e "$override" ]
[ ! -e "$state" ]
reject systemctl is-active --quiet "$timer"
systemctl is-active --quiet apt-daily-upgrade.timer
echo VM-PASS
