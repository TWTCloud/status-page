#!/usr/bin/env bash
set -euo pipefail

image="$1"
arch="$2"
work="$(mktemp -d)"
volume="status-page-test-$arch"
container="status-page-test-$arch"

cleanup() {
  docker rm -f "$container" >/dev/null 2>&1 || true
  docker volume rm -f "$volume" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

[[ "$(docker image inspect --format '{{.Config.User}}' "$image")" == "65532:65532" ]]
docker create --name "$container" "$image" >/dev/null
docker export "$container" > "$work/rootfs.tar"
docker rm "$container" >/dev/null

python3 - "$work/rootfs.tar" <<'PY'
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
    assert writable == ["var/lib/status-page"], writable
    data = archive.getmember("var/lib/status-page")
    assert (data.uid, data.gid, data.mode) == (65532, 65532, 0o700)
print(f"Uncompressed image size: {os.path.getsize(sys.argv[1])} bytes")
PY

settings="$PWD/examples/settings.example.json"
hardening=(--read-only --cap-drop ALL --security-opt no-new-privileges:true)
docker run --rm "${hardening[@]}" \
  -v "$settings:/etc/status-page/settings.json:ro" "$image" check-settings

docker run -d --name "$container" "${hardening[@]}" \
  -v "$volume:/var/lib/status-page" -v "$settings:/etc/status-page/settings.json:ro" \
  -p 127.0.0.1::8787 "$image" >/dev/null
address="$(docker port "$container" 8787/tcp)"
code=""
for _ in $(seq 1 40); do
  code="$(curl -s --max-time 2 -o "$work/health.json" -w '%{http_code}' "http://$address/healthz" || true)"
  [[ "$code" == "200" ]] && break
  sleep 0.25
done
if [[ "$code" != "200" ]]; then
  docker logs "$container"
  exit 1
fi
python3 -c 'import json, sys; assert json.load(sys.stdin)["database"] == "ok"' < "$work/health.json"

exit_code="$(timeout 10s bash -c 'docker kill --signal TERM "$1" >/dev/null && docker wait "$1"' _ "$container")"
[[ "$exit_code" == "0" ]]
echo "Image test passed ($arch)."
