#!/bin/sh
# SPDX-License-Identifier: MIT
# Installs or updates WarriorSpy's content server on a Linux server with systemd (run as root from an unpacked
# release). Each run installs a new release under /opt/warriorspy-content/releases, switches
# /opt/warriorspy-content/current, restarts the service and goes back by itself when the health check fails. It may be
# another machine than the main server's, or the same one: nothing of the main server or of other services is touched.
# For the players on lossy lines it loads the kernel's module tcp_bbr, now and at every boot (one file in
# /etc/modules-load.d). Only this server's own connections use it: the machine's settings stay as they are.
#
#   sudo ./install-content.sh --tickets HEX   the first time. HEX: what the main server's
#                                             `warriorspy public-key /etc/warriorspy/server.ini --tickets` prints
#                                             (found by itself when the main server runs on this machine)
#   sudo ./install-content.sh                 update
#   sudo ./install-content.sh --ufw           also open the port in ufw
#   sudo ./install-content.sh --rollback      go back to the previous release
set -eu
SRC=$(cd "$(dirname "$0")" && pwd)
# The paths can be moved for a dry run (WARRIORSPY_CONTENT_*, SYSTEMCTL and MODPROBE).
PREFIX=${WARRIORSPY_CONTENT_PREFIX:-/opt/warriorspy-content}
CONFIG=${WARRIORSPY_CONTENT_CONFIG:-/etc/warriorspy-content/content.ini}
UNITS=${WARRIORSPY_CONTENT_UNITS:-/etc/systemd/system}
DATA=${WARRIORSPY_CONTENT_DATA:-/var/lib/warriorspy-content}
LOGS=${WARRIORSPY_CONTENT_LOGS:-/var/log/warriorspy-content}
MODULES=${WARRIORSPY_CONTENT_MODULES:-/etc/modules-load.d}
SYSTEMCTL=${SYSTEMCTL:-systemctl}
MODPROBE=${MODPROBE:-modprobe}
NAME=warriorspy-content
UNIT_NAMES="$NAME.service $NAME-health.service $NAME-health.timer $NAME-update.service $NAME-update.timer"

fail() {
    echo "$*" >&2
    exit 1
}

tickets= ufw= rollback=
while [ $# -gt 0 ]; do
    case $1 in
    --tickets)
        [ $# -ge 2 ] || fail "--tickets HEX"
        tickets=$2
        shift
        ;;
    --ufw) ufw=1 ;;
    --rollback) rollback=1 ;;
    *) fail "Unknown option $1; the first lines of this file explain them." ;;
    esac
    shift
done
[ "$(id -u)" = 0 ] || fail "Run as root."

# Whether the server answers; $1: the program that asks, $2: the key it must see (or nothing).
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
    $SYSTEMCTL restart $NAME.service || true # the health check decides
}

if [ -n "$rollback" ]; then
    current=$(basename "$(readlink "$PREFIX/current")")
    previous=$(ls -1 "$PREFIX/releases" | sort | awk -v current="$current" '$0 < current' | tail -n 1)
    [ -n "$previous" ] || fail "No previous release."
    program="$PREFIX/releases/$current/bin/$NAME"
    # Or the updater would install the same release again within the hour.
    "$program" update "$CONFIG" --skip "$PREFIX/releases/$current" || true
    switch "$previous"
    if health "$PREFIX/releases/$previous/bin/$NAME"; then
        rm -rf "${PREFIX:?}/releases/$current"
        echo "Rolled back to $previous."
        exit 0
    fi
    fail "Rolled back to $previous, but the health check fails: journalctl -u $NAME (the other release is still in $PREFIX/releases/$current)"
fi

case $(uname -m) in
x86_64 | amd64) architecture=x86_64 ;;
aarch64 | arm64) architecture=aarch64 ;;
*) fail "There is no program for $(uname -m) in this release." ;;
esac
new="$SRC/bin/$NAME-$architecture"
[ -x "$new" ] || fail "$new is missing: run install-content.sh from an unpacked release."
"$new" version >/dev/null || fail "$new does not run on this machine."

if [ ! -f "$CONFIG" ]; then
    main=/opt/warriorspy/current/bin/warriorspy
    if [ -z "$tickets" ] && [ -x "$main" ] && [ -f /etc/warriorspy/server.ini ]; then
        tickets=$("$main" public-key /etc/warriorspy/server.ini --tickets 2>/dev/null || true)
    fi
    [ -n "$tickets" ] || fail "Whose tickets count? --tickets HEX: on the main server, 'warriorspy public-key /etc/warriorspy/server.ini --tickets'."
    install -d -m 700 "$(dirname "$CONFIG")"
    "$new" configure "$CONFIG" --tickets "$tickets" --data "$DATA/data" --key "$DATA/content.key" --log "$LOGS/server.log"
    printf '\n[update]\n# 0: install no release by itself\nself_update=1\nstatus_file=%s\nrestart_file=%s\n' \
        "$DATA/status.json" "$DATA/restart.json" >> "$CONFIG"
    echo "Wrote $CONFIG."
elif [ -n "$tickets" ]; then
    echo "$CONFIG is there already: its [tickets] stay as they are." >&2
fi
"$new" check "$CONFIG" >/dev/null || fail "Nothing was changed."

previous=$(readlink "$PREFIX/current" 2>/dev/null || true)
previous=${previous#releases/}
# The main server tells the games this key: the new release must show the same one.
key=$("$new" public-key "$CONFIG" 2>/dev/null || true)
release=$(date -u +%Y%m%d-%H%M%S)
while [ -e "$PREFIX/releases/$release" ]; do # the one that runs may be of this very second
    sleep 1
    release=$(date -u +%Y%m%d-%H%M%S)
done
folder="$PREFIX/releases/$release"
install -d -m 755 "$PREFIX/releases" "$folder" "$folder/bin" "$folder/units"
install -m 755 "$new" "$folder/bin/$NAME"
install -m 755 "$SRC/install-content.sh" "$folder/install-content.sh"
for file in VERSION LICENSE THIRD-PARTY.md; do
    [ ! -f "$SRC/$file" ] || install -m 644 "$SRC/$file" "$folder/$file"
done
for unit in $UNIT_NAMES; do install -m 644 "$SRC/$unit" "$folder/units/$unit"; done

if $MODPROBE -q tcp_bbr 2>/dev/null; then
    install -d -m 755 "$MODULES"
    echo "# WarriorSpy content asks for it on its own connections." > "$MODULES/$NAME.conf"
    echo tcp_bbr >> "$MODULES/$NAME.conf"
else
    echo "This kernel has no BBR: everything works, but is slower for players whose line loses packets." >&2
fi

switch "$release"
$SYSTEMCTL enable $NAME.service $NAME-health.timer $NAME-update.timer >/dev/null
$SYSTEMCTL start $NAME-health.timer $NAME-update.timer

if ! health "$folder/bin/$NAME" "$key"; then
    echo "Health check failed for $release." >&2
    if [ -n "$previous" ]; then
        switch "$previous"
        if health "$PREFIX/releases/$previous/bin/$NAME" "$key" >/dev/null; then
            echo "Rolled back to $previous, which is running. See: journalctl -u $NAME -n 100" >&2
        else
            echo "Rolled back to $previous, but it does not answer either: journalctl -u $NAME -n 100" >&2
        fi
    else
        $SYSTEMCTL disable --now $NAME.service $NAME-health.timer $NAME-update.timer >/dev/null 2>&1 || true
        for unit in $UNIT_NAMES; do rm -f "$UNITS/$unit"; done
        $SYSTEMCTL daemon-reload
        rm -f "$PREFIX/current" "$MODULES/$NAME.conf"
        echo "Nothing runs now; $CONFIG stays. See: journalctl -u $NAME -n 100 (does another program use the port?)" >&2
    fi
    rm -rf "$folder"
    exit 1
fi
# Keep the three newest releases for rollback.
ls -1 "$PREFIX/releases" | sort | head -n -3 | while read -r old; do rm -rf "${PREFIX:?}/releases/$old"; done

port=$(sed -n 's/^port *= *//p' "$CONFIG" | head -n 1)
[ -z "$ufw" ] || ufw allow "$port/tcp" comment "WarriorSpy content"
echo "WarriorSpy content $("$folder/bin/$NAME" version | cut -d ' ' -f 2) ($release) is running on TCP $port."
# The service makes the key at its first start.
key=$("$folder/bin/$NAME" public-key "$CONFIG" 2>/dev/null || true)
echo "On the main server, in /etc/warriorspy/server.ini:"
printf '  [content]\n  server=THIS-HOST:%s\n  key=%s\n' "$port" "$key"
echo "and content=host (or members) in the title's section; then: systemctl restart warriorspy"
