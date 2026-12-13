#!/usr/bin/env bash
set -euo pipefail

rustup toolchain install stable --profile minimal

container=''
image=''
cleanup() {
    if [[ -n "$container" ]]; then
        docker rm -f "$container" >/dev/null 2>&1 || true
    fi
    if [[ -n "$image" ]]; then
        docker image rm "$image" >/dev/null 2>&1 || true
    fi
}
trap cleanup EXIT

image=$(docker build --quiet - <<'DOCKERFILE'
FROM debian:stable-slim@sha256:a64d9dbf633e2a2503afac76be521dc25d9b5765150b30d31a3914d4ae969cab
RUN apt-get update \
 && apt-get install -y --no-install-recommends snmpd=5.9.4+dfsg-2+deb13u1 snmp=5.9.4+dfsg-2+deb13u1 \
 && rm -rf /var/lib/apt/lists/*
DOCKERFILE
)

SNMP_FIXTURE_USER="monitor_$(openssl rand -hex 8)"
SNMP_FIXTURE_AUTH=$(openssl rand -hex 16)
SNMP_FIXTURE_PRIVACY=$(openssl rand -hex 16)
SNMP_FIXTURE_WRONG_AUTH=$(openssl rand -hex 16)
export SNMP_FIXTURE_USER SNMP_FIXTURE_AUTH SNMP_FIXTURE_PRIVACY SNMP_FIXTURE_WRONG_AUTH

container=$(docker run --detach --publish 127.0.0.1::161/udp \
    --env SNMP_FIXTURE_USER --env SNMP_FIXTURE_AUTH --env SNMP_FIXTURE_PRIVACY \
    "$image" bash -euo pipefail -c '
        umask 077
        mkdir -p /tmp/snmp-config /tmp/snmp-state
        export SNMPCONFPATH=/tmp/snmp-config:/tmp/snmp-state SNMP_PERSISTENT_DIR=/tmp/snmp-state MIBS=
        printf "agentaddress udp:161\nsysLocation fixture-room\nrouser %s auth .1.3.6.1.2.1.1.6.0\n" \
            "$SNMP_FIXTURE_USER" > /tmp/snmp-config/snmpd.conf
        printf "createUser %s SHA-256 %s AES %s\n" "$SNMP_FIXTURE_USER" "$SNMP_FIXTURE_AUTH" \
            "$SNMP_FIXTURE_PRIVACY" > /tmp/snmp-state/snmpd.conf
        exec snmpd -f -Ln
    ')

ready=false
for _ in {1..30}; do
    if docker exec "$container" bash -eu -c '
        MIBS= snmpget -t 1 -r 0 -v3 -l authPriv -u "$SNMP_FIXTURE_USER" \
            -a SHA-256 -A "$SNMP_FIXTURE_AUTH" -x AES -X "$SNMP_FIXTURE_PRIVACY" \
            -Oqv udp:localhost:161 .1.3.6.1.2.1.1.6.0
    ' >/dev/null 2>&1; then
        ready=true
        break
    fi
    sleep 1
done
if [[ "$ready" != true ]]; then
    echo 'Net-SNMP did not become ready' >&2
    exit 1
fi

address=$(docker port "$container" 161/udp)
export SNMP_FIXTURE_PORT="${address##*:}"
cargo +stable test --locked --features probe-snmp --test phase5_snmp -- --ignored
