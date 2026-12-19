#!/usr/bin/env bash
# Starts Keycloak with the realm of realm.json, whose client secret and passwords are generated
# here, then runs the ignored tests of tests/oidc_keycloak.rs against it.
set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
fixture_dir=$(mktemp -d)
container="status-page-keycloak-${fixture_dir##*.}"
cleanup() {
  local status=$?
  if ((status != 0)); then
    docker logs "$container" >&2 || true
  fi
  docker rm -fv "$container" >/dev/null 2>&1 || true
  rm -rf "$fixture_dir"
}
trap cleanup EXIT

KEYCLOAK_CLIENT_SECRET=$(openssl rand -hex 32)
KEYCLOAK_USER_PASSWORD=$(openssl rand -hex 24)
export KEYCLOAK_CLIENT_SECRET KEYCLOAK_USER_PASSWORD

# Keycloak runs as another user in its container: it must be able to read the realm.
mkdir "$fixture_dir/import"
chmod 0755 "$fixture_dir" "$fixture_dir/import"
sed -e "s/__CLIENT_SECRET__/$KEYCLOAK_CLIENT_SECRET/" -e "s/__USER_PASSWORD__/$KEYCLOAK_USER_PASSWORD/g" \
  "$script_dir/realm.json" > "$fixture_dir/import/status-page-realm.json"
chmod 0644 "$fixture_dir/import/status-page-realm.json"

image='quay.io/keycloak/keycloak:26.8.3@sha256:d4b6ba7b426d96b94d4b47d631d6eaa435c86a4857785491522aec92c51bc222'
docker run --detach --name "$container" --publish 127.0.0.1::8080 \
  --mount "type=bind,source=$fixture_dir/import,target=/opt/keycloak/data/import,readonly" \
  "$image" start-dev --import-realm >/dev/null

address=$(docker port "$container" 8080/tcp)
export KEYCLOAK_ISSUER="http://127.0.0.1:${address##*:}/realms/status-page"

cargo test --locked --test oidc_keycloak --no-run

ready=false
for ((attempt = 0; attempt < 90; attempt++)); do
  if curl --noproxy '*' --silent --fail "$KEYCLOAK_ISSUER/.well-known/openid-configuration" >/dev/null; then
    ready=true
    break
  fi
  sleep 2
done
if [[ "$ready" != true ]]; then
  echo 'Keycloak did not start' >&2
  exit 1
fi

cargo test --locked --test oidc_keycloak -- --ignored
