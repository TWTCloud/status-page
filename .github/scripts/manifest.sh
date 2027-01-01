#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=.github/scripts/image-channels.sh
source "$(dirname -- "${BASH_SOURCE[0]}")/image-channels.sh"
: "${NAMES:?}" "${DIGESTS:?}" "${OFFICIAL_IMAGE:?}" "${FORMER_IMAGE:?}" "${TEST_VERSION:?}" "${GITHUB_SHA:?}"
valid_test_version "$TEST_VERSION" || fail "Invalid Test version."
[[ "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]] || fail "Invalid Test revision."

mapfile -t digests < <(find "$DIGESTS" -maxdepth 1 -type f -printf '%f\n' | sort)
[[ "${#digests[@]}" == 2 ]] || fail "Expected exactly two architecture digests."
for digest in "${digests[@]}"; do
  valid_digest "sha256:$digest" || fail "Invalid architecture digest."
done

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/test"
version_path="test/$TEST_VERSION.json"
read_channels
IFS=, read -r -a images <<< "$NAMES"
declare -A image_digests
for image in "${images[@]}"; do
  current="$(registry_manifest "$image:$TEST_VERSION")"
  if [[ "$current" == "{}" ]]; then
    sources=()
    for digest in "${digests[@]}"; do
      sources+=("$image@sha256:$digest")
    done
    docker buildx imagetools create --tag "$image:$TEST_VERSION" \
      --annotation "index:org.opencontainers.image.version=$TEST_VERSION" \
      --annotation "index:org.opencontainers.image.revision=$GITHUB_SHA" "${sources[@]}"
  fi
  digest="$(registry_digest "$image:$TEST_VERSION")"
  current="$(registry_manifest "$image@$digest")"
  jq -e --arg version "$TEST_VERSION" --arg revision "$GITHUB_SHA" '
    .annotations["org.opencontainers.image.version"] == $version and
    .annotations["org.opencontainers.image.revision"] == $revision
  ' <<< "$current" >/dev/null || fail "The immutable tag $image:$TEST_VERSION belongs to another build."
  verify_test_platforms "$current"
  image_digests["$image"]="$digest"
  sha_tag="$image:sha-$GITHUB_SHA"
  if [[ "$(registry_manifest "$sha_tag")" == "{}" ]]; then
    copy_index "$image" "$digest" "sha-$GITHUB_SHA"
  else
    [[ "$(registry_digest "$sha_tag")" == "$digest" ]] || fail "The commit tag $sha_tag already has a different digest."
  fi
done

digest="${image_digests[$OFFICIAL_IMAGE]:?}"
[[ "${image_digests[$FORMER_IMAGE]:?}" == "$digest" ]] || fail "The former image name has another digest."
[[ "$(docker run --rm "$OFFICIAL_IMAGE@$digest" --version)" == "$TEST_VERSION" ]] ||
  fail "The published binary does not report $TEST_VERSION."
TWT_STATUS_EXPECTED_VERSION="$TEST_VERSION" bash .github/scripts/test-image.sh \
  "$OFFICIAL_IMAGE@$digest" amd64 --onboarding-only

notes="$(git show -s --format=%B "$GITHUB_SHA" | python3 -c 'import sys; print(sys.stdin.read()[:4000])')"
# The feed names the image as every release accepts it.
jq -n --arg version "$TEST_VERSION" --arg revision "$GITHUB_SHA" \
  --arg image "$FORMER_IMAGE" --arg digest "$digest" --arg notes "$notes" \
  '{version: $version, revision: $revision, image: $image, digest: $digest, notes: $notes}' > "$work/$version_path"
previous="$(read_channel_file "$version_path")"
if [[ -n "$previous" ]]; then
  jq -e --arg digest "$digest" '.digest == $digest' <<< "$previous" >/dev/null ||
    fail "The public record for $TEST_VERSION already has a different digest."
  printf '%s\n' "$previous" > "$work/$version_path"
fi

# Builds can finish out of order. Check the registry too in case a prior run
# advanced an alias and then failed before committing the public feed.
advance=true
current="$(read_channel_file test.json | jq -r '.version // empty')"
if [[ -n "$current" ]] && version_before "$TEST_VERSION" "$current"; then
  advance=false
fi
for image in "${images[@]}"; do
  for tag in main test; do
    current="$(registry_manifest "$image:$tag" | jq -r '.annotations["org.opencontainers.image.version"] // empty')"
    if valid_test_version "$current" && version_before "$TEST_VERSION" "$current"; then
      advance=false
    fi
  done
done
if [[ "$advance" == true ]]; then
  for image in "${images[@]}"; do
    copy_index "$image" "${image_digests[$image]}" main test
  done
  cp "$work/$version_path" "$work/test.json"
  write_channel_files "$work" "$version_path" test.json
else
  write_channel_files "$work" "$version_path"
fi
# shellcheck disable=SC2016 # Literal backquotes for Markdown.
printf '### Test %s\n\n`%s@%s`\n' "$TEST_VERSION" "$OFFICIAL_IMAGE" "$digest" >> "$GITHUB_STEP_SUMMARY"
