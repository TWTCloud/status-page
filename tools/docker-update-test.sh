#!/usr/bin/env bash
set -euo pipefail

candidate="${1:-twt-status/docker-update-ci:candidate}"
# The release the candidate says it is. It must be newer than the launcher's 1.3.0-test.1.
candidate_version="$(docker image inspect --format '{{index .Config.Labels "org.opencontainers.image.version"}}' "$candidate")"
baseline='ghcr.io/twtcloud/status-page@sha256:08976288079b4f28e7fa3bf17dbc541a9c7d64ca456ae872d1d823628334da24'
# 1.3.0, the last Stable release under the former name.
stable='ghcr.io/twtcloud/status-page@sha256:1415f3ad3c06a5cae4e402a47a01e072434072e9d742dcbd2ef34311b0c45d2d'
registry='registry:3@sha256:5899cc96578f6bebce9d7cf8a910ced5f15b42ca5914544d2552ba8e89cfb92a'
work="$(mktemp -d)"
suffix="$(printf '%s' "${work##*.}" | tr '[:upper:]' '[:lower:]')"
prefix="twt-status-upd-$suffix"
registry_name="$prefix-registry"
repository=
container=
volume=
mixed_volume="$prefix-mixed-data"
binds_volume="$prefix-binds-data"
legacy_volume="$prefix-legacy-data"
stable_volume="$prefix-stable-data"
feed_volume="$prefix-feed-data"
primary="$prefix-primary"
secondary="$prefix-secondary"
unhealthy="$prefix:unhealthy"
launcher="$prefix:launcher"
feed_name="$prefix-feed"
fixture_label="twt-status.docker-update-test=$prefix"
origin=https://example.test
fixture_email=owner@example.test
fixture_password='A fictitious Docker fixture password'
collector_volume="$prefix-collector-data"
collector_server=
repo_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
original_ids=()

cleanup() {
  local status=$?
  [[ -z "$collector_server" ]] || kill "$collector_server" 2>/dev/null || true
  if ((status != 0)); then
    cat "$work/collector-server.log" "$work/collector-requests" >&2 2>/dev/null || true
    [[ -z "$container" ]] || docker logs "$container" >&2 || true
    docker ps -a --filter "label=$fixture_label" >&2 || true
  fi
  local id helper
  for id in ${original_ids[@]+"${original_ids[@]}"}; do
    while read -r helper; do
      if ((status != 0)) && [[ -n "$helper" ]]; then
        docker logs "$helper" >&2 || true
      fi
      [[ -z "$helper" ]] || docker rm -fv "$helper" >/dev/null 2>&1 || true
    done < <(docker ps -aq --filter "label=io.twtcloud.status-page.update-target=$id")
  done
  while read -r id; do
    [[ -z "$id" ]] || docker rm -fv "$id" >/dev/null 2>&1 || true
  done < <(docker ps -aq --filter "label=$fixture_label")
  docker rm -fv "$registry_name" >/dev/null 2>&1 || true
  docker network rm "$primary" "$secondary" >/dev/null 2>&1 || true
  docker volume rm "$mixed_volume" "$binds_volume" "$legacy_volume" "$stable_volume" "$feed_volume" \
    "$collector_volume" \
    >/dev/null 2>&1 || true
  if [[ -n "$repository" ]]; then
    docker image rm "$repository:candidate" "$repository:unhealthy" "$repository:$candidate_version" \
      >/dev/null 2>&1 || true
  fi
  docker image rm "$launcher" "$unhealthy" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

docker run -d --name "$registry_name" -p 127.0.0.1::5000 "$registry" >/dev/null
address="$(docker port "$registry_name" 5000/tcp)"
for ((attempt = 0; attempt < 30; attempt++)); do
  if curl --fail --silent --max-time 2 "http://$address/v2/" >/dev/null; then
    break
  fi
  sleep 1
done
repository="$address/$prefix"
publish_fixture() {
  local image="$1" label="$2"
  docker tag "$image" "$repository:$label"
  docker push "$repository:$label" >&2
  docker image inspect --format "{{range .RepoDigests}}{{println .}}{{end}}" "$repository:$label" |
    awk -v prefix="$repository@" 'index($0, prefix) == 1 {print; exit}'
}
# The local launcher runs the real HTTP handler, feed parser and Docker client.
# Only this temporary build knows the isolated registry and feed. Its
# replacement_config would panic if the request tried to prepare a replacement.
mkdir "$work/launcher-context"
git -C "$repo_dir" ls-files -z --cached --others --exclude-standard |
  python3 -c '
from pathlib import Path
import shutil
import sys

repo, context = map(Path, sys.argv[1:])
inputs = ("src/", "templates/admin/", "assets/admin/", "web/public-status/", "web/fonts/", "console/", "packaging/")
for entry in filter(None, sys.stdin.buffer.read().decode().split("\0")):
    if entry.startswith(inputs) or entry in {
        ".dockerignore", "Dockerfile", "Cargo.toml", "Cargo.lock", "build.rs", "LICENSE", "LICENSE_ADDITIONAL_TERMS",
    }:
        destination = context / entry
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(repo / entry, destination)
' "$repo_dir" "$work/launcher-context"
python3 - "$work/launcher-context" "$repository" "$feed_name" <<'PY'
from pathlib import Path
import sys

root, repository, feed = sys.argv[1:]
docker = Path(root) / "src/update_docker.rs"
source = docker.read_text()
official = 'pub const OFFICIAL_IMAGE: &str = "ghcr.io/twtcloud/twt-status";'
replacement = 'fn replacement_config(container: &Value, pinned: &str, id: &str) -> Result<Value> {'
assert source.count(official) == source.count(replacement) == 1
source = source.replace(official, f'pub const OFFICIAL_IMAGE: &str = "{repository}";')
source = source.replace(replacement, replacement + """
    assert!(std::env::var_os("DOCKER_UPDATE_FIXTURE_FORBID_PREPARATION").is_none(),
        "the update launcher must not prepare a replacement");
""")
docker.write_text(source)
updates = Path(root) / "src/updates.rs"
source = updates.read_text()
endpoint = "https://raw.githubusercontent.com/TWTCloud/twt-status/refs/heads/update-channels"
assert source.count(endpoint) == 1
updates.write_text(source.replace(endpoint, f"http://{feed}:8080"))
# The launcher never ships. Without fat LTO its own crate compiles in a fraction of the time.
manifest = Path(root) / "Cargo.toml"
source = manifest.read_text()
shipping = "lto = true\ncodegen-units = 1\n"
assert source.count(shipping) == 1
manifest.write_text(source.replace(shipping, ""))
PY
# With LAUNCHER_CACHE, dependencies compiled by an earlier run are read back from that directory.
# The builder able to do that does not see local images, so it only builds the launcher.
launcher_build=(docker build)
if [[ -n "${LAUNCHER_CACHE:-}" ]]; then
  launcher_build=(docker buildx build --builder "$LAUNCHER_BUILDER" --load
    --cache-from "type=local,src=$LAUNCHER_CACHE" --cache-to "type=local,mode=max,dest=$LAUNCHER_CACHE")
fi
"${launcher_build[@]}" --build-arg VERSION=1.3.0-test.1 --tag "$launcher" "$work/launcher-context"

# The replacement server writes a divergent row and stays offline. A marker
# requests a separate failure during preparation, before any server teardown.
docker build --build-arg "CANDIDATE=$launcher" -t "$unhealthy" -f - "$work" <<'DOCKERFILE'
# syntax=docker/dockerfile:1
ARG CANDIDATE=twt-status/docker-update-ci:candidate
FROM ${CANDIDATE} AS candidate
FROM alpine:3.24@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf
RUN apk add --no-cache sqlite busybox-extras
COPY --from=candidate /usr/local/bin/twt-status /usr/local/bin/twt-status.real
COPY <<'WRAPPER' /usr/local/bin/twt-status
#!/bin/sh
set -eu
if [ "$1" = server ]; then
    data=/var/lib/twt-status
    [ -d "$data" ] || data=/var/lib/status-page
    sqlite3 "$data/status-page.sqlite3" "UPDATE docker_update_fixture SET value = 'failed replacement'"
    touch "$data/failed-health-wrote-data"
    exec sleep 120
fi
if [ "$1" = docker-update-helper ] && [ -f "$2/abort-preparation" ]; then
    touch "$2/preparation-started"
    for attempt in $(seq 1 200); do
        if [ -f "$2/finish-preparation" ]; then
            ulimit -c 0
            export DOCKER_UPDATE_FIXTURE_FORBID_PREPARATION=1
            exec /usr/local/bin/twt-status.real "$@"
        fi
        sleep 0.1
    done
    exit 1
fi
exec /usr/local/bin/twt-status.real "$@"
WRAPPER
RUN chmod 755 /usr/local/bin/twt-status && ln -s twt-status /usr/local/bin/status-page
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/twt-status"]
CMD ["server"]
DOCKERFILE

target="$(publish_fixture "$candidate" candidate)"
bad_target="$(publish_fixture "$unhealthy" unhealthy)"
[[ "$target" == *@sha256:* && "$bad_target" == *@sha256:* ]]

docker network create "$primary" >/dev/null
subnet="$(docker network inspect --format '{{(index .IPAM.Config 0).Subnet}}' "$primary")"
docker network rm "$primary" >/dev/null
docker network create --subnet "$subnet" "$primary" >/dev/null
static_ip="$(python3 -c 'import ipaddress,sys; print(ipaddress.ip_network(sys.argv[1])[-6])' "$subnet")"
docker network create "$secondary" >/dev/null
docker volume create "$feed_volume" >/dev/null
docker run -d --name "$feed_name" --label "$fixture_label" --network "$primary" \
  --mount "type=volume,source=$feed_volume,target=/feed,readonly" \
  --entrypoint /bin/busybox-extras "$unhealthy" httpd -f -p 8080 -h /feed >/dev/null
socket_group="$(docker run --rm --entrypoint stat \
  --mount type=bind,source=/var/run/docker.sock,target=/var/run/docker.sock \
  "$unhealthy" -c '%g' /var/run/docker.sock)"
cat > "$work/settings.json" <<'JSON'
{"listen": "0.0.0.0:8787", "public_url": "https://example.test"}
JSON

health() {
  curl --fail --silent --max-time 2 "http://$host_port/healthz" | python3 -c \
    'import json,sys; assert json.load(sys.stdin)["database"] == "ok"' 2>/dev/null
}

wait_health() {
  local attempt
  for ((attempt = 0; attempt < 40; attempt++)); do
    if health; then
      return 0
    fi
    sleep 1
  done
  echo "The /healthz endpoint for $container never became healthy." >&2
  return 1
}
fixture_data() {
  docker run --rm -i --entrypoint "$1" --user 65532:65532 \
    --mount "type=volume,source=$volume,target=/var/lib/twt-status" \
    "$unhealthy" "${@:2}"
}

query() {
  fixture_data sqlite3 /var/lib/twt-status/status-page.sqlite3 "$1"
}

create_fixture_admin() {
  local -a mounts=(
    --mount "type=volume,source=$volume,target=/var/lib/twt-status"
    --mount "type=bind,source=$work/settings.json,target=/etc/twt-status/fixture.json,readonly"
  )
  docker run --rm "${mounts[@]}" "$launcher" migrate --settings /etc/twt-status/fixture.json
  printf '%s\n' "$fixture_password" |
    fixture_data sh -c 'umask 077; cat > /var/lib/twt-status/fixture-password'
  docker run --rm "${mounts[@]}" "$launcher" \
    create-admin --settings /etc/twt-status/fixture.json --email "$fixture_email" \
    --password-file /var/lib/twt-status/fixture-password
  fixture_data rm /var/lib/twt-status/fixture-password
}

sign_in() {
  session="$(python3 - "$host_port" "$origin" "$fixture_email" "$fixture_password" <<'PY'
from http.client import HTTPConnection
from http.cookies import SimpleCookie
import json
import sys

host, origin, email, password = sys.argv[1:]
client = HTTPConnection(host, timeout=10)

def cookie(response, name):
    cookies = SimpleCookie()
    for header, value in response.getheaders():
        if header.lower() == "set-cookie":
            cookies.load(value)
    return f"{name}={cookies[name].value}"

client.request("GET", "/api/v1/auth/pre-session")
response = client.getresponse()
assert response.status == 200, response.status
pre_session = cookie(response, "__Host-sp_pre_session")
csrf = json.load(response)["csrf_token"]
client.request("POST", "/api/v1/auth/sign-in", json.dumps({"email": email, "password": password}), {
    "Content-Type": "application/json",
    "Cookie": pre_session,
    "Origin": origin,
    "X-CSRF-Token": csrf,
})
response = client.getresponse()
assert response.status == 200, response.status
print(cookie(response, "__Host-sp_session"))
PY
)"
}

update_request() {
  local digest="${1#*@}" csrf response
  python3 - "$repository" "$digest" "$candidate_version" <<'PY' |
import json
import sys

image, digest, version = sys.argv[1:]
print(json.dumps({"image": image, "digest": digest, "version": version, "notes": "Docker fixture"}))
PY
    docker run --rm -i --network none --user 0:0 --entrypoint sh \
      --mount "type=volume,source=$feed_volume,target=/feed" "$unhealthy" \
      -ec 'umask 022; cat > /feed/next.json; mv /feed/next.json /feed/test.json'
  csrf="$(curl --fail --silent --show-error --max-time 10 -b "$session" "http://$host_port/app/platform/updates" |
    python3 -c 'import re,sys; print(re.search(r"name=\"csrf_token\" value=\"([^\"]+)\"", sys.stdin.read())[1])')"
  response="$(curl --silent --show-error --max-time 15 -b "$session" -H "Origin: $origin" \
    --data-urlencode "csrf_token=$csrf" --output /dev/null --write-out '%{http_code}' \
    "http://$host_port/app/platform/updates/check")"
  [[ "$response" == 303 ]] || { echo "Update check returned HTTP $response." >&2; return 1; }
  curl --fail --silent --show-error --max-time 10 -b "$session" \
    "http://$host_port/app/platform/updates?checked=1" > "$work/updates.html"
  if ! grep -Fq "name=\"digest\" value=\"$digest\"" "$work/updates.html"; then
    echo "The page did not offer to install $digest." >&2
    grep -E 'id="update-(check-feedback|docker-reason)"' "$work/updates.html" >&2 || true
    return 1
  fi
  response="$(curl --silent --show-error --max-time 15 -b "$session" -H "Origin: $origin" \
    --data-urlencode "csrf_token=$csrf" --data-urlencode "digest=$digest" --data 'confirm=true' \
    --output /dev/null --write-out '%{http_code}' "http://$host_port/app/platform/updates/apply")"
  [[ "$response" == 303 ]] || { echo "Update confirmation returned HTTP $response." >&2; return 1; }
}

read_progress() {
  fixture_data cat /var/lib/twt-status/.docker-update/progress.json |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["stage"])'
}

wait_stage() {
  local attempt stage
  for ((attempt = 0; attempt < 120; attempt++)); do
    stage="$(read_progress 2>/dev/null || true)"
    if [[ "$stage" == "$1" ]]; then
      return
    fi
    case "$stage" in
      failed|rollback_failed) break ;;
    esac
    sleep 1
  done
  echo "Expected $1 for $container, observed ${stage:-no progress}." >&2
  return 1
}

assert_replacement_config() {
  docker inspect "$container" > "$work/after.json"
  python3 - "$work/before.json" "$work/after.json" "$work/target.json" "$1" "$volume" <<'PY'
import json
import sys

def load(path):
    with open(path) as file:
        return json.load(file)[0]

before, after, target = map(load, sys.argv[1:4])
mode, volume = sys.argv[4:]
if mode == "binds":
    expected_binds = [
        f"{volume}:/var/lib/twt-status",
        "/var/run/docker.sock:/var/run/docker.sock",
    ]
    for item in (before, after):
        assert not item["HostConfig"].get("Mounts"), item["HostConfig"]["Mounts"]
        settings_binds = [bind for bind in item["HostConfig"]["Binds"] if bind.endswith(":/etc/twt-status/fixture.json:ro")]
        assert len(settings_binds) == 1
        assert sorted(item["HostConfig"]["Binds"]) == sorted(expected_binds + settings_binds)
for key in ("Cmd", "Entrypoint", "Hostname", "User"):
    assert before["Config"][key] == after["Config"][key], key
identity_keys = {f"{prefix}_{key}" for prefix in ("TWT_STATUS", "STATUS_PAGE") for key in ("CHANNEL", "RELEASE_VERSION")}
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
# The replacement also gets the volume its image declares under the current name.
declared = {"/var/lib/twt-status"} if mode in ("legacy", "stable") else set()
assert before_mounts.keys() | declared == after_mounts.keys()
for path, original in before_mounts.items():
    replacement = after_mounts[path]
    if path == "/fixture-data":
        # Engine reports the default mode as "z" when reattaching a formerly
        # anonymous volume by name. The volume ID and its mount remain the same.
        original = {key: value for key, value in original.items() if key != "Mode"}
        replacement = {key: value for key, value in replacement.items() if key != "Mode"}
    assert original == replacement, (path, original, replacement)
PY
}

docker image inspect "$target" > "$work/target.json"
# Runs the update helper the way the server of a release under the former name starts it.
former_helper() {
  local job_id target="$1"
  job_id="$(python3 -c 'import uuid; print(uuid.uuid4().hex)')"
  python3 - "$job_id" "$container" "$target" <<'PY' |
import json
import sys

id, name, target = sys.argv[1:]
print(json.dumps({
    "id": id, "name": name, "target": target,
    "old_id": "0" * 64, "replacement": {"Image": "example.test/obsolete:old"},
    "settings_args": ["--settings", "/obsolete.json"], "collector": True,
}))
PY
    fixture_data sh -c 'umask 077; mkdir -p /var/lib/twt-status/.docker-update; cat > /var/lib/twt-status/.docker-update/job.json'
  docker run --rm --name "status-page-update-$job_id" \
    --label "io.twtcloud.status-page.update-target=$old_id" \
    --read-only --network none --cap-drop ALL --security-opt no-new-privileges \
    --group-add "$socket_group" \
    --mount "type=volume,source=$volume,target=/var/lib/status-page" \
    --mount type=bind,source=/var/run/docker.sock,target=/var/run/docker.sock \
    --entrypoint /usr/local/bin/status-page \
    "$target" docker-update-helper /var/lib/status-page "$job_id"
}

for mode in mixed binds legacy stable; do
  container="$prefix-$mode"
  volume="$container-data"
  docker volume create "$volume" >/dev/null
  image="$launcher"
  name=twt-status
  if [[ "$mode" == legacy || "$mode" == stable ]]; then
    # These images only know the former names.
    image="$stable"
    [[ "$mode" == stable ]] || image="$baseline"
    name='status-page'
  else
    create_fixture_admin
  fi
  if [[ "$mode" == mixed ]]; then
    # Also exercise a static IP, an inherited anonymous volume and multiple network aliases.
    deployment_args=(
      --network "$primary" --network-alias status-fixture-primary --ip "$static_ip"
      --mount "type=volume,source=$volume,target=/var/lib/twt-status"
      --mount "type=bind,source=$work/settings.json,target=/etc/twt-status/fixture.json,readonly"
      --mount type=bind,source=/var/run/docker.sock,target=/var/run/docker.sock
      --volume /fixture-data
    )
  else
    # Docker can omit HostConfig.Mounts when all mounts use -v.
    deployment_args=(
      --network "$primary"
      -v "$volume:/var/lib/$name"
      -v /var/run/docker.sock:/var/run/docker.sock
      -v "$work/settings.json:/etc/$name/fixture.json:ro"
    )
  fi
  variables="$(tr 'a-z-' 'A-Z_' <<< "$name")"
  docker run -d --name "$container" --hostname docker-update-fixture \
    --restart unless-stopped --read-only --cap-drop ALL \
    --security-opt no-new-privileges:true --sysctl 'net.ipv4.ping_group_range=65532 65532' \
    --group-add 45678 --group-add "$socket_group" --label "$fixture_label" --label 'com.docker.compose.project=status-test' \
    --label 'com.docker.compose.service=status' --env 'FIXTURE_VALUE=fictitious' \
    --env "${variables}_DOCKER_UPDATES=1" --env DOCKER_UPDATE_FIXTURE_FORBID_PREPARATION=1 \
    --env "${variables}_CHANNEL=test" --env "${variables}_RELEASE_VERSION=9.9.9" \
    "${deployment_args[@]}" -p 127.0.0.1::8787 "$image" server --settings "/etc/$name/fixture.json" >/dev/null
  if [[ "$mode" == mixed ]]; then
    docker network connect --alias status-fixture-secondary "$secondary" "$container"
  fi
  host_port="$(docker port "$container" 8787/tcp)"
  wait_health
  docker inspect "$container" > "$work/before.json"
  old_id="$(docker inspect --format '{{.Id}}' "$container")"
  original_ids+=("$old_id")
  query "CREATE TABLE docker_update_fixture (value TEXT NOT NULL); INSERT INTO docker_update_fixture VALUES ('original fixture');"
  if [[ "$name" == 'twt-status' ]]; then
    sign_in
  fi

  if [[ "$mode" == mixed ]]; then
    old_image="$(docker inspect --format '{{.Image}}' "$container")"
    if docker run --rm --user 0:0 --env DOCKER_UPDATE_FIXTURE_FORBID_PREPARATION=1 \
      --mount type=bind,source=/var/run/docker.sock,target=/var/run/docker.sock \
      "$bad_target" docker-update-container "$container" "$bad_target" /var/lib/twt-status; then
      echo "The terminal update returned success for the unhealthy replacement." >&2
      exit 1
    fi
    wait_stage rolled_back
    wait_health
    [[ "$(docker inspect --format '{{.Image}}' "$container")" == "$old_image" ]]
    rollback_id="$(docker inspect --format '{{.Id}}' "$container")"
    original_ids+=("$rollback_id")
    [[ "$rollback_id" != "$old_id" ]]
    [[ "$(docker port "$container" 8787/tcp)" == "$host_port" ]]
    docker run --rm --entrypoint test --user 65532:65532 \
      --mount "type=volume,source=$volume,target=/var/lib/twt-status" \
      "$unhealthy" -f /var/lib/twt-status/failed-health-wrote-data
    [[ "$(query 'SELECT value FROM docker_update_fixture;')" == 'original fixture' ]]
    fixture_data cat /var/lib/twt-status/.docker-update/progress.json | python3 -c \
      'import json,sys; assert json.load(sys.stdin)["reason"] == "timeout"'
    curl --fail --silent --show-error --max-time 10 -b "$session" \
      "http://$host_port/app/platform/updates" > "$work/updates.html"
    grep -Fq 'Cause: the new server did not pass its health check within 60 seconds.' "$work/updates.html"
    old_id="$rollback_id"
    echo "Docker restored the original database after a failed health check."
  elif [[ "$mode" == binds ]]; then
    fixture_data touch /var/lib/twt-status/abort-preparation
    health
    update_request "$bad_target"
    for ((attempt = 0; attempt < 30; attempt++)); do
      health
      if fixture_data test -f /var/lib/twt-status/preparation-started; then
        break
      fi
      sleep 1
    done
    fixture_data test -f /var/lib/twt-status/preparation-started
    [[ "$(read_progress)" == preparing ]]
    fixture_data cat /var/lib/twt-status/.docker-update/job.json | python3 -c \
      'import json,sys; assert set(json.load(sys.stdin)) == {"id", "name", "target"}'
    health
    fixture_data touch /var/lib/twt-status/finish-preparation
    for ((attempt = 0; attempt < 30; attempt++)); do
      health
      if [[ "$(read_progress)" == failed ]]; then
        break
      fi
      sleep 1
    done
    [[ "$(read_progress)" == failed ]]
    health
    [[ "$(docker inspect --format '{{.Id}} {{.RestartCount}}' "$container")" == "$old_id 0" ]]
    [[ "$(query 'SELECT value FROM docker_update_fixture;')" == 'original fixture' ]]
    curl --fail --silent --show-error --max-time 10 -b "$session" \
      "http://$host_port/app/platform/updates" > "$work/updates.html"
    grep -Fq 'The update failed. Check the update helper logs on the host.' "$work/updates.html"
    docker logs "$container" 2>&1 | grep -F 'Docker helper exited during update preparation'
    fixture_data rm /var/lib/twt-status/{abort-preparation,preparation-started,finish-preparation}
    echo "The update helper aborted during preparation. /healthz stayed healthy and the updates page reported failure."
  fi

  if [[ "$name" == 'status-page' ]]; then
    # The release under the former name comes back, with its data, if the current one does not start.
    old_image="$(docker inspect --format '{{.Image}}' "$container")"
    former_helper "$bad_target" || true
    wait_stage rolled_back
    wait_health
    [[ "$(docker inspect --format '{{.Image}}' "$container")" == "$old_image" ]]
    fixture_data test -f /var/lib/twt-status/failed-health-wrote-data
    [[ "$(query 'SELECT value FROM docker_update_fixture;')" == 'original fixture' ]]
    old_id="$(docker inspect --format '{{.Id}}' "$container")"
    original_ids+=("$old_id")
    former_helper "$target"
  else
    update_request "$target"
  fi
  wait_stage succeeded
  wait_health
  [[ "$(docker inspect --format '{{.Config.Image}}' "$container")" == "$target" ]]
  [[ "$(docker inspect --format '{{.Id}}' "$container")" != "$old_id" ]]
  if docker container inspect "$old_id" >/dev/null 2>&1; then
    echo "The predecessor of $container still exists after the update." >&2
    exit 1
  fi
  [[ "$(query 'SELECT value FROM docker_update_fixture;')" == 'original fixture' ]]
  assert_replacement_config "$mode"
  case "$mode" in
    mixed) echo "The update button recreated the --mount fixture at the advertised digest." ;;
    binds) echo "The update button recreated the -v-only fixture at the advertised digest." ;;
    legacy) echo "The helper recalculated the legacy job from inspection and recreated the fixture at the advertised digest." ;;
    stable) echo "The helper of 1.3.0 restored it after a failed health check, then recreated it at the advertised digest." ;;
  esac
done

# A collector told by its server which release to run replaces its own container. The server is
# a stand-in on the host: it only answers the collector protocol and names a version.
publish_fixture "$candidate" "$candidate_version" >/dev/null
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj '/CN=fixture authority' \
  -keyout "$work/authority.key" -out "$work/authority.pem" 2>/dev/null
openssl req -newkey rsa:2048 -nodes -subj /CN=collector-server \
  -keyout "$work/server.key" -out "$work/server.csr" 2>/dev/null
printf 'subjectAltName=DNS:collector-server\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n' \
  > "$work/server.ext"
openssl x509 -req -days 1 -in "$work/server.csr" -extfile "$work/server.ext" -out "$work/server.pem" \
  -CA "$work/authority.pem" -CAkey "$work/authority.key" -CAcreateserial 2>/dev/null
chmod 644 "$work/authority.pem"
cat > "$work/collector-server.py" <<'PY'
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import json
import ssl
import sys
import time

work, version = Path(sys.argv[1]), sys.argv[2]
snapshot = json.dumps({"collector_id": 1, "revision": 1, "assignments": [], "unavailable": []})


class Collector(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def reply(self, status, body=""):
        self.send_response(status)
        self.send_header("status-page-agent-protocol", "1")
        self.send_header("ETag", '"fixture"')
        if self.command == "GET" and (work / "order").exists():
            self.send_header("status-page-agent-update", version)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body.encode())

    def do_GET(self):
        with (work / "collector-requests").open("a") as log:
            log.write(f"{self.headers['status-page-agent-version']} {self.headers['status-page-agent-options']}\n")
        if self.headers["If-None-Match"] == '"fixture"':
            time.sleep(2)
            self.reply(304)
        else:
            self.reply(200, snapshot)

    def do_POST(self):
        self.rfile.read(int(self.headers["Content-Length"]))
        self.reply(200, '{"results":[],"replay":null}')


server = ThreadingHTTPServer(("0.0.0.0", 0), Collector)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(work / "server.pem", work / "server.key")
server.socket = context.wrap_socket(server.socket, server_side=True)
(work / "port").write_text(str(server.server_port))
server.serve_forever()
PY
python3 "$work/collector-server.py" "$work" "$candidate_version" > "$work/collector-server.log" 2>&1 &
collector_server=$!
for ((attempt = 0; attempt < 30; attempt++)); do
  [[ -s "$work/port" ]] && break
  sleep 1
done

container="$prefix-collector"
volume="$collector_volume"
docker volume create "$volume" >/dev/null
docker create --name "$container" --hostname docker-update-fixture --restart unless-stopped --read-only --cap-drop ALL \
  --security-opt no-new-privileges:true --sysctl 'net.ipv4.ping_group_range=65532 65532' \
  --group-add "$socket_group" --label "$fixture_label" --network "$primary" \
  --add-host collector-server:host-gateway \
  --mount "type=volume,source=$volume,target=/var/lib/twt-status" \
  --mount type=bind,source=/var/run/docker.sock,target=/var/run/docker.sock \
  --mount "type=bind,source=$work/authority.pem,target=/etc/twt-status/authority.pem,readonly" \
  --env TWT_STATUS_DOCKER_UPDATES=1 --env TWT_STATUS_AGENT_CA_FILE=/etc/twt-status/authority.pem \
  "$launcher" agent --server-url "https://collector-server:$(<"$work/port")" \
  --data-dir /var/lib/twt-status --token-file /var/lib/twt-status/collector.key >/dev/null
python3 -c 'import uuid; print(uuid.uuid4())' |
  fixture_data sh -c 'umask 077; cat > /var/lib/twt-status/collector.key'
docker start "$container" >/dev/null
docker inspect "$container" > "$work/before.json"
old_id="$(docker inspect --format '{{.Id}}' "$container")"
original_ids+=("$old_id")
for ((attempt = 0; attempt < 30; attempt++)); do
  grep -Eq '^1\.3\.0-test\.1 .*self-update' "$work/collector-requests" 2>/dev/null && break
  sleep 1
done
grep -Eq '^1\.3\.0-test\.1 .*self-update' "$work/collector-requests"

touch "$work/order"
wait_stage succeeded
[[ "$(docker inspect --format '{{.Config.Image}}' "$container")" == "$target" ]]
[[ "$(docker inspect --format '{{.Id}}' "$container")" != "$old_id" ]]
assert_replacement_config collector
for ((attempt = 0; attempt < 30; attempt++)); do
  grep -q "^${candidate_version//./\\.} " "$work/collector-requests" && break
  sleep 1
done
grep -q "^${candidate_version//./\\.} " "$work/collector-requests"
[[ "$(docker inspect --format '{{.State.Running}} {{.RestartCount}}' "$container")" == 'true 0' ]]
echo "A collector replaced its own container with the release its server asked for."
