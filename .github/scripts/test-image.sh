#!/usr/bin/env bash
set -euo pipefail

image="$1"
arch="$2"
mode="${3:-full}"
[[ "$mode" == full || "$mode" == --onboarding-only ]]
scripts="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
work="$(mktemp -d)"
container="twt-status-test-$arch-${work##*.}"
volume="$container"
onboarding="$container-setup"
onboarding_env="$container-setup-env"
fixture_pid=""
edge_pid=""
agent="$container-agent"

cleanup() {
  local status=$?
  if ((status != 0)) && docker container inspect "$container" >/dev/null 2>&1; then
    docker logs "$container" >&2 || true
  fi
  if ((status != 0)) && docker container inspect "$agent" >/dev/null 2>&1; then
    docker logs "$agent" >&2 || true
  fi
  if [[ -n "$fixture_pid" ]]; then
    kill "$fixture_pid" 2>/dev/null || true
    wait "$fixture_pid" 2>/dev/null || true
  fi
  if [[ -n "$edge_pid" ]]; then
    kill "$edge_pid" 2>/dev/null || true
    wait "$edge_pid" 2>/dev/null || true
  fi
  docker rm -fv "$agent" >/dev/null 2>&1 || true
  docker volume rm -f "$agent" >/dev/null 2>&1 || true
  docker rm -fv "$onboarding" >/dev/null 2>&1 || true
  docker volume rm -f "$onboarding" >/dev/null 2>&1 || true
  docker rm -fv "$onboarding_env" >/dev/null 2>&1 || true
  docker volume rm -f "$onboarding_env" >/dev/null 2>&1 || true
  docker rm -fv "$container" >/dev/null 2>&1 || true
  docker volume rm -f "$volume" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

hardening=(--read-only --cap-drop ALL --security-opt no-new-privileges:true)

test_onboarding() {
  local target="$1"
  local trusted_proxies="$2"
  local port="${TWT_STATUS_ONBOARDING_TEST_PORT:-8787}"
  local -a options=("${hardening[@]}")
  if [[ -n "$trusted_proxies" ]]; then
    # Also an installation of 1.3.0 that keeps the previous administration.
    options+=(--env "TWT_STATUS_TRUSTED_PROXIES=$trusted_proxies" --env STATUS_PAGE_CONSOLE=0)
  fi
  docker run -d --name "$target" "${options[@]}" \
    --sysctl 'net.ipv4.ping_group_range=65532 65532' --health-interval 1s \
    --env TWT_STATUS_UPDATE_CHECK=0 \
    --publish "127.0.0.1:$port:8788" \
    --publish "127.0.0.1::8787" \
    --mount "type=volume,source=$target,target=/var/lib/twt-status" \
    "$image" >/dev/null
  python3 "$scripts/test-image-onboarding.py" "$target" "$trusted_proxies"
  docker stop --time 10 "$target" >/dev/null
  [[ "$(docker inspect --format '{{.State.ExitCode}}' "$target")" == "0" ]]
  docker rm "$target" >/dev/null
  docker volume rm "$target" >/dev/null
}

test_onboarding_variants() {
  test_onboarding "$onboarding" ""
  test_onboarding "$onboarding_env" "192.0.2.10/32,2001:db8::10/128"
}

[[ "$(docker image inspect --format '{{.Config.User}}' "$image")" == "65532:65532" ]]
if [[ "$mode" == --onboarding-only ]]; then
  test_onboarding_variants
  exit
fi

docker create --name "$container" "$image" >/dev/null
docker export "$container" > "$work/rootfs.tar"
docker rm -v "$container" >/dev/null

python3 - "$work/rootfs.tar" "$arch" <<'PY'
import os
import sys
import tarfile

writable = []
with tarfile.open(sys.argv[1]) as archive:
    for member in archive:
        if not member.isdir():
            continue
        write_bit = 0o002
        if member.uid == 65532:
            write_bit = 0o200
        elif member.gid == 65532:
            write_bit = 0o020
        if member.mode & write_bit:
            writable.append(member.name)
    # Volumes created up to 1.3.0 are mounted on the former name.
    data_dirs = ["var/lib/status-page", "var/lib/twt-status"]
    assert sorted(writable) == data_dirs, writable
    for name in data_dirs:
        data = archive.getmember(name)
        assert (data.uid, data.gid, data.mode) == (65532, 65532, 0o700), name
    config_dir = archive.getmember("etc/twt-status")
    assert (config_dir.uid, config_dir.gid, config_dir.mode) == (0, 0, 0o755), config_dir.mode
    assert "etc/twt-status/settings.json" not in archive.getnames()
print(f"Uncompressed image filesystem ({sys.argv[2]}): {os.path.getsize(sys.argv[1])} bytes")
PY

data_mount=(--mount "type=volume,source=$volume,target=/var/lib/twt-status")
settings_mount=(--mount "type=bind,source=$scripts/../../examples/settings.example.json,target=/etc/twt-status/settings.json,readonly")
docker run --rm "${hardening[@]}" "$image" check-settings
test_onboarding_variants

gateway="$(docker network inspect --format '{{(index .IPAM.Config 0).Gateway}}' bridge)"
python3 - "$gateway" > "$work/http-port" <<'PY' &
from http.server import BaseHTTPRequestHandler, HTTPServer
import sys

class Fixture(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b"ok\n")

with HTTPServer((sys.argv[1], 0), Fixture) as server:
    print(server.server_port, flush=True)
    server.serve_forever()
PY
fixture_pid=$!
for ((attempt = 0; attempt < 40; attempt++)); do
  [[ -s "$work/http-port" ]] && break
  kill -0 "$fixture_pid"
  sleep 0.25
done
read -r fixture_port < "$work/http-port"

wait_for_health() {
  local address code attempt
  address="$(docker port "$container" 8787/tcp)"
  for ((attempt = 0; attempt < 40; attempt++)); do
    code="$(curl --silent --max-time 2 --output "$work/health.json" --write-out '%{http_code}' \
      "http://$address/healthz" || true)"
    if [[ "$code" == "200" && "$(docker inspect --format '{{.State.Health.Status}}' "$container")" == "healthy" ]]; then
      python3 -c 'import json, sys; assert json.load(sys.stdin)["database"] == "ok"' < "$work/health.json"
      echo "/healthz returned 200 with database ok and Docker reports healthy."
      return
    fi
    [[ "$(docker inspect --format '{{.State.Running}}' "$container")" == "true" ]] || break
    sleep 0.25
  done
  echo "The container did not become healthy." >&2
  return 1
}

stop_server() {
  docker stop --time 10 "$container" >/dev/null
  [[ "$(docker inspect --format '{{.State.ExitCode}}' "$container")" == "0" ]]
}

# Exercise the existing file-based deployment separately from onboarding.
docker run -d --name "$container" "${hardening[@]}" "${data_mount[@]}" "${settings_mount[@]}" \
  --sysctl 'net.ipv4.ping_group_range=65532 65532' --add-host "fixture.example.com:$gateway" \
  --health-interval 1s -p 127.0.0.1::8787 "$image" >/dev/null
wait_for_health
legacy_address="$(docker port "$container" 8787/tcp)"
legacy_setup_status="$(curl --silent --max-time 2 --output /dev/null --write-out '%{http_code}' \
  "http://$legacy_address/setup")"
[[ "$legacy_setup_status" == "404" ]]
legacy_logs="$(docker logs "$container" 2>&1)"
[[ "$legacy_logs" != *'"event":"setup_code"'* ]]
stop_server

cat > "$work/monitors.json" <<JSON
{
  "monitors": [
    {"name": "http-fixture", "interval": 20, "timeout": 2,
     "kind": {"type": "http", "spec": {"url": "http://fixture.example.com:$fixture_port/"}}},
    {"name": "ping-loopback", "interval": 20, "timeout": 2,
     "kind": {"type": "ping", "spec": {"host": "127.0.0.1", "packet_count": 3}}}
  ]
}
JSON
volume_path="$(docker volume inspect --format '{{.Mountpoint}}' "$volume")"
# On the Linux runner, stage the private import as the image user and read the
# live WAL database in place so the check sees committed heartbeats.
sudo -n install -o 65532 -g 65532 -m 0600 "$work/monitors.json" "$volume_path/monitors.json"
docker run --rm "${hardening[@]}" "${data_mount[@]}" "${settings_mount[@]}" \
  "$image" import /var/lib/twt-status/monitors.json
docker start "$container" >/dev/null
wait_for_health

sudo -n python3 - "$volume_path/status-page.sqlite3" <<'PY'
from contextlib import closing
from pathlib import Path
import sqlite3
import sys
import time

query = """
    SELECT m.name, count(h.uuid), count(CASE WHEN h.status = 1 THEN 1 END),
           count(DISTINCT CASE WHEN h.status = 1 THEN h.time END)
    FROM monitor AS m
    JOIN organization AS o ON o.id = m.org_id
    LEFT JOIN heartbeat AS h ON h.org_id = m.org_id AND h.monitor_id = m.id
    WHERE o.slug = 'default'
    GROUP BY m.id
    ORDER BY m.name
"""
deadline = time.monotonic() + 60
with closing(sqlite3.connect(Path(sys.argv[1]).as_uri() + "?mode=ro", uri=True, timeout=3)) as db:
    while True:
        beats = db.execute(query).fetchall()
        assert [row[0] for row in beats] == ["http-fixture", "ping-loopback"], beats
        ready = all(up == total and times >= 2 for _, total, up, times in beats)
        if ready or any(up != total for _, total, up, _ in beats) or time.monotonic() >= deadline:
            break
        time.sleep(1)

for name, total, up, _ in beats:
    print(f"{name}: {up} UP heartbeats ({total} total)")
assert ready, "Each monitor must record two successful checks at distinct times"
PY
wait_for_health
stop_server

# Give the agent a separate private volume and route its HTTPS control
# traffic to the same server image through a fixture CA.
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj '/CN=Image test CA' \
  -addext 'basicConstraints=critical,CA:TRUE' -addext 'keyUsage=critical,keyCertSign,cRLSign' \
  -keyout "$work/ca.key" -out "$work/ca.pem" >/dev/null 2>&1
openssl req -new -newkey rsa:2048 -nodes -subj '/CN=fixture.example.com' \
  -keyout "$work/edge.key" -out "$work/edge.csr" >/dev/null 2>&1
printf '%s\n' 'subjectAltName=DNS:fixture.example.com' 'extendedKeyUsage=serverAuth' > "$work/edge.ext"
openssl x509 -req -in "$work/edge.csr" -CA "$work/ca.pem" -CAkey "$work/ca.key" -CAcreateserial \
  -days 1 -extfile "$work/edge.ext" -out "$work/edge.pem" >/dev/null 2>&1
chmod 0444 "$work/ca.pem"

sudo -n python3 - "$volume_path/status-page.sqlite3" "$work" <<'PY'
from contextlib import closing
from hashlib import sha256
from pathlib import Path
import os
import secrets
import sqlite3
import sys

token = secrets.token_urlsafe(32)
os.umask(0o077)
path = Path(sys.argv[2]) / "agent-token"
path.write_text(token + "\n")
os.chown(path, 65532, 65532)
with closing(sqlite3.connect(sys.argv[1])) as db, db:
    db.execute("PRAGMA foreign_keys = ON")
    org = db.execute("SELECT id FROM organization WHERE slug = 'default'").fetchone()[0]
    account = db.execute(
        "INSERT INTO account (email, password_hash, created_at) VALUES ('owner@example.com', '', unixepoch())"
    ).lastrowid
    db.execute(
        "INSERT INTO membership (org_id, account_id, role, created_at) VALUES (?, ?, 'owner', unixepoch())",
        (org, account),
    )
    collector = db.execute(
        "INSERT INTO location (org_id, name, kind) VALUES (?, 'Image test agent', 'agent')", (org,)
    ).lastrowid
    db.execute(
        "INSERT INTO api_token (org_id, name, hash, scope, agent_id, issued_by) VALUES (?, 'Image test', ?, 'agent', ?, ?)",
        (org, sha256(token.encode()).digest(), collector, account),
    )
    db.execute("UPDATE monitor SET location_id = ? WHERE org_id = ? AND name = 'http-fixture'", (collector, org))
PY

docker start "$container" >/dev/null
wait_for_health
address="$(docker port "$container" 8787/tcp)"
python3 - "$gateway" "${address##*:}" "$work" > "$work/edge-port" <<'PY' &
from contextlib import closing
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import ssl
import sys

work = Path(sys.argv[3])

class Edge(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def proxy(self):
        data = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        with closing(HTTPConnection("127.0.0.1", int(sys.argv[2]), timeout=35)) as upstream:
            upstream.request(self.command, self.path, data, dict(self.headers))
            result = upstream.getresponse()
            body = result.read()
            self.send_response(result.status)
            for name, value in result.getheaders():
                if name.lower() not in ("connection", "transfer-encoding", "content-length"):
                    self.send_header(name, value)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    do_GET = proxy
    do_POST = proxy

with ThreadingHTTPServer((sys.argv[1], 0), Edge) as server:
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(work / "edge.pem", work / "edge.key")
    server.socket = tls.wrap_socket(server.socket, server_side=True)
    print(server.server_port, flush=True)
    server.serve_forever()
PY
edge_pid=$!
for ((attempt = 0; attempt < 40; attempt++)); do
  [[ -s "$work/edge-port" ]] && break
  kill -0 "$edge_pid"
  sleep 0.25
done
read -r edge_port < "$work/edge-port"
docker run -d --name "$agent" "${hardening[@]}" --no-healthcheck --memory 128m --pids-limit 128 \
  --add-host "fixture.example.com:$gateway" \
  --mount "type=volume,source=$agent,target=/var/lib/twt-status" \
  --mount "type=bind,source=$work/agent-token,target=/run/secrets/agent-token,readonly" \
  --mount "type=bind,source=$work/ca.pem,target=/run/secrets/agent-ca,readonly" \
  --env TWT_STATUS_AGENT_CA_FILE=/run/secrets/agent-ca \
  "$image" agent --server-url "https://fixture.example.com:$edge_port" \
  --token-file /run/secrets/agent-token --data-dir /var/lib/twt-status >/dev/null
[[ -z "$(docker port "$agent")" ]]
sudo -n python3 - "$volume_path/status-page.sqlite3" <<'PY'
from contextlib import closing
import sqlite3
import sys
import time

deadline = time.monotonic() + 40
with closing(sqlite3.connect(sys.argv[1], timeout=3)) as db:
    while time.monotonic() < deadline:
        if db.execute(
            """SELECT EXISTS (
               SELECT 1 FROM collector_receipt r JOIN heartbeat h ON h.uuid = r.uuid AND h.org_id = r.org_id
               JOIN monitor m ON m.id = h.monitor_id AND m.org_id = h.org_id
               WHERE m.name = 'http-fixture' AND m.location_id = r.collector_id AND h.status = 1)"""
        ).fetchone()[0]:
            break
        time.sleep(1)
    else:
        raise SystemExit("The HTTPS agent did not commit a successful remote check")
PY
docker stop --time 10 "$agent" >/dev/null
[[ "$(docker container inspect --format '{{.State.ExitCode}}' "$agent")" == "0" ]]
stop_server
echo "Image test passed ($arch)."
