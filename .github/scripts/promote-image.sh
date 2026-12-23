#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=.github/scripts/image-channels.sh
source "$(dirname -- "${BASH_SOURCE[0]}")/image-channels.sh"
: "${NAMES:?}" "${OFFICIAL_IMAGE:?}" "${TEST_VERSION:?}" "${RELEASE_NOTES:?}"
valid_test_version "$TEST_VERSION" || fail "Select a published numbered Test version."
RELEASE_VERSION="${TEST_VERSION%-test.*}"

read_channels
candidate="$(read_channel_file "test/$TEST_VERSION.json")"
[[ -n "$candidate" ]] || fail "$TEST_VERSION was not published to Test."
jq -e --arg image "$OFFICIAL_IMAGE" --arg version "$TEST_VERSION" \
  '.image == $image and .version == $version' <<< "$candidate" >/dev/null ||
  fail "The Test record does not match the official image."
test_digest="$(jq -er '.digest' <<< "$candidate")"
revision="$(jq -er '.revision' <<< "$candidate")"
valid_digest "$test_digest" || fail "Invalid digest in the Test record."
[[ "$revision" =~ ^[0-9a-f]{40}$ ]] || fail "Invalid revision in the Test record."
git merge-base --is-ancestor "$revision" "$GITHUB_SHA" ||
  fail "The Test build is outside the history of main."

current="$(read_channel_file stable.json)"
if [[ -n "$current" ]]; then
  current_test="$(jq -er '.test_version' <<< "$current")"
  current_release="$(jq -er '.version' <<< "$current")"
  if version_before "$TEST_VERSION" "$current_test" ||
    version_before "$RELEASE_VERSION" "$current_release" ||
    [[ "$RELEASE_VERSION" == "$current_release" && "$TEST_VERSION" != "$current_test" ]]; then
    fail "This promotion would replace Stable with an older or conflicting release."
  fi
fi

IFS=, read -r -a images <<< "$NAMES"
for image in "${images[@]}"; do
  [[ "$(registry_digest "$image:$TEST_VERSION")" == "$test_digest" ]] ||
    fail "The candidate index for $image does not match the published Test digest."
  # A previous attempt can have advanced the tag before updating the feed.
  current_index="$(registry_manifest "$image:stable")"
  if [[ "$current_index" != "{}" ]]; then
    current_platform="$(platform_digest amd64 <<< "$current_index")"
    current_config="$(runtime_config amd64 "$image@$current_platform")"
    current_test="$(jq -er '.Labels["org.opencontainers.image.version"]' <<< "$current_config")"
    current_release="$(jq -er '.Env[] | select(startswith("STATUS_PAGE_RELEASE_VERSION=")) |
      ltrimstr("STATUS_PAGE_RELEASE_VERSION=")' <<< "$current_config")"
    if ! valid_test_version "$current_test" || ! valid_stable_version "$current_release"; then
      fail "The Stable image at $image has invalid release metadata."
    fi
    if version_before "$TEST_VERSION" "$current_test" ||
      version_before "$RELEASE_VERSION" "$current_release" ||
      [[ "$RELEASE_VERSION" == "$current_release" && "$TEST_VERSION" != "$current_test" ]]; then
      fail "The Stable image at $image already points to a newer or conflicting build."
    fi
  fi
done

# Already Stable: move the tags to the recorded digest. Re-running the checks of
# the current main against an older release would reject a published image.
if [[ -n "$current" && "$(jq -er '.test_version' <<< "$current")" == "$TEST_VERSION" ]]; then
  digest="$(jq -er '.digest' <<< "$current")"
  valid_digest "$digest" || fail "Invalid digest in the Stable record."
  for image in "${images[@]}"; do
    [[ "$(registry_digest "$image:$RELEASE_VERSION")" == "$digest" ]] ||
      fail "The image tag $image:$RELEASE_VERSION does not match the Stable record."
    copy_index "$image" "$digest" "${RELEASE_VERSION%%.*}" stable latest
  done
  printf '### Stable v%s, tags moved\n\n`%s@%s`\n' "$RELEASE_VERSION" "$OFFICIAL_IMAGE" "$digest" >> "$GITHUB_STEP_SUMMARY"
  exit 0
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
epoch="$(git show -s --format=%ct "$revision")"
digest="$(derive_stable_index "$work/image" "$OFFICIAL_IMAGE@$test_digest" "$NAMES" "$RELEASE_VERSION" "$epoch")"
valid_digest "$digest" && [[ "$digest" != "$test_digest" ]] || fail "The Stable build did not produce a new index."
for image in "${images[@]}"; do
  verify_stable_derivative "$image" "$test_digest" "$digest" "$RELEASE_VERSION"
  if [[ "$(registry_manifest "$image:$RELEASE_VERSION")" != "{}" ]]; then
    [[ "$(registry_digest "$image:$RELEASE_VERSION")" == "$digest" ]] ||
      fail "The image tag $image:$RELEASE_VERSION already has another digest."
  fi
done
[[ "$(docker run --rm "$OFFICIAL_IMAGE@$digest" --version)" == "$RELEASE_VERSION" ]] ||
  fail "The published Stable binary does not report $RELEASE_VERSION."
# Run the checks that shipped with this build: later ones may expect behaviour it does not have.
git archive "$revision" .github/scripts | tar -x -C "$work"
STATUS_PAGE_EXPECTED_VERSION="$RELEASE_VERSION" \
  bash "$work/.github/scripts/test-image.sh" "$OFFICIAL_IMAGE@$digest" amd64 --onboarding-only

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

for image in "${images[@]}"; do
  copy_index "$image" "$digest" "$RELEASE_VERSION" "${RELEASE_VERSION%%.*}" stable latest
done
notes="$(python3 -c 'import sys; print(sys.stdin.read()[:4000])' < "$work/notes")"
jq --arg version "$RELEASE_VERSION" --arg digest "$digest" --arg notes "$notes" \
  --arg url "$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/releases/tag/$tag" \
  '. + {version: $version, digest: $digest, test_version: .version, test_digest: .digest,
    release_url: $url, notes: $notes}' \
  <<< "$candidate" > "$work/stable.json"
write_channel_files "$work" stable.json
# shellcheck disable=SC2016 # Literal backquotes for Markdown.
printf '### Stable %s\n\n`%s@%s`\n' "$tag" "$OFFICIAL_IMAGE" "$digest" >> "$GITHUB_STEP_SUMMARY"
