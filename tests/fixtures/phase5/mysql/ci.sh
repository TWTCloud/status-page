#!/usr/bin/env bash
set -euo pipefail

rustup toolchain install stable --profile minimal

umask 077
fixture=$(mktemp -d)
container=''
cleanup() {
    if [[ -n "$container" ]]; then
        docker rm -f -v "$container" >/dev/null 2>&1 || true
    fi
    rm -rf "$fixture"
}
trap cleanup EXIT

mkdir -m 755 "$fixture/tls"
make_ca() {
    local name=$1
    openssl req -x509 -newkey rsa:2048 -nodes -days 2 -sha256 -subj "/CN=$name" \
        -addext 'basicConstraints=critical,CA:TRUE' -addext 'keyUsage=critical,keyCertSign,cRLSign' \
        -keyout "$fixture/$name.key" -out "$fixture/$name.pem" 2>/dev/null
}
make_ca fixture-ca
make_ca unrelated-ca
cp "$fixture/fixture-ca.pem" "$fixture/tls/ca.pem"
openssl req -new -newkey rsa:2048 -nodes -sha256 -subj '/CN=localhost' \
    -keyout "$fixture/tls/server.key" -out "$fixture/server.csr" 2>/dev/null
cat > "$fixture/server.ext" <<'EXT'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
EXT
openssl x509 -req -in "$fixture/server.csr" -CA "$fixture/fixture-ca.pem" \
    -CAkey "$fixture/fixture-ca.key" -CAcreateserial -days 2 -sha256 \
    -extfile "$fixture/server.ext" -out "$fixture/tls/server.pem" 2>/dev/null
# Both images drop privileges before reading the dedicated, read-only mount.
chmod 644 "$fixture/tls/"{ca.pem,server.key,server.pem}

run_fixture() {
    local engine=$1 image=$2 password_var=$3 client=$4
    shift 4
    local tls_args=("$@")
    local root_password probe_password wrong_password port ready
    root_password=$(openssl rand -hex 24)
    probe_password=$(openssl rand -hex 24)
    wrong_password=$(openssl rand -hex 24)

    cat > "$fixture/10-probe.sql" <<SQL
CREATE DATABASE probe_test;
CREATE TABLE probe_test.sample (value VARCHAR(100) NOT NULL);
INSERT INTO probe_test.sample (value) VALUES ('row; ''one''');
CREATE USER 'probe'@'%' IDENTIFIED BY '$probe_password' REQUIRE SSL;
GRANT SELECT ON probe_test.sample TO 'probe'@'%';
SQL
    chmod 644 "$fixture/10-probe.sql"
    container="phase5-db-$(openssl rand -hex 8)"
    printf 'Starting %s\n' "$engine"
    docker run --detach --name "$container" --publish 127.0.0.1::3306 \
        --env "$password_var=$root_password" \
        --mount "type=bind,src=$fixture/tls,dst=/fixture-tls,readonly" \
        --mount "type=bind,src=$fixture/10-probe.sql,dst=/docker-entrypoint-initdb.d/10-probe.sql,readonly" \
        "$image" --require-secure-transport=ON --local-infile=OFF \
        --ssl-ca=/fixture-tls/ca.pem --ssl-cert=/fixture-tls/server.pem --ssl-key=/fixture-tls/server.key \
        >/dev/null

    ready=0
    for ((attempt = 0; attempt < 60; attempt++)); do
        # TCP excludes the temporary, socket-only bootstrap server.
        if MYSQL_PWD="$probe_password" timeout 5s docker exec --env MYSQL_PWD "$container" "$client" \
            --host=127.0.0.1 --protocol=TCP --connect-timeout=2 --user=probe \
            --ssl-ca=/fixture-tls/ca.pem "${tls_args[@]}" \
            --execute='SELECT value FROM probe_test.sample LIMIT 1' >/dev/null 2>&1; then
            ready=1
            break
        fi
        sleep 1
    done
    if (( ! ready )); then
        printf '%s did not become ready over verified TLS\n' "$engine" >&2
        return 1
    fi

    port=$(docker port "$container" 3306/tcp)
    printf 'Running live tests for %s\n' "$engine"
    PHASE5_MYSQL_PORT="${port##*:}" \
        PHASE5_MYSQL_PASSWORD="$probe_password" \
        PHASE5_MYSQL_WRONG_PASSWORD="$wrong_password" \
        PHASE5_MYSQL_CA="$(<"$fixture/fixture-ca.pem")" \
        PHASE5_MYSQL_WRONG_CA="$(<"$fixture/unrelated-ca.pem")" \
        cargo +stable test --locked --features probe-mysql --test phase5_mysql -- --ignored
    docker rm -f -v "$container" >/dev/null
    container=''
}

run_fixture 'MySQL 8.4' \
    'mysql:8.4@sha256:32e5836cf9530d670b55a27114f647c7d6bca27efacb87b47f83b41e7362c378' \
    MYSQL_ROOT_PASSWORD mysql --ssl-mode=VERIFY_IDENTITY
run_fixture 'MariaDB 11.4' \
    'mariadb:11.4@sha256:221c31c85c2243416cd7067326bc803694243bcf1d1edd3e655bee3e3124a476' \
    MARIADB_ROOT_PASSWORD mariadb --ssl --ssl-verify-server-cert
