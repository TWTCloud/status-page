#!/usr/bin/env bash
# Install, use and remove the packages on a disposable Debian 13 machine with systemd.
# Usage: run.sh DIRECTORY_WITH_THE_PACKAGES VERSION
#   VERSION is what the packaged binary reports.
set -euo pipefail

debs="$(cd -- "$1" && pwd)"
version=$2
repository="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
image="twt-status-deb-test"
machine="twt-status-deb-$$"

cleanup() {
  local status=$?
  if ((status != 0)); then
    docker exec "$machine" journalctl --no-pager -n 200 >&2 || true
    docker exec "$machine" systemctl --failed --no-pager >&2 || true
  fi
  docker rm -fv "$machine" >/dev/null 2>&1 || true
}
trap cleanup EXIT

docker build --tag "$image" "$repository/packaging/test"
for role in server collector; do
  docker run -d --name "$machine" --privileged --cgroupns=host \
    --tmpfs /run --tmpfs /run/lock -v /sys/fs/cgroup:/sys/fs/cgroup:rw \
    -v "$repository:/source:ro" -v "$debs:/debs:ro" "$image" >/dev/null
  for ((attempt = 0; attempt < 60; attempt++)); do
    state="$(docker exec "$machine" systemctl is-system-running 2>/dev/null || true)"
    [[ "$state" == running || "$state" == degraded ]] && break
    sleep 1
  done
  [[ "$state" == running || "$state" == degraded ]] || { echo "systemd did not start: $state" >&2; exit 1; }
  docker exec --env "VERSION=$version" "$machine" bash /source/packaging/test/machine.sh "$role"
  docker rm -fv "$machine" >/dev/null
done
