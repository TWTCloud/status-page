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

# Build a test entry point against the library in the same static musl stage.
# Run it as the image user in the server container's network namespace.
{
  cat Dockerfile
  cat <<'DOCKERFILE'

FROM build AS ping-build
RUN <<'BUILD'
set -eu
mkdir -p src/bin
cat > src/bin/ping-loopback.rs <<'RUST'
use status_page::monitor::PingSpec;
use status_page::probe::{ping::ping, Verdict};
use std::time::Duration;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let spec = PingSpec { host: "127.0.0.1".into(), packet_count: 3 };
    let result = ping(&spec, Duration::from_secs(2)).await;
    assert_eq!(result.verdict, Verdict::Up, "{}", result.msg);
    println!("ICMP loopback is Up");
}
RUST
cargo build --release --locked --bin ping-loopback
BUILD

FROM scratch AS ping-fixture
COPY --from=ping-build /src/target/release/ping-loopback /ping-loopback
DOCKERFILE
} | docker buildx build --platform "linux/$arch" --file - --target ping-fixture \
  --output "type=local,dest=$work" .
docker cp "$work/ping-loopback" "$container:/var/lib/status-page/ping-loopback"
docker exec "$container" /var/lib/status-page/ping-loopback

exit_code="$(timeout 10s bash -c 'docker kill --signal TERM "$1" >/dev/null && docker wait "$1"' _ "$container")"
[[ "$exit_code" == "0" ]]
echo "Image test passed ($arch)."
