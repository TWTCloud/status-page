#!/usr/bin/env bash
set -euo pipefail

rustup toolchain install stable --profile minimal

umask 077
fixture=$(mktemp -d)
container="phase5-sqlserver-${fixture##*.}"
cleanup() {
    docker rm -f -v "$container" >/dev/null 2>&1 || true
    rm -rf "$fixture"
}
trap cleanup EXIT

mkdir "$fixture/mount"
make_ca() {
    local name=$1
    openssl req -new -x509 -newkey rsa:2048 -nodes -days 2 -sha256 -subj "/CN=$name" \
        -addext 'basicConstraints=critical,CA:TRUE' -addext 'keyUsage=critical,keyCertSign,cRLSign' \
        -keyout "$fixture/$name.key" -out "$fixture/$name.pem" 2>/dev/null
}
make_ca fixture-ca
make_ca unrelated-ca
cp "$fixture/fixture-ca.pem" "$fixture/mount/ca.pem"
openssl req -new -newkey rsa:2048 -nodes -sha256 -subj '/CN=localhost' \
    -keyout "$fixture/mount/server.key" -out "$fixture/server.csr" 2>/dev/null
cat > "$fixture/server.ext" <<'EXT'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
EXT
openssl x509 -req -in "$fixture/server.csr" -CA "$fixture/fixture-ca.pem" \
    -CAkey "$fixture/fixture-ca.key" -CAcreateserial -days 1 -sha256 \
    -extfile "$fixture/server.ext" -out "$fixture/mount/server.pem" 2>/dev/null

cat > "$fixture/mount/mssql.conf" <<'CONF'
[network]
forceencryption = 1
tlscert = /var/opt/mssql/fixture-tls/server.pem
tlskey = /var/opt/mssql/fixture-tls/server.key
tlsprotocols = 1.2
CONF

MSSQL_SA_PASSWORD="Aa1!$(openssl rand -hex 24)"
SQLSERVER_FIXTURE_PASSWORD="Aa1!$(openssl rand -hex 24)"
SQLSERVER_FIXTURE_WRONG_PASSWORD="Aa1!$(openssl rand -hex 24)"
if [[ ${GITHUB_ACTIONS:-} == true ]]; then
    printf '::add-mask::%s\n' "$MSSQL_SA_PASSWORD" "$SQLSERVER_FIXTURE_PASSWORD" "$SQLSERVER_FIXTURE_WRONG_PASSWORD"
fi
export MSSQL_SA_PASSWORD

image='mcr.microsoft.com/mssql/server:2022-latest@sha256:aa8b3d8c1fcfbc2613c30c9f47df4cdb83cca7d1af3793809be23d9268dc8aff'
docker run --detach --name "$container" --publish 127.0.0.1::1433 \
    --env ACCEPT_EULA=Y --env MSSQL_PID=Developer --env MSSQL_SA_PASSWORD \
    --mount "type=bind,source=$fixture/mount,target=/fixture,readonly" \
    --user 0 --entrypoint /bin/bash "$image" -ec '
        install -d -o mssql -g root -m 0700 /var/opt/mssql/fixture-tls
        install -o mssql -g root -m 0600 /fixture/server.key /var/opt/mssql/fixture-tls/server.key
        install -o mssql -g root -m 0600 /fixture/server.pem /var/opt/mssql/fixture-tls/server.pem
        install -o mssql -g root -m 0644 /fixture/mssql.conf /var/opt/mssql/mssql.conf
        install -m 0644 /fixture/ca.pem /usr/local/share/ca-certificates/phase5-fixture.crt
        update-ca-certificates >/dev/null
        exec runuser -u mssql -- /opt/mssql/bin/launch_sqlservr.sh /opt/mssql/bin/sqlservr
    ' >/dev/null

sqlcmd() {
    SQLCMDPASSWORD="$MSSQL_SA_PASSWORD" timeout 6s docker exec -i --env SQLCMDPASSWORD "$container" \
        /opt/mssql-tools18/bin/sqlcmd -S tcp:localhost,1433 -U sa -N -l 3 -t 3 -b "$@"
}
ready=0
for ((attempt = 0; attempt < 60; attempt++)); do
    if sqlcmd -Q 'SET NOCOUNT ON; SELECT 1' </dev/null >/dev/null 2>&1; then
        ready=1
        break
    fi
    if [[ $(docker inspect --format '{{.State.Running}}' "$container") != true ]]; then
        break
    fi
    sleep 1
done
if (( ! ready )); then
    echo 'SQL Server fixture did not become ready over verified TLS' >&2
    exit 1
fi

sqlcmd >/dev/null <<SQL
CREATE DATABASE fixture;
GO
CREATE LOGIN probe_reader WITH PASSWORD = '$SQLSERVER_FIXTURE_PASSWORD', CHECK_POLICY = OFF;
GO
USE fixture;
CREATE USER probe_reader FOR LOGIN probe_reader;
CREATE TABLE dbo.sample (
    id int NOT NULL PRIMARY KEY, value nvarchar(100) NOT NULL,
    wide decimal(20,0), fraction float, active bit, optional int
);
INSERT INTO dbo.sample (id, value, wide, fraction, active, optional)
VALUES (1, N'row''; --', 18446744073709551615, 1.5, 1, NULL);
GRANT SELECT ON dbo.sample TO probe_reader;
GO
SQL
unset MSSQL_SA_PASSWORD

port=$(docker port "$container" 1433/tcp)
export SQLSERVER_FIXTURE_PORT="${port##*:}"
export SQLSERVER_FIXTURE_CA="$fixture/fixture-ca.pem"
export SQLSERVER_FIXTURE_WRONG_CA="$fixture/unrelated-ca.pem"
export SQLSERVER_FIXTURE_PASSWORD SQLSERVER_FIXTURE_WRONG_PASSWORD
cargo +stable test --locked --features probe-sqlserver --test phase5_sqlserver -- --ignored
