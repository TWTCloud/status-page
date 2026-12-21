#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=.github/scripts/image-channels.sh
source "$(dirname -- "${BASH_SOURCE[0]}")/image-channels.sh"
: "${NAMES:?}" "${OFFICIAL_IMAGE:?}" "${TEST_VERSION:?}" "${RELEASE_NOTES:?}"
valid_test_version "$TEST_VERSION" || fail "Select a published numbered Test version."
test_series="${TEST_VERSION%-test.*}"
RELEASE_VERSION="${RELEASE_VERSION:-$test_series}"
valid_stable_version "$RELEASE_VERSION" ||
  fail "The Stable release version must be MAJOR.MINOR.PATCH."
if version_before "$RELEASE_VERSION" "$test_series"; then
  fail "The Stable release version precedes the Test version series."
fi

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
    current_config="$(image_config "$image@$current_platform")"
    current_test="$(jq -er '.config.Labels["org.opencontainers.image.version"]' <<< "$current_config")"
    current_release="$(jq -er '.config.Env[] | select(startswith("STATUS_PAGE_RELEASE_VERSION=")) |
      ltrimstr("STATUS_PAGE_RELEASE_VERSION=")' <<< "$current_config")"
    if version_before "$TEST_VERSION" "$current_test" ||
      version_before "$RELEASE_VERSION" "$current_release" ||
      [[ "$RELEASE_VERSION" == "$current_release" && "$TEST_VERSION" != "$current_test" ]]; then
      fail "The Stable image at $image already points to a newer or conflicting build."
    fi
  fi
done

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
STATUS_PAGE_EXPECTED_VERSION="$RELEASE_VERSION" \
  bash "$(dirname -- "${BASH_SOURCE[0]}")/test-image.sh" "$OFFICIAL_IMAGE@$digest" amd64 --onboarding-only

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
jq --arg version "$RELEASE_VERSION" --arg digest "$digest" --arg notes "$notes" \
  --arg url "$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/releases/tag/$tag" \
  '. + {version: $version, digest: $digest, test_version: .version, test_digest: .digest,
    release_url: $url, notes: $notes}' \
  <<< "$candidate" > "$work/stable.json"
write_channel_files "$work" stable.json
# shellcheck disable=SC2016 # Literal backquotes for Markdown.
printf '### Stable %s\n\n`%s@%s`\n' "$tag" "$OFFICIAL_IMAGE" "$digest" >> "$GITHUB_STEP_SUMMARY"
