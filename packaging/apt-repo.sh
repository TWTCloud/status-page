#!/usr/bin/env bash
# Maintain a signed APT repository with a "test" and a "stable" suite.
# Usage: apt-repo.sh absent URL
#        apt-repo.sh fetch DIRECTORY URL KEYRING
#        apt-repo.sh add DIRECTORY SUITE PACKAGE.deb...
#        apt-repo.sh promote DIRECTORY TEST_VERSION
# "absent" succeeds only when the address answers 404: no repository is published there yet.
# "fetch" copies the published packages, verified, so that a publication only adds to them.
# Promotion gives Stable the very files Test serves. The signing key is APT_SIGNING_KEY_ID,
# already in GNUPGHOME, with APT_SIGNING_PASSPHRASE when it has one. No key is created here.
set -euo pipefail

keep=5
architectures=(amd64 arm64)

fail() {
  echo "$*" >&2
  exit 1
}

sign() {
  local -a options=(--batch --yes --local-user "$APT_SIGNING_KEY_ID" --digest-algo SHA256)
  if [[ -n "${APT_SIGNING_PASSPHRASE:-}" ]]; then
    gpg "${options[@]}" --pinentry-mode loopback --passphrase-fd 3 "$@" 3<<<"$APT_SIGNING_PASSPHRASE"
  else
    gpg "${options[@]}" "$@"
  fi
}

index() {
  local suite=$1 arch directory release
  for arch in "${architectures[@]}"; do
    directory="dists/$suite/main/binary-$arch"
    mkdir -p "$directory" "pool/$suite/$arch"
    apt-ftparchive packages "pool/$suite/$arch" > "$directory/Packages"
    gzip --no-name --force --keep "$directory/Packages"
  done
  rm -f "dists/$suite/Release" "dists/$suite/InRelease" "dists/$suite/Release.gpg"
  release="$(mktemp)"
  apt-ftparchive \
    -o APT::FTPArchive::Release::Origin="TWT Cloud" \
    -o APT::FTPArchive::Release::Label=status-page \
    -o APT::FTPArchive::Release::Suite="$suite" \
    -o APT::FTPArchive::Release::Codename="$suite" \
    -o APT::FTPArchive::Release::Components=main \
    -o APT::FTPArchive::Release::Architectures="${architectures[*]}" \
    release "dists/$suite" > "$release"
  install -m 0644 "$release" "dists/$suite/Release"
  rm -f "$release"
  sign --clearsign --output "dists/$suite/InRelease" "dists/$suite/Release"
  sign --armor --detach-sign --output "dists/$suite/Release.gpg" "dists/$suite/Release"
}

# Files to add are named package_version_architecture.deb, as build-deb.sh names them.
add() {
  local suite=$1 package arch name target
  shift
  [[ "$suite" == test || "$suite" == stable ]] || fail "Unknown suite: $suite"
  (($#)) || fail "No package to add."
  for package in "$@"; do
    arch="$(dpkg-deb --field "$package" Architecture)"
    name="$(dpkg-deb --field "$package" Package)_$(dpkg-deb --field "$package" Version)_$arch.deb"
    target="$repository/pool/$suite/$arch"
    mkdir -p "$target"
    if [[ -e "$target/$name" ]]; then
      cmp -s "$package" "$target/$name" || fail "$name is already published with another content."
    else
      install -m 0644 "$package" "$target/$name"
    fi
  done
  # Keep the last few versions, so that one of them can still be promoted.
  for arch in "${architectures[@]}"; do
    mkdir -p "$repository/pool/$suite/$arch"
    for name in status-page status-page-collector; do
      find "$repository/pool/$suite/$arch" -name "${name}_*.deb" |
        sort --version-sort --reverse | tail -n +$((keep + 1)) |
        while read -r package; do rm "$package"; done
    done
  done
  # Both suites, so that a source of either one finds it from the first publication.
  # Not "&&": it would let a failed signature pass unnoticed.
  (cd "$repository"; index test; index stable)
}

# A failed read proves nothing: taken for an absence, it would rebuild the repository from nothing.
absent() {
  local index code
  index="${1%/}/dists/test/InRelease"
  # No --location: a redirect is not an absence either.
  code="$(curl --silent --show-error --max-time 30 --output /dev/null --write-out '%{http_code}' "$index")" ||
    fail "Could not read $index: nothing proves that no repository is published there."
  [[ "$code" != 200 ]] || fail "A repository is already published at ${1%/}."
  [[ "$code" == 404 ]] ||
    fail "$index answered HTTP $code: only a 404 proves that no repository is published there."
}

download() {
  curl --fail --silent --show-error --location --proto '=https,file' --proto-redir '=https' \
    --retry 3 --max-time 300 --output "$2" "$1"
}

fetch() {
  local url=${1%/} keyring=$2 suite arch name sum file work
  work="$(mktemp -d)"
  for suite in test stable; do
    download "$url/dists/$suite/InRelease" "$work/InRelease"
    rm -f "$work/Release"
    gpgv --quiet --keyring "$keyring" --output "$work/Release" "$work/InRelease"
    grep -qx "Suite: $suite" "$work/Release" || fail "$url serves another suite as $suite."
    for arch in "${architectures[@]}"; do
      name="main/binary-$arch/Packages"
      sum="$(awk -v name="$name" '/^[A-Za-z0-9]+:/ { listed = ($0 == "SHA256:") } listed && $3 == name { print $1 }' \
        "$work/Release")"
      download "$url/dists/$suite/$name" "$work/Packages"
      sha256sum --check --quiet <<<"$sum  $work/Packages" || fail "$suite/$name does not match its signed index."
      while read -r sum file; do
        [[ "$file" =~ ^pool/$suite/$arch/status-page(-collector)?_[0-9]+\.[0-9]+\.[0-9]+~test\.[0-9]+_$arch\.deb$ ]] ||
          fail "Unexpected file in $suite: $file"
        mkdir -p "$repository/pool/$suite/$arch"
        download "$url/$file" "$repository/$file"
        sha256sum --check --quiet <<<"$sum  $repository/$file" || fail "$file does not match its signed index."
      done < <(awk '$1 == "Filename:" { file = $2 } $1 == "SHA256:" { sum = $2 } /^$/ { print sum, file }' \
        "$work/Packages")
    done
  done
  rm -rf "$work"
}

# No directory to prepare: it only reads the address.
if [[ "${1:-}" == absent && $# -eq 2 ]]; then
  absent "$2"
  exit
fi
[[ $# -ge 3 ]] || { sed -n '2,10p' "$0" >&2; exit 2; }
command=$1
mkdir -p "$2"
repository="$(cd -- "$2" && pwd)"
shift 2
umask 022

[[ "$command" == fetch ]] || : "${APT_SIGNING_KEY_ID:?The identifier of the signing key}"

case "$command" in
  fetch) fetch "$@" ;;
  add) add "$@" ;;
  promote)
    version=${1/-test./\~test.}
    [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+~test\.[0-9]+$ ]] || fail "Name a numbered Test version."
    mapfile -t packages < <(find "$repository/pool/test" -name "*_${version}_*.deb" | sort)
    ((${#packages[@]})) || fail "Test does not serve $1."
    mkdir -p "$repository/pool/stable"
    newest="$(find "$repository/pool/stable" -name '*.deb' -printf '%f\n' | cut -d_ -f2 | sort --version-sort | tail -n 1)"
    if [[ -n "$newest" ]] && dpkg --compare-versions "$version" lt "$newest"; then
      fail "Stable already serves the later $newest."
    fi
    # Stable names a build after its release alone: one build per release number.
    if [[ -n "$(find "$repository/pool/stable" -name "*_${version%\~test.*}~test.*.deb" ! -name "*_${version}_*.deb")" ]]; then
      fail "Stable already serves ${version%\~test.*} from another build."
    fi
    add stable "${packages[@]}"
    ;;
  *) fail "Unknown command: $command" ;;
esac
