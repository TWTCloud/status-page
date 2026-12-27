#!/usr/bin/env bash
# Image names to publish. GHCR always; Docker Hub only when its namespace
# and user name variables and its token secret exist, otherwise a warning
# and no failure.
set -euo pipefail

ghcr="ghcr.io/${OWNER,,}/twt-status"
# Releases up to 1.3.0 only read, and only update to, the name they were published under.
former="ghcr.io/${OWNER,,}/status-page"
names=("$ghcr" "$former")
dockerhub=false
if [[ -n "${DOCKERHUB_NAMESPACE:-}" && -n "${DOCKERHUB_USERNAME:-}" && -n "${DOCKERHUB_TOKEN:-}" ]]; then
  namespace="${DOCKERHUB_NAMESPACE,,}"
  if [[ ! "$namespace" =~ ^[a-z0-9]+([._-][a-z0-9]+)*$ ]]; then
    echo "::error::DOCKERHUB_NAMESPACE is not a valid Docker Hub namespace."
    exit 1
  fi
  names+=("docker.io/$namespace/twt-status" "docker.io/$namespace/status-page")
  dockerhub=true
else
  echo "::warning title=Docker Hub skipped::Set the DOCKERHUB_NAMESPACE and DOCKERHUB_USERNAME variables and the DOCKERHUB_TOKEN secret to publish to Docker Hub. Publishing to GHCR only."
fi

{
  echo "dockerhub=$dockerhub"
  echo "ghcr=$ghcr"
  echo "former=$former"
  echo "names=$(IFS=,; echo "${names[*]}")"
  echo "images<<EOF_IMAGES"
  printf '%s\n' "${names[@]}"
  echo "EOF_IMAGES"
} >> "$GITHUB_OUTPUT"
printf 'Publishing to: %s\n' "${names[@]}"
