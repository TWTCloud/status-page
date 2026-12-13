#!/usr/bin/env bash
set -euo pipefail

rustup toolchain install stable --profile minimal

umask 077
work=$(mktemp -d)
container=''
cleanup() {
    if [[ -n "$container" ]]; then
        docker rm --force --volumes "$container" >/dev/null 2>&1 || true
    fi
    rm -rf "$work"
}
trap cleanup EXIT

make_ca() {
    local name=$1
    openssl req -x509 -newkey rsa:2048 -nodes -days 2 -sha256 \
        -subj "/CN=$name" -addext 'basicConstraints=critical,CA:TRUE' \
        -addext 'keyUsage=critical,keyCertSign,cRLSign' \
        -keyout "$work/$name.key" -out "$work/$name.pem" 2>/dev/null
}
make_ca fixture-ca
make_ca unrelated-ca
openssl req -new -newkey rsa:2048 -nodes -subj '/CN=localhost' \
    -keyout "$work/redis.key" -out "$work/redis.csr" 2>/dev/null
cat > "$work/redis.ext" <<'EXTENSIONS'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
EXTENSIONS
openssl x509 -req -in "$work/redis.csr" -CA "$work/fixture-ca.pem" -CAkey "$work/fixture-ca.key" \
    -CAcreateserial -days 2 -sha256 -extfile "$work/redis.ext" -out "$work/redis.pem"
openssl x509 -in "$work/redis.pem" -outform DER -out "$work/redis.der"
rm "$work/fixture-ca.key" "$work/unrelated-ca.key"

probe_password=$(openssl rand -hex 32)
seed_password=$(openssl rand -hex 32)
wrong_password=$(openssl rand -hex 32)
acl_hash() {
    printf '%s' "$1" | openssl dgst -sha256 -r | cut -d ' ' -f1
}
{
    printf 'user default reset off\n'
    printf 'user monitor reset on #%s +auth +select +ping +exists %%R~probe:*\n' "$(acl_hash "$probe_password")"
    printf 'user seed reset on #%s +auth +select +ping +set ~probe:present\n' "$(acl_hash "$seed_password")"
} > "$work/users.acl"

image='redis:7.4-alpine@sha256:7f7d30b7fdd09467bac58198a1f166dd69789d348d4fe859cccb20e0cf287fbe'
container=$(docker run --detach --publish 127.0.0.1::6379 --user "$(id -u):$(id -g)" \
    --mount "type=bind,source=$work,target=/fixture,readonly" "$image" redis-server \
    --port 0 --tls-port 6379 --tls-cert-file /fixture/redis.pem --tls-key-file /fixture/redis.key \
    --tls-ca-cert-file /fixture/fixture-ca.pem --tls-auth-clients no --aclfile /fixture/users.acl \
    --save '' --appendonly no)

seed_cli=(docker exec --env REDISCLI_AUTH "$container" redis-cli --tls --cacert /fixture/fixture-ca.pem
    --sni localhost -h 127.0.0.1 -p 6379 --user seed -n 1 --raw)
ready=false
for ((attempt = 0; attempt < 30; attempt++)); do
    if [[ $(REDISCLI_AUTH="$seed_password" timeout 2s "${seed_cli[@]}" PING 2>/dev/null) == PONG ]]; then
        ready=true
        break
    fi
    sleep 1
done
if [[ "$ready" != true ]]; then
    printf '%s\n' 'Redis TLS fixture did not become ready.' >&2
    docker inspect --format 'Container state {{.State.Status}}, exit code {{.State.ExitCode}}' "$container" >&2 || true
    exit 1
fi
[[ $(REDISCLI_AUTH="$seed_password" timeout 5s "${seed_cli[@]}" SET probe:present seeded) == OK ]]

address=$(docker port "$container" 6379/tcp)
export PHASE5_REDIS_PORT="${address##*:}"
export PHASE5_REDIS_PASSWORD="$probe_password"
export PHASE5_REDIS_WRONG_PASSWORD="$wrong_password"
export PHASE5_REDIS_CA="$work/fixture-ca.pem"
export PHASE5_REDIS_WRONG_CA="$work/unrelated-ca.pem"
export PHASE5_REDIS_LEAF="$work/redis.der"
cargo +stable test --locked --features probe-redis --test phase5_redis -- --ignored
