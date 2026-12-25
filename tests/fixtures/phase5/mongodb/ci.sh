#!/usr/bin/env bash
set -euo pipefail

rustup toolchain install stable --profile minimal

fixture_dir=$(mktemp -d)
container="phase5-mongodb-${fixture_dir##*.}"
cleanup() {
  docker rm -fv "$container" >/dev/null 2>&1 || true
  rm -rf "$fixture_dir"
}
trap cleanup EXIT
umask 077

mkdir "$fixture_dir/server"
openssl req -new -x509 -newkey rsa:2048 -nodes -days 2 -subj '/CN=MongoDB Fixture CA' \
  -addext 'basicConstraints=critical,CA:TRUE' -addext 'keyUsage=critical,keyCertSign,cRLSign' \
  -keyout "$fixture_dir/ca.key" -out "$fixture_dir/server/ca.pem" 2>/dev/null
openssl req -new -newkey rsa:2048 -nodes -subj '/CN=localhost' \
  -keyout "$fixture_dir/leaf.key" -out "$fixture_dir/leaf.csr" 2>/dev/null
cat > "$fixture_dir/leaf.ext" <<'EXT'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth,clientAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
EXT
openssl x509 -req -in "$fixture_dir/leaf.csr" -CA "$fixture_dir/server/ca.pem" \
  -CAkey "$fixture_dir/ca.key" -CAcreateserial -days 1 -extfile "$fixture_dir/leaf.ext" \
  -out "$fixture_dir/leaf.pem"
openssl x509 -in "$fixture_dir/leaf.pem" -outform DER -out "$fixture_dir/leaf.der"
cat "$fixture_dir/leaf.key" "$fixture_dir/leaf.pem" > "$fixture_dir/server/server.pem"

MONGO_FIXTURE_ADMIN_PASSWORD=$(openssl rand -hex 32)
MONGO_FIXTURE_PASSWORD=$(openssl rand -hex 32)
MONGO_FIXTURE_WRONG_PASSWORD=$(openssl rand -hex 32)
export MONGO_FIXTURE_ADMIN_PASSWORD MONGO_FIXTURE_PASSWORD MONGO_FIXTURE_WRONG_PASSWORD

cat > "$fixture_dir/server/bootstrap.js" <<'JS'
const admin = db.getSiblingDB("admin");
const fixture = db.getSiblingDB("fixture");
const password = process.env.MONGO_FIXTURE_ADMIN_PASSWORD;
admin.createUser({
  user: "bootstrap",
  pwd: password,
  mechanisms: ["SCRAM-SHA-256"],
  roles: ["root"],
});
admin.auth("bootstrap", password);
fixture.sample.insertOne({ state: "ready" });
fixture.createUser({
  user: "probe_reader",
  pwd: process.env.MONGO_FIXTURE_PASSWORD,
  mechanisms: ["SCRAM-SHA-256"],
  roles: ["read"],
});
admin.runCommand({ dropUser: "bootstrap" });
JS

image='mongo:8.0@sha256:a41c17abd625b1417858c7c316906cf295f219a8d2fa19340b96be04b3233908'
docker run --detach --name "$container" --publish 127.0.0.1::27017 \
  --mount "type=bind,source=$fixture_dir/server,target=/fixture,readonly" \
  --entrypoint bash "$image" -ec '
    install -o mongodb -g mongodb -m 0600 /fixture/server.pem /tmp/server.pem
    install -o mongodb -g mongodb -m 0644 /fixture/ca.pem /tmp/ca.pem
    exec docker-entrypoint.sh mongod --bind_ip_all --auth --tlsMode requireTLS \
      --tlsCertificateKeyFile /tmp/server.pem --tlsCAFile /tmp/ca.pem \
      --tlsAllowConnectionsWithoutCertificates
  ' >/dev/null

# The image sets HOME=/data/db. Before starting mongod, its entrypoint chowns that directory file
# by file under `set -e`, while mongosh writes and removes lock files under HOME: one removed in
# between stops the container. Keep our shell out of the data directory.
shell_args=(env HOME=/tmp mongosh --norc --quiet --host 127.0.0.1 --tls --tlsCAFile /tmp/ca.pem)
ready=false
for ((attempt = 0; attempt < 30; attempt++)); do
  if timeout 3s docker exec "$container" "${shell_args[@]}" \
    --eval 'db.runCommand({ping: 1})' >"$fixture_dir/readiness.log" 2>&1; then
    ready=true
    break
  fi
  if [[ $(docker inspect --format '{{.State.Running}}' "$container") != true ]]; then
    break
  fi
  sleep 1
done
if [[ "$ready" != true ]]; then
  echo 'MongoDB fixture did not become ready' >&2
  cat "$fixture_dir/readiness.log" >&2
  docker logs --tail 30 "$container" >&2 || true
  exit 1
fi

# Use MongoDB's localhost exception to create the first user, then remove it.
timeout 15s docker exec --env MONGO_FIXTURE_ADMIN_PASSWORD --env MONGO_FIXTURE_PASSWORD "$container" \
  "${shell_args[@]}" --file /fixture/bootstrap.js >/dev/null 2>&1 || {
    echo 'MongoDB fixture bootstrap failed' >&2
    exit 1
  }

# The race above only shows now and then; this fails on every run if the shell writes there again.
docker exec "$container" test ! -e /data/db/.mongodb || {
  echo 'The fixture shell wrote into the MongoDB data directory' >&2
  exit 1
}

fixture_addr=$(docker port "$container" 27017/tcp)
export MONGO_FIXTURE_PORT="${fixture_addr##*:}"
export MONGO_FIXTURE_CA="$fixture_dir/server/ca.pem"
export MONGO_FIXTURE_LEAF="$fixture_dir/leaf.der"
unset MONGO_FIXTURE_ADMIN_PASSWORD
cargo +stable test --locked --features probe-mongodb --test phase5_mongodb -- --ignored
