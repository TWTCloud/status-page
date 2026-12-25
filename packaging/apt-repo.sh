#!/usr/bin/env bash
# Maintain a signed APT repository with a "test" and a "stable" suite.
# Usage: apt-repo.sh add DIRECTORY SUITE PACKAGE.deb...
#        apt-repo.sh promote DIRECTORY TEST_VERSION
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

[[ $# -ge 3 ]] || { sed -n '2,6p' "$0" >&2; exit 2; }
: "${APT_SIGNING_KEY_ID:?The identifier of the signing key}"
command=$1
mkdir -p "$2"
repository="$(cd -- "$2" && pwd)"
shift 2
umask 022

case "$command" in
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
