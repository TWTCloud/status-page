#!/usr/bin/env bash
# One multi-architecture index per registry, from the per-architecture
# digests pushed by the publish jobs to that same registry.
set -euo pipefail
: "${NAMES:?}" "${TAGS:?}" "${DIGESTS:?}"

mapfile -t digest_files < <(find "$DIGESTS" -maxdepth 1 -type f -printf '%f\n' | sort)
if [[ ${#digest_files[@]} -ne 2 ]]; then
  echo "::error::Expected 2 architecture digests, found ${#digest_files[@]}."
  exit 1
fi

IFS=, read -r -a images <<< "$NAMES"
for name in "${images[@]}"; do
  args=()
  while IFS= read -r tag; do
    [[ "$tag" == "$name:"* ]] && args+=(--tag "$tag")
  done <<< "$TAGS"
  if [[ ${#args[@]} -eq 0 ]]; then
    echo "::error::No tag computed for $name."
    exit 1
  fi
  for digest in "${digest_files[@]}"; do
    args+=("$name@sha256:$digest")
  done
  docker buildx imagetools create "${args[@]}"
  first_tag="$(grep -m1 "^$name:" <<< "$TAGS")"
  docker buildx imagetools inspect "$first_tag"
  {
    echo "### $name"
    # shellcheck disable=SC2016 # literal backquotes for Markdown
    grep "^$name:" <<< "$TAGS" | sed 's/^/- `/; s/$/`/'
  } >> "$GITHUB_STEP_SUMMARY"
done
