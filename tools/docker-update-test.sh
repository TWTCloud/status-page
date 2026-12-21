#!/usr/bin/env bash
set -euo pipefail

candidate="${1:-status-page/docker-update-ci:candidate}"
baseline='ghcr.io/twtcloud/status-page@sha256:08976288079b4f28e7fa3bf17dbc541a9c7d64ca456ae872d1d823628334da24'
registry='registry:3@sha256:5899cc96578f6bebce9d7cf8a910ced5f15b42ca5914544d2552ba8e89cfb92a'
work="$(mktemp -d)"
suffix="$(printf '%s' "${work##*.}" | tr '[:upper:]' '[:lower:]')"
prefix="status-page-upd-$suffix"
registry_name="$prefix-registry"
container="$prefix-server"
volume="$prefix-data"
primary="$prefix-primary"
secondary="$prefix-secondary"
unhealthy="$prefix:unhealthy"
fixture_label="status-page.docker-update-test=$prefix"
old_id=
rollback_id=
new_id=

cleanup() {
  local status=$?
  if ((status != 0)); then
    docker logs "$container" >&2 || true
    docker ps -a --filter 'name=status-page-update-' >&2 || true
  fi
  local id helper
  for id in "$old_id" "$rollback_id" "$new_id"; do
    if [[ -n "$id" ]]; then
      while read -r helper; do
        if ((status != 0)) && [[ -n "$helper" ]]; then
          docker logs "$helper" >&2 || true
        fi
        [[ -z "$helper" ]] || docker rm -fv "$helper" >/dev/null 2>&1 || true
      done < <(docker ps -aq --filter "label=io.twtcloud.status-page.update-target=$id")
    fi
  done
  while read -r id; do
    [[ -z "$id" ]] || docker rm -fv "$id" >/dev/null 2>&1 || true
  done < <(docker ps -aq --filter "label=$fixture_label")
  docker rm -fv "$registry_name" >/dev/null 2>&1 || true
  docker network rm "$primary" "$secondary" >/dev/null 2>&1 || true
  docker volume rm "$volume" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

# This image starts the real maintenance helper. Only its replacement server
# writes a divergent row and stays offline so the /healthz deadline expires.
docker build --build-arg "CANDIDATE=$candidate" -t "$unhealthy" -f - "$work" <<'DOCKERFILE'
# syntax=docker/dockerfile:1
ARG CANDIDATE=status-page/docker-update-ci:candidate
FROM ${CANDIDATE} AS candidate
FROM alpine:3.24@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf
RUN apk add --no-cache sqlite
COPY --from=candidate /usr/local/bin/status-page /usr/local/bin/status-page.real
COPY <<'WRAPPER' /usr/local/bin/status-page
#!/bin/sh
set -eu
if [ "$1" = server ]; then
    sqlite3 /var/lib/status-page/status-page.sqlite3 "UPDATE docker_update_fixture SET value = 'failed replacement'"
    touch /var/lib/status-page/failed-health-wrote-data
    exec sleep 120
fi
exec /usr/local/bin/status-page.real "$@"
WRAPPER
RUN chmod 755 /usr/local/bin/status-page
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/status-page"]
CMD ["server"]
DOCKERFILE

docker run -d --name "$registry_name" -p 127.0.0.1::5000 "$registry" >/dev/null
address="$(docker port "$registry_name" 5000/tcp)"
for ((attempt = 0; attempt < 30; attempt++)); do
  if curl --fail --silent --max-time 2 "http://$address/v2/" >/dev/null; then
    break
  fi
  sleep 1
done
publish_fixture() {
  local image="$1" label="$2" repository="$address/$prefix-$2"
  docker tag "$image" "$repository:$label"
  docker push "$repository:$label" >&2
  docker image inspect --format "{{range .RepoDigests}}{{println .}}{{end}}" "$repository:$label" |
    awk -v prefix="$repository@" 'index($0, prefix) == 1 {print; exit}'
}
target="$(publish_fixture "$candidate" candidate)"
bad_target="$(publish_fixture "$unhealthy" unhealthy)"
[[ "$target" == *@sha256:* && "$bad_target" == *@sha256:* ]]

docker network create "$primary" >/dev/null
subnet="$(docker network inspect --format '{{(index .IPAM.Config 0).Subnet}}' "$primary")"
docker network rm "$primary" >/dev/null
docker network create --subnet "$subnet" "$primary" >/dev/null
static_ip="$(python3 -c 'import ipaddress,sys; print(ipaddress.ip_network(sys.argv[1])[-6])' "$subnet")"
docker network create "$secondary" >/dev/null
docker volume create "$volume" >/dev/null
cat > "$work/settings.json" <<'JSON'
{"listen": "0.0.0.0:8787", "public_url": "https://fixture.invalid"}
JSON
# Also exercise inherited anonymous volumes, dynamic port bindings, group
# configuration, a non-default hostname and multiple network aliases.
docker run -d --name "$container" --hostname docker-update-fixture \
  --network "$primary" --network-alias status-fixture-primary --ip "$static_ip" \
  --restart unless-stopped --read-only --cap-drop ALL \
  --security-opt no-new-privileges:true --sysctl 'net.ipv4.ping_group_range=65532 65532' \
  --group-add 45678 --label "$fixture_label" --label 'com.docker.compose.project=status-test' \
  --label 'com.docker.compose.service=status' --env 'FIXTURE_VALUE=fictitious' \
  --env STATUS_PAGE_UPDATE_CHECK=0 \
  --env STATUS_PAGE_CHANNEL=test --env STATUS_PAGE_RELEASE_VERSION=9.9.9 \
  --mount "type=volume,source=$volume,target=/var/lib/status-page" \
  --mount "type=bind,source=$work/settings.json,target=/etc/status-page/fixture.json,readonly" \
  --volume /fixture-data -p 127.0.0.1::8787 \
  "$baseline" server --settings /etc/status-page/fixture.json >/dev/null
docker network connect --alias status-fixture-secondary "$secondary" "$container"
host_port="$(docker port "$container" 8787/tcp)"

wait_health() {
  for ((attempt = 0; attempt < 40; attempt++)); do
    if curl --fail --silent --max-time 2 "http://$host_port/healthz" | python3 -c \
      'import json,sys; assert json.loads(sys.stdin.read() or "{}").get("database") == "ok"' 2>/dev/null; then
      return 0
    fi
    sleep 1
  done
  echo "The fixture /healthz never became healthy." >&2
  return 1
}
wait_health
docker inspect "$container" > "$work/before.json"
old_id="$(docker inspect --format '{{.Id}}' "$container")"
query() {
  docker run --rm --entrypoint sqlite3 --user 65532:65532 \
    --mount "type=volume,source=$volume,target=/var/lib/status-page" \
    "$unhealthy" /var/lib/status-page/status-page.sqlite3 "$1"
}
query "CREATE TABLE docker_update_fixture (value TEXT NOT NULL); INSERT INTO docker_update_fixture VALUES ('original fixture');"

run_update() {
  local group
  group="$(docker run --rm --entrypoint stat \
    --mount type=bind,source=/var/run/docker.sock,target=/var/run/docker.sock \
    "$unhealthy" -c '%g' /var/run/docker.sock)"
  DOCKER_UPDATE_FIXTURE_CONTAINER="$container" \
    DOCKER_UPDATE_FIXTURE_IMAGE="$1" DOCKER_UPDATE_FIXTURE_RESULT="$2" DOCKER_UPDATE_FIXTURE_SOCKET_GROUP="$group" \
    cargo test --locked --lib update_docker::tests::docker_engine_fixture_update -- --ignored --exact
}
read_progress() {
  docker run --rm --entrypoint cat --user 65532:65532 \
    --mount "type=volume,source=$volume,target=/var/lib/status-page" \
    "$unhealthy" /var/lib/status-page/.docker-update/progress.json |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["stage"])'
}

old_image="$(docker inspect --format '{{.Image}}' "$container")"
run_update "$bad_target" failure
wait_health
[[ "$(read_progress)" == rolled_back ]]
[[ "$(docker inspect --format '{{.Image}}' "$container")" == "$old_image" ]]
rollback_id="$(docker inspect --format '{{.Id}}' "$container")"
[[ "$rollback_id" != "$old_id" ]]
[[ "$(docker port "$container" 8787/tcp)" == "$host_port" ]]
docker run --rm --entrypoint test --user 65532:65532 \
  --mount "type=volume,source=$volume,target=/var/lib/status-page" \
  "$unhealthy" -f /var/lib/status-page/failed-health-wrote-data
[[ "$(query 'SELECT value FROM docker_update_fixture;')" == 'original fixture' ]]

run_update "$target" success
wait_health
[[ "$(read_progress)" == succeeded ]]
[[ "$(docker inspect --format '{{.Config.Image}}' "$container")" == "$target" ]]
new_id="$(docker inspect --format '{{.Id}}' "$container")"
[[ "$rollback_id" != "$new_id" ]]
! docker container inspect "$rollback_id" >/dev/null 2>&1
[[ "$(query 'SELECT value FROM docker_update_fixture;')" == 'original fixture' ]]
docker inspect "$container" > "$work/after.json"
docker image inspect "$target" > "$work/target.json"
python3 - "$work/before.json" "$work/after.json" "$work/target.json" <<'PY'
import json
import sys

def load(path):
    with open(path) as file:
        return json.load(file)[0]

before, after, target = map(load, sys.argv[1:])
for key in ("Cmd", "Entrypoint", "Hostname", "User"):
    assert before["Config"][key] == after["Config"][key], key
identity_keys = {"STATUS_PAGE_CHANNEL", "STATUS_PAGE_RELEASE_VERSION"}
image_labels = {"org.opencontainers.image.version", "org.opencontainers.image.revision"}
def env(item):
    return dict(variable.split("=", 1) for variable in item["Config"]["Env"])

before_env, after_env, target_env = map(env, (before, after, target))
assert all(after_env.get(key) == value for key, value in before_env.items() if key not in identity_keys)
assert all(after_env.get(key) == target_env.get(key) for key in identity_keys)
old_labels, new_labels, target_labels = (item["Config"]["Labels"] for item in (before, after, target))
assert all(new_labels.get(key) == value for key, value in old_labels.items() if key not in image_labels)
assert all(new_labels.get(key) == target_labels.get(key) for key in image_labels)
for key in ("ReadonlyRootfs", "CapDrop", "SecurityOpt", "Sysctls", "RestartPolicy", "GroupAdd"):
    assert before["HostConfig"][key] == after["HostConfig"][key], key
assert before["NetworkSettings"]["Ports"] == after["NetworkSettings"]["Ports"]
before_networks, after_networks = (item["NetworkSettings"]["Networks"] for item in (before, after))
assert before_networks.keys() == after_networks.keys()
for name in before_networks:
    assert before_networks[name]["Aliases"] == after_networks[name]["Aliases"], name
    assert before_networks[name]["IPAMConfig"] == after_networks[name]["IPAMConfig"], name
    if before_networks[name]["IPAMConfig"]:
        assert before_networks[name]["IPAddress"] == after_networks[name]["IPAddress"], name
before_mounts, after_mounts = ({mount["Destination"]: mount for mount in item["Mounts"]} for item in (before, after))
assert before_mounts.keys() == after_mounts.keys()
for path, original in before_mounts.items():
    replacement = after_mounts[path]
    if path == "/fixture-data":
        # Engine reports the default mode as "z" when reattaching a formerly
        # anonymous volume by name. The volume ID and its mount remain the same.
        original = {key: value for key, value in original.items() if key != "Mode"}
        replacement = {key: value for key, value in replacement.items() if key != "Mode"}
    assert original == replacement, (path, original, replacement)
PY

echo "Docker recreated the configured container at the advertised digest and restored the original database after a failed health check."
