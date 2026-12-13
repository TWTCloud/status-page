#!/usr/bin/env bash
set -euo pipefail

rustup toolchain install stable --profile minimal

fixture_dir=$(mktemp -d)
container="phase5-postgres-${fixture_dir##*.}"
cleanup() {
  docker rm -f "$container" >/dev/null 2>&1 || true
  rm -rf "$fixture_dir"
}
trap cleanup EXIT
umask 077

mkdir "$fixture_dir/server"
openssl req -new -x509 -newkey rsa:2048 -nodes -days 2 -subj '/CN=PostgreSQL Fixture CA' \
  -addext 'basicConstraints=critical,CA:TRUE' -addext 'keyUsage=critical,keyCertSign,cRLSign' \
  -keyout "$fixture_dir/ca.key" -out "$fixture_dir/ca.pem" 2>/dev/null
openssl req -new -newkey rsa:2048 -nodes -subj '/CN=localhost' \
  -keyout "$fixture_dir/server/leaf.key" -out "$fixture_dir/leaf.csr" 2>/dev/null
cat > "$fixture_dir/leaf.ext" <<'EXT'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
EXT
openssl x509 -req -in "$fixture_dir/leaf.csr" -CA "$fixture_dir/ca.pem" \
  -CAkey "$fixture_dir/ca.key" -CAcreateserial -days 1 -extfile "$fixture_dir/leaf.ext" \
  -out "$fixture_dir/server/leaf.pem"
openssl x509 -in "$fixture_dir/server/leaf.pem" -outform DER -out "$fixture_dir/leaf.der"

cat > "$fixture_dir/server/pg_hba.conf" <<'HBA'
local   all      postgres                          trust
hostssl fixture  postgres,probe_reader 0.0.0.0/0     scram-sha-256
hostssl fixture  postgres,probe_reader ::/0          scram-sha-256
HBA

POSTGRES_PASSWORD=$(openssl rand -hex 32)
POSTGRES_FIXTURE_PASSWORD=$(openssl rand -hex 32)
export POSTGRES_PASSWORD POSTGRES_FIXTURE_PASSWORD

image='postgres:17-alpine@sha256:69bacad2d537e24ac7f3e54cf875c3f0c2e8a985a40db3f63d27ab777748cd67'
docker run --detach --rm --name "$container" --publish 127.0.0.1::5432 \
  --env POSTGRES_DB=fixture --env POSTGRES_PASSWORD --env POSTGRES_FIXTURE_PASSWORD \
  --mount "type=bind,source=$fixture_dir/server,target=/fixture,readonly" \
  --entrypoint bash "$image" -ec '
    install -o postgres -g postgres -m 0600 /fixture/leaf.key /tmp/leaf.key
    install -o postgres -g postgres -m 0644 /fixture/leaf.pem /tmp/leaf.pem
    install -o postgres -g postgres -m 0644 /fixture/pg_hba.conf /tmp/pg_hba.conf
    exec docker-entrypoint.sh postgres -c ssl=on -c ssl_cert_file=/tmp/leaf.pem \
      -c ssl_key_file=/tmp/leaf.key -c hba_file=/tmp/pg_hba.conf -c password_encryption=scram-sha-256
  ' >/dev/null

# The temporary server in the entrypoint only listens on its Unix socket.
ready=false
for ((attempt = 0; attempt < 60; attempt++)); do
  if docker exec "$container" pg_isready -h 127.0.0.1 -U postgres -d fixture -t 1 >/dev/null; then
    ready=true
    break
  fi
  sleep 1
done
if [[ "$ready" != true ]]; then
  echo 'PostgreSQL fixture did not become ready' >&2
  exit 1
fi

docker exec -i "$container" psql --no-psqlrc --quiet --set=ON_ERROR_STOP=1 -U postgres -d fixture <<'SQL'
\getenv probe_password POSTGRES_FIXTURE_PASSWORD
CREATE ROLE probe_reader LOGIN PASSWORD :'probe_password';
REVOKE ALL ON DATABASE fixture FROM PUBLIC;
REVOKE ALL ON SCHEMA public FROM PUBLIC;
GRANT CONNECT ON DATABASE fixture TO probe_reader;
CREATE SCHEMA checks;
GRANT USAGE ON SCHEMA checks TO probe_reader;
CREATE TABLE checks.sample (id integer PRIMARY KEY, value text, active boolean, optional integer);
INSERT INTO checks.sample VALUES (1, 'sample''; --', true, NULL);
CREATE VIEW checks.slow_sample AS SELECT pg_sleep(10) IS NULL AS value FROM checks.sample;
GRANT SELECT ON checks.sample, checks.slow_sample TO probe_reader;
SQL

fixture_addr=$(docker port "$container" 5432/tcp)
export POSTGRES_FIXTURE_PORT="${fixture_addr##*:}"
export POSTGRES_FIXTURE_CA="$fixture_dir/ca.pem"
export POSTGRES_FIXTURE_LEAF_DER="$fixture_dir/leaf.der"
export POSTGRES_FIXTURE_ADMIN_PASSWORD="$POSTGRES_PASSWORD"
cargo +stable test --locked --features probe-postgres --test phase5_postgres -- --ignored
