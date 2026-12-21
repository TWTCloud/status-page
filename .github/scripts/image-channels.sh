#!/usr/bin/env bash
# Shared by the two serialized jobs that publish official update channels.
channel_ref=refs/heads/update-channels

fail() {
  echo "::error::$*" >&2
  exit 1
}

valid_test_version() {
  [[ "$1" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)-test\.[1-9][0-9]*$ ]]
}

valid_digest() {
  [[ "$1" =~ ^sha256:[0-9a-f]{64}$ ]]
}

version_before() {
  [[ "$1" != "$2" && "$(printf '%s\n' "$1" "$2" | sort -V | sed -n '1p')" == "$1" ]]
}

read_channels() {
  local result
  channels_head=""
  if git ls-remote --exit-code origin "$channel_ref" >/dev/null; then
    git fetch --no-tags origin "$channel_ref"
    channels_head="$(git rev-parse FETCH_HEAD)"
  else
    result=$?
    [[ "$result" == 2 ]] || fail "Could not read the public update-channel branch."
  fi
}

read_channel_file() {
  local path="$1"
  if [[ -n "$channels_head" ]] && git cat-file -e "$channels_head:$path" 2>/dev/null; then
    git show "$channels_head:$path"
  fi
}

write_channel_files() (
  # Update only the feed branch and preserve the checkout and all prior releases.
  local directory="$1" path object tree revision
  shift
  export GIT_INDEX_FILE="$directory/index"
  local -a parent=()
  if [[ -n "$channels_head" ]]; then
    git read-tree "$channels_head"
    parent=(-p "$channels_head")
  fi
  for path in "$@"; do
    object="$(git hash-object -w "$directory/$path")"
    git update-index --add --cacheinfo "100644,$object,$path"
  done
  tree="$(git write-tree)"
  if [[ -n "$channels_head" && "$tree" == "$(git rev-parse "$channels_head^{tree}")" ]]; then
    return
  fi
  revision="$(git -c user.name='github-actions[bot]' \
    -c user.email='41898282+github-actions[bot]@users.noreply.github.com' \
    commit-tree "$tree" "${parent[@]}" -m "Publish status-page update channel")"
  git push origin "$revision:$channel_ref"
)

registry_manifest() {
  local reference="$1" output
  if output="$(docker buildx imagetools inspect --raw "$reference" 2>&1)"; then
    printf '%s\n' "$output"
  elif [[ "$output" == *": not found" || "$output" == *"manifest unknown"* ]]; then
    printf '{}\n'
  else
    fail "$output"
  fi
}

registry_digest() {
  local digest
  digest="$(docker buildx imagetools inspect "$1" --format '{{.Manifest.Digest}}')"
  valid_digest "$digest" || fail "Invalid digest for $1."
  printf '%s\n' "$digest"
}

copy_index() {
  local image="$1" digest="$2" tag
  shift 2
  local -a args=()
  for tag in "$@"; do
    args+=(--tag "$image:$tag")
  done
  docker buildx imagetools create --prefer-index=false "${args[@]}" "$image@$digest"
  for tag in "$@"; do
    [[ "$(registry_digest "$image:$tag")" == "$digest" ]] || fail "Digest changed for $image:$tag."
  done
}
