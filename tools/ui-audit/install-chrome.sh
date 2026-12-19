#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
version=$(<"$here/chrome-version")
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64)
    platform=linux64
    checksum=698e182d4e1144476a76e1453057a7cd8b4a5532270ff8813942df620b02a802
    ;;
  Darwin-arm64)
    platform=mac-arm64
    checksum=8f64b835cbc04ab0a6f6cf014fcf5b1acd97bc386045e96d5e3d8fddc9714a54
    ;;
  Darwin-x86_64)
    platform=mac-x64
    checksum=07deeee4d25bd2e561f7c5c215dd777e0d691f2088956f73d473323a8d3075a8
    ;;
  *)
    echo 'Chrome Headless Shell is pinned for Linux x64 and macOS arm64/x64.' >&2
    exit 1
    ;;
esac

root=${1:-"$here/../../target/ui-audit-chrome"}
mkdir -p "$root"
root=$(cd "$root" && pwd -P)
destination="$root/$version-$platform"
binary="$destination/chrome-headless-shell"
if [[ ! -x "$binary" ]]; then
  lock="$destination.lock"
  if ! mkdir "$lock"; then
    echo "Cannot acquire installation lock at $lock." >&2
    exit 1
  fi
  stage=$(mktemp -d "$root/.chrome.XXXXXXXX")
  trap 'rm -rf "$stage"; rmdir "$lock"' EXIT
  if [[ ! -x "$binary" ]]; then
    archive="chrome-headless-shell-$platform.zip"
    curl --fail --silent --show-error --location --retry 2 --max-time 120 \
      "https://storage.googleapis.com/chrome-for-testing-public/$version/$platform/$archive" \
      --output "$stage/$archive"
    printf '%s  %s\n' "$checksum" "$stage/$archive" | shasum -c -a 256 >&2
    unzip -q "$stage/$archive" -d "$stage"
    mv "$stage/chrome-headless-shell-$platform" "$destination"
  fi
fi
[[ -x "$binary" ]]
printf '%s\n' "$binary"
