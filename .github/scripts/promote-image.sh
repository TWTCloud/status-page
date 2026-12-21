#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=.github/scripts/image-channels.sh
source "$(dirname -- "${BASH_SOURCE[0]}")/image-channels.sh"
: "${NAMES:?}" "${OFFICIAL_IMAGE:?}" "${TEST_VERSION:?}" "${RELEASE_VERSION:?}" "${RELEASE_NOTES:?}"
valid_test_version "$TEST_VERSION" || fail "Select a published numbered Test version."
[[ "$RELEASE_VERSION" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] ||
  fail "The Stable release version must be MAJOR.MINOR.PATCH."
if version_before "$RELEASE_VERSION" "${TEST_VERSION%-test.*}"; then
  fail "The Stable release version precedes the Test version series."
fi

read_channels
candidate="$(read_channel_file "test/$TEST_VERSION.json")"
[[ -n "$candidate" ]] || fail "$TEST_VERSION was not published to Test."
jq -e --arg image "$OFFICIAL_IMAGE" --arg version "$TEST_VERSION" \
  '.image == $image and .version == $version' <<< "$candidate" >/dev/null ||
  fail "The Test record does not match the official image."
digest="$(jq -er '.digest' <<< "$candidate")"
revision="$(jq -er '.revision' <<< "$candidate")"
valid_digest "$digest" || fail "Invalid digest in the Test record."
[[ "$revision" =~ ^[0-9a-f]{40}$ ]] || fail "Invalid revision in the Test record."
git merge-base --is-ancestor "$revision" "$GITHUB_SHA" ||
  fail "The Test build is outside the history of main."

current="$(read_channel_file stable.json)"
if [[ -n "$current" ]]; then
  current_test="$(jq -er '.version' <<< "$current")"
  current_release="$(jq -er '.release_version' <<< "$current")"
  current_digest="$(jq -er '.digest' <<< "$current")"
  if version_before "$TEST_VERSION" "$current_test" ||
    version_before "$RELEASE_VERSION" "$current_release" ||
    [[ "$RELEASE_VERSION" == "$current_release" && "$digest" != "$current_digest" ]]; then
    fail "This promotion would replace Stable with an older or conflicting release."
  fi
fi

IFS=, read -r -a images <<< "$NAMES"
for image in "${images[@]}"; do
  [[ "$(registry_digest "$image:$TEST_VERSION")" == "$digest" ]] ||
    fail "The candidate index for $image does not match the published Test digest."
  # A previous attempt can have advanced the tag before updating the feed.
  current_test="$(registry_manifest "$image:stable" | jq -r '.annotations["org.opencontainers.image.version"] // empty')"
  if valid_test_version "$current_test" && version_before "$TEST_VERSION" "$current_test"; then
    fail "The Stable image at $image already points to a newer build."
  fi
  if [[ "$(registry_manifest "$image:$RELEASE_VERSION")" != "{}" ]]; then
    [[ "$(registry_digest "$image:$RELEASE_VERSION")" == "$digest" ]] ||
      fail "The image tag $image:$RELEASE_VERSION already has another digest."
  fi
done

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
printf '%s\n' "$RELEASE_NOTES" > "$work/notes"
tag="v$RELEASE_VERSION"
if git ls-remote --exit-code origin "refs/tags/$tag" >/dev/null; then
  git fetch --no-tags origin "refs/tags/$tag"
  existing_revision="$(git rev-parse 'FETCH_HEAD^{commit}')"
  [[ "$existing_revision" == "$revision" ]] || fail "$tag already points to another revision."
else
  [[ "$?" == 2 ]] || fail "Could not read the GitHub release tag."
fi
if existing="$(gh release view "$tag" --repo "$GITHUB_REPOSITORY" --json body,isDraft,isPrerelease)"; then
  if [[ "$(jq -r '.body' <<< "$existing")" != "$(cat "$work/notes")" ]] ||
    ! jq -e '(.isDraft or .isPrerelease) | not' <<< "$existing" >/dev/null; then
    fail "The existing release for $tag differs from the requested publication."
  fi
else
  gh release create "$tag" --repo "$GITHUB_REPOSITORY" --target "$revision" \
    --title "$tag" --notes-file "$work/notes" --latest
fi
git fetch --no-tags origin "refs/tags/$tag"
[[ "$(git rev-parse 'FETCH_HEAD^{commit}')" == "$revision" ]] ||
  fail "GitHub release $tag does not point to the promoted revision."

minor="${RELEASE_VERSION%.*}"
major="${minor%.*}"
for image in "${images[@]}"; do
  copy_index "$image" "$digest" "$RELEASE_VERSION" "$minor" "$major" stable latest
done
notes="$(python3 -c 'import sys; print(sys.stdin.read()[:4000])' < "$work/notes")"
jq --arg release_version "$RELEASE_VERSION" --arg notes "$notes" \
  --arg url "$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/releases/tag/$tag" \
  '. + {release_version: $release_version, release_url: $url, notes: $notes}' \
  <<< "$candidate" > "$work/stable.json"
write_channel_files "$work" stable.json
# shellcheck disable=SC2016 # Literal backquotes for Markdown.
printf '### Stable %s\n\n`%s@%s`\n' "$tag" "$OFFICIAL_IMAGE" "$digest" >> "$GITHUB_STEP_SUMMARY"
