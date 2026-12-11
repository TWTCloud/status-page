#!/usr/bin/env bash
# Tests a locally loaded image before anything is published: configuration
# check, one collection pass into a fresh named volume (database down on
# purpose), loop stop on SIGTERM, page and JSON served, non-root process.
set -euo pipefail

image="$1"
arch="$2"
work="$(mktemp -d)"
volume="status-page-test-$arch"
port=18787

cleanup() {
  docker rm -f status-page-collect status-page-serve >/dev/null 2>&1 || true
  docker volume rm -f "$volume" >/dev/null 2>&1 || true
}
trap cleanup EXIT

user="$(docker image inspect --format '{{.Config.User}}' "$image")"
[[ "$user" == "65532:65532" ]]

# Files: binary, page, and a data directory private to the runtime account.
docker create --name status-page-files "$image" >/dev/null
listing="$(docker export status-page-files | tar --numeric-owner -tvf -)"
# Uncompressed file system size, comparable across architectures and
# image stores (`docker image inspect` reports different things).
rootfs="$(docker export status-page-files | wc -c)"
docker rm status-page-files >/dev/null
reported="$(docker image inspect --format '{{.Size}}' "$image")"
echo "Image size ($arch): $rootfs bytes uncompressed ($((rootfs / 1024)) KiB); docker reports $reported bytes"
echo "Image size ($arch): $((rootfs / 1024)) KiB uncompressed" >> "$GITHUB_STEP_SUMMARY"
grep -E ' (var/lib/?|var/lib/status-page/?|usr/local/bin/status-page)$' <<< "$listing"
grep -E '^drwx------ 65532/65532 .* var/lib/status-page/?$' <<< "$listing"
grep -E '^d[rwx-]{9} 0/0 .* var/lib/?$' <<< "$listing"
grep -E ' usr/share/status-page/web/index.html$' <<< "$listing"
grep -E ' usr/local/bin/status-page$' <<< "$listing"

# Files the image reads must belong to root or to its account (uid 65532).
cp examples/config.example.json examples/config.container.json "$work/"
python3 - "$work" <<'PY'
import json, sys
work = sys.argv[1]
config = json.load(open(f"{work}/config.container.json"))
config.update(enabled=True, database_cert_sha256="0" * 64)
config["serve"]["page"]["hosts"] = {"localhost": "acme"}
config["tenants"] = [{"slug": "acme", "name": "Acme", "probes": [
    {"type": "http", "id": "website", "name": "Website", "url": "http://127.0.0.1:9/"}]}]
json.dump(config, open(f"{work}/config.json", "w"))
open(f"{work}/db-uri", "w").write("postgresql://nobody:unused@127.0.0.1:1/none\n")
PY
chmod 644 "$work"/config*.json
chmod 600 "$work/db-uri"
sudo chown 65532:65532 "$work"/config*.json "$work/db-uri"

for example in config.example.json config.container.json; do
  docker run --rm -v "$work/$example:/etc/status-page/$example:ro" "$image" \
    check-config --config "/etc/status-page/$example"
done

mounts=(-v "$volume:/var/lib/status-page" -v "$work/config.json:/etc/status-page/config.json:ro")
hardening=(--read-only --cap-drop ALL --security-opt no-new-privileges:true)

# One pass: the JSON is published even though the database is unreachable.
set +e
output="$(docker run --rm "${hardening[@]}" "${mounts[@]}" -v "$work/db-uri:/run/secrets/db-uri:ro" \
  "$image" collect-once --credential-file /run/secrets/db-uri 2>&1)"
status=$?
set -e
echo "$output"
[[ $status -eq 1 ]]
grep -qx 'status-page: database' <<< "$output"

# The loop stops cleanly on SIGTERM, even as PID 1.
docker run -d --name status-page-collect "${hardening[@]}" "${mounts[@]}" \
  -v "$work/db-uri:/run/secrets/db-uri:ro" \
  "$image" collect --interval 10 --credential-file /run/secrets/db-uri >/dev/null
sleep 3
docker stop --timeout 30 status-page-collect >/dev/null
docker logs status-page-collect 2>&1 | tee "$work/collect.log"
[[ "$(docker inspect --format '{{.State.ExitCode}}' status-page-collect)" == 0 ]]
grep -qx 'status-page: stopped' "$work/collect.log"

docker run -d --name status-page-serve "${hardening[@]}" "${mounts[@]}" \
  -p "127.0.0.1:$port:8787" "$image" >/dev/null
for _ in $(seq 1 20); do
  curl -fsS -o /dev/null "http://localhost:$port/" && break
  sleep 0.5
done
curl -fsS -D "$work/page.headers" "http://localhost:$port/" | grep -q '<title>Service status</title>'
grep -qi '^content-security-policy:' "$work/page.headers"
curl -fsS "http://localhost:$port/api/v1/status.json" \
  | python3 -c 'import json, sys; d = json.load(sys.stdin); assert d["tenant"] == "acme" and d["services"][0]["state"] == "down", d'
[[ "$(curl -s -o /dev/null -w '%{http_code}' -H 'Host: unknown.example.com' "http://127.0.0.1:$port/")" == 404 ]]
docker exec status-page-serve /usr/local/bin/status-page health

uids="$(docker top status-page-serve -o pid,uid | awk 'NR > 1 { print $2 }' | sort -u)"
echo "serve runs as uid: $uids"
[[ "$uids" == 65532 ]]
echo "Image test passed ($arch)."
