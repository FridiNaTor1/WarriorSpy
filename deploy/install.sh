#!/bin/sh
# SPDX-License-Identifier: MIT
# Installs or updates WarriorSpy on a Linux server with systemd (run as root from an unpacked release). Each run
# installs a new release under /opt/warriorspy/releases, switches /opt/warriorspy/current, restarts the service and
# goes back by itself when the health check fails. The first run also writes /etc/warriorspy/server.ini for
# internet mode (the website on 127.0.0.1:8090 for the reverse proxy; DEPLOY.md). The accounts and the account key
# (/var/lib/warriorspy) and the configuration stay as they are.
#
# It also takes over from the first (Python) server: same folders, same configuration, same database. The way back
# is the same --rollback.
#
#   sudo ./install.sh             install / update
#   sudo ./install.sh --ufw       also open the ports in ufw (game ports, 80 and 443)
#   sudo ./install.sh --rollback  go back to the previous release
set -eu
SRC=$(cd "$(dirname "$0")" && pwd)
# The paths can be moved for a dry run (WARRIORSPY_* and SYSTEMCTL).
PREFIX=${WARRIORSPY_PREFIX:-/opt/warriorspy}
CONFIG=${WARRIORSPY_CONFIG:-/etc/warriorspy/server.ini}
UNITS=${WARRIORSPY_UNITS:-/etc/systemd/system}
DATA=${WARRIORSPY_DATA:-/var/lib/warriorspy}
LOGS=${WARRIORSPY_LOGS:-/var/log/warriorspy}
SYSTEMCTL=${SYSTEMCTL:-systemctl}
UNIT_NAMES="warriorspy.service warriorspy-health.service warriorspy-health.timer warriorspy-update.service warriorspy-update.timer"

fail() {
    echo "$*" >&2
    exit 1
}

[ "$(id -u)" = 0 ] || fail "Run as root."

# Whether every service answers; $1: the program that asks, $2: the account key it must see (or nothing).
health() {
    for _ in 1 2 3 4 5 6 7 8 9; do
        "$1" healthcheck --quiet --config "$CONFIG" ${2:+--key "$2"} >/dev/null 2>&1 && return 0
        sleep 1
    done
    "$1" healthcheck --config "$CONFIG" ${2:+--key "$2"}
}

# Makes releases/$1 the one that runs, with the units that belong to it.
switch() {
    ln -sfn "releases/$1" "$PREFIX/current"
    for unit in $UNIT_NAMES; do
        [ ! -f "$PREFIX/releases/$1/units/$unit" ] || install -m 644 "$PREFIX/releases/$1/units/$unit" "$UNITS/$unit"
    done
    $SYSTEMCTL daemon-reload
    $SYSTEMCTL restart warriorspy.service || true # the health check decides
}

if [ "${1:-}" = --rollback ]; then
    current=$(basename "$(readlink "$PREFIX/current")")
    previous=$(ls -1 "$PREFIX/releases" | sort | awk -v current="$current" '$0 < current' | tail -n 1)
    [ -n "$previous" ] || fail "No previous release."
    program="$PREFIX/releases/$current/bin/warriorspy"
    [ -x "$program" ] || fail "The current release is not one of this installer's."
    # Or the updater would install the same release again within the hour.
    [ ! -f "$PREFIX/releases/$current/VERSION" ] ||
        "$program" update "$CONFIG" --skip "$PREFIX/releases/$current" || true
    switch "$previous"
    if health "$program"; then
        rm -rf "$PREFIX/releases/$current"
        echo "Rolled back to $previous."
        exit 0
    fi
    fail "Rolled back to $previous, but the health check fails: journalctl -u warriorspy (the other release is still in $PREFIX/releases/$current)"
fi

case $(uname -m) in
x86_64 | amd64) architecture=x86_64 ;;
aarch64 | arm64) architecture=aarch64 ;;
*) fail "There is no program for $(uname -m) in this release." ;;
esac
new="$SRC/bin/warriorspy-$architecture"
[ -x "$new" ] || fail "$new is missing: run install.sh from an unpacked release."
"$new" version >/dev/null || fail "$new does not run on this machine."

previous=$(readlink "$PREFIX/current" 2>/dev/null || true)
previous=${previous#releases/}
key=
if [ -f "$CONFIG" ]; then
    # Clients pin this key: the new server must show the same one.
    key=$(cd "$DATA" 2>/dev/null && "$new" public-key "$CONFIG" 2>/dev/null || true)
    if [ -n "$previous" ] && [ ! -x "$PREFIX/current/bin/warriorspy" ]; then
        # The first server's database: try the move on a copy before anything changes.
        database=$(sed -n 's/^database *[=:] *//p' "$CONFIG" | head -n 1)
        case $database in /*) ;; *) database="$DATA/$database" ;; esac
        if [ -f "$database" ]; then
            "$new" db migrate "$database" --dry-run || fail "The database cannot be moved; nothing was changed."
        fi
    fi
fi

release=$(date -u +%Y%m%d-%H%M%S)
while [ -e "$PREFIX/releases/$release" ]; do # the one that runs may be of this very second
    sleep 1
    release=$(date -u +%Y%m%d-%H%M%S)
done
folder="$PREFIX/releases/$release"
install -d -m 755 "$PREFIX/releases" "$folder" "$folder/bin" "$folder/units"
install -m 755 "$new" "$folder/bin/warriorspy"
install -m 755 "$SRC/install.sh" "$folder/install.sh"
for file in VERSION LICENSE THIRD-PARTY.md; do
    [ ! -f "$SRC/$file" ] || install -m 644 "$SRC/$file" "$folder/$file"
done
for unit in $UNIT_NAMES; do install -m 644 "$SRC/$unit" "$folder/units/$unit"; done
if [ -n "$previous" ] && [ ! -d "$PREFIX/releases/$previous/units" ]; then
    # Releases of the first server do not keep their units: the way back needs them.
    install -d -m 755 "$PREFIX/releases/$previous/units"
    for unit in $UNIT_NAMES; do
        [ ! -f "$UNITS/$unit" ] || install -m 644 "$UNITS/$unit" "$PREFIX/releases/$previous/units/$unit"
    done
fi

if [ ! -f "$CONFIG" ]; then
    install -d -m 700 "$(dirname "$CONFIG")"
    "$new" configure "$CONFIG" --internet --database "$DATA/accounts.sqlite3" --log "$LOGS/server.log" \
        --key "$DATA/account.key"
    echo "Wrote $CONFIG (internet mode). Edit [limits] and [web] there if needed."
elif ! grep -q '^\[web\]' "$CONFIG"; then
    printf '\n[web]\nbind=127.0.0.1\nport=8090\nsecure=1\nproxy=1\n' >> "$CONFIG"
    echo "Added the website to $CONFIG (127.0.0.1:8090)."
fi
if ! grep -q '^\[update\]' "$CONFIG"; then
    printf '\n[update]\n# 0: install no release by itself (the newest versions are still read for the games)\nself_update=1\n# minutes the games are warned before a restart while players are online, then the longest wait for missions\nrestart_minutes=15\ngrace_minutes=5\nstatus_file=%s\nlatest_file=%s\nrestart_file=%s\n' \
        "$DATA/status.json" "$DATA/latest.json" "$DATA/restart.json" >> "$CONFIG"
    echo "Added the self-update to $CONFIG ([update]; self_update=0 turns it off)."
fi

switch "$release"
$SYSTEMCTL enable warriorspy.service warriorspy-health.timer warriorspy-update.timer >/dev/null
$SYSTEMCTL start warriorspy-health.timer warriorspy-update.timer

if ! health "$folder/bin/warriorspy" "$key"; then
    echo "Health check failed for $release." >&2
    if [ -n "$previous" ]; then
        switch "$previous"
        if health "$folder/bin/warriorspy" "$key" >/dev/null; then
            echo "Rolled back to $previous, which is running. See: journalctl -u warriorspy -n 100" >&2
        else
            echo "Rolled back to $previous, but it does not answer either: journalctl -u warriorspy -n 100" >&2
        fi
        rm -rf "$folder"
    fi
    exit 1
fi
# Keep the three newest releases for rollback.
ls -1 "$PREFIX/releases" | sort | head -n -3 | while read -r old; do rm -rf "${PREFIX:?}/releases/$old"; done

if [ "${1:-}" = --ufw ]; then
    ufw allow 6667/tcp && ufw allow 28910/tcp && ufw allow 29901/tcp && ufw allow 27900:27901/udp
    ufw allow 80/tcp && ufw allow 443/tcp # the website through the reverse proxy
fi
echo "WarriorSpy $("$folder/bin/warriorspy" version | cut -d ' ' -f 2) ($release) is running. Ports: TCP 6667, 28910, 29901; UDP 27900, 27901."
echo "The website is on 127.0.0.1:8090 unless [web] says otherwise; put the HTTPS proxy in front of it (DEPLOY.md)."
# The first server's leftovers in the configuration that turn players away here.
"$folder/bin/warriorspy" check "$CONFIG" || echo "Edit $CONFIG, then: systemctl restart warriorspy" >&2
# The service makes the account key at its first start; clients pin it.
key=$(cd "$DATA" && "$folder/bin/warriorspy" public-key "$CONFIG" 2>/dev/null || true)
[ -z "$key" ] || echo "Account key: $key"
