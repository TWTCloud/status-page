#!/usr/bin/env bash
set -euo pipefail

rustup toolchain install stable --profile minimal

umask 077
fixture=$(mktemp -d)
container="phase5-rabbitmq-${fixture##*.}"
cleanup() {
    docker rm --force --volumes "$container" >/dev/null 2>&1 || true
    rm -rf "$fixture"
}
trap cleanup EXIT

mkdir "$fixture/server"
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -sha256 -subj '/CN=RabbitMQ Fixture CA' \
    -addext 'basicConstraints=critical,CA:TRUE' -addext 'keyUsage=critical,keyCertSign,cRLSign' \
    -keyout "$fixture/ca.key" -out "$fixture/server/ca.pem" 2>/dev/null
openssl req -new -newkey rsa:2048 -nodes -sha256 -subj '/CN=localhost' \
    -keyout "$fixture/server/leaf.key" -out "$fixture/leaf.csr" 2>/dev/null
cat > "$fixture/leaf.ext" <<'EXT'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
EXT
openssl x509 -req -in "$fixture/leaf.csr" -CA "$fixture/server/ca.pem" -CAkey "$fixture/ca.key" \
    -CAcreateserial -days 2 -sha256 -extfile "$fixture/leaf.ext" -out "$fixture/server/leaf.pem" 2>/dev/null
openssl x509 -in "$fixture/server/leaf.pem" -outform DER -out "$fixture/leaf.der"

cat > "$fixture/server/rabbitmq.conf" <<'CONF'
listeners.tcp = none
listeners.ssl.default = 5671
ssl_options.cacertfile = /tmp/probe-fixture/ca.pem
ssl_options.certfile = /tmp/probe-fixture/leaf.pem
ssl_options.keyfile = /tmp/probe-fixture/leaf.key
CONF

RABBITMQ_DEFAULT_PASS=$(openssl rand -hex 32)
PHASE5_RABBITMQ_WRONG_PASSWORD=$(openssl rand -hex 32)
export RABBITMQ_DEFAULT_PASS PHASE5_RABBITMQ_WRONG_PASSWORD

image='rabbitmq:4-alpine@sha256:b88d9adc356e6b754d0e22610752aec36b9f79f472ed3bdc6b99fc7e898dca1b'
docker run --detach --name "$container" --publish 127.0.0.1::5671 \
    --env RABBITMQ_DEFAULT_USER=probe --env RABBITMQ_DEFAULT_PASS \
    --env RABBITMQ_CONFIG_FILE=/tmp/probe-fixture/rabbitmq.conf \
    --mount "type=bind,source=$fixture/server,target=/fixture,readonly" \
    --entrypoint sh "$image" -ec '
        mkdir -m 700 /tmp/probe-fixture
        cp /fixture/* /tmp/probe-fixture/
        chown -R rabbitmq:rabbitmq /tmp/probe-fixture
        chmod 600 /tmp/probe-fixture/*
        exec docker-entrypoint.sh rabbitmq-server
    ' >/dev/null

ready=false
# Let the broker create its cookie before the CLI starts, and run every
# diagnostic and provisioning command with the broker's identity.
rabbit_cli=(docker exec --user rabbitmq "$container")
for ((attempt = 0; attempt < 30; attempt++)); do
    if "${rabbit_cli[@]}" test -r /var/lib/rabbitmq/.erlang.cookie &&
        timeout 5s "${rabbit_cli[@]}" rabbitmq-diagnostics -q ping >/dev/null 2>&1 &&
        timeout 5s "${rabbit_cli[@]}" rabbitmq-diagnostics -q check_running >/dev/null 2>&1; then
        ready=true
        break
    fi
    if [[ $(docker inspect --format '{{.State.Running}}' "$container") != true ]]; then
        break
    fi
    sleep 1
done
if [[ "$ready" != true ]]; then
    printf '%s\n' 'RabbitMQ fixture did not become ready.' >&2
    docker inspect --format 'Container state {{.State.Status}}, exit code {{.State.ExitCode}}' "$container" >&2 || true
    docker logs --tail 60 "$container" 2>&1 |
        sed -E "s/$RABBITMQ_DEFAULT_PASS|$PHASE5_RABBITMQ_WRONG_PASSWORD/[redacted]/g" >&2 || true
    exit 1
fi

"${rabbit_cli[@]}" rabbitmqctl -q add_vhost probe-fixture
"${rabbit_cli[@]}" rabbitmqctl -q set_user_tags probe
"${rabbit_cli[@]}" rabbitmqctl -q clear_permissions -p / probe
"${rabbit_cli[@]}" rabbitmqctl -q set_permissions -p probe-fixture probe '^$' '^$' '^$'

address=$(docker port "$container" 5671/tcp)
export PHASE5_RABBITMQ_PORT="${address##*:}"
export PHASE5_RABBITMQ_PASSWORD="$RABBITMQ_DEFAULT_PASS"
export PHASE5_RABBITMQ_CA="$fixture/server/ca.pem"
export PHASE5_RABBITMQ_LEAF="$fixture/leaf.der"
cargo +stable test --locked --features probe-rabbitmq --test phase5_rabbitmq -- --ignored
