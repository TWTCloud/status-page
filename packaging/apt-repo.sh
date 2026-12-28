#!/usr/bin/env bash
# Usage: apt-repo.sh absent URL
#        apt-repo.sh fetch DIRECTORY KEYS URL
#        apt-repo.sh add DIRECTORY KEYS PACKAGE.deb...
#        apt-repo.sh promote DIRECTORY KEYS TEST_VERSION
# add and promote receive only the selected APT_SIGNING_KEY and APT_SIGNING_PASSPHRASE.
set -euo pipefail

architectures=(amd64 arm64)

fail() { echo "$*" >&2; exit 1; }

download() {
  local url=$1 protocol='=https'
  shift
  if [[ "$url" == http://127.0.0.1:* ]]; then protocol='=http'; fi
  curl -q --silent --show-error --proto "$protocol" --max-time 300 "$@" "$url"
}

verify() {
  local suite=$1 status
  shift
  status="$(gpgv --status-fd 1 --keyring "$keys/$suite/archive-keyring.gpg" "$@")" ||
    fail "Invalid signature for $suite."
  [[ "$(awk '$2 == "VALIDSIG" { print $12 }' <<<"$status")" == "$(cat "$keys/$suite/primary.fingerprint")" ]] ||
    fail "Unexpected signing certificate for $suite."
}

index() (
  local suite=$1 arch directory release primary signing secret
  primary="$(cat "$keys/$suite/primary.fingerprint")"
  signing="$(cat "$keys/$suite/signing.fingerprint")"
  : "${APT_SIGNING_KEY:?Set the signing subkey for the selected suite}"
  gpg --batch --quiet --import <<< "$APT_SIGNING_KEY"
  unset APT_SIGNING_KEY
  secret="$(gpg --batch --with-colons --list-secret-keys |
    awk -F: '$1 == "sec" || $1 == "ssb" { type = $1; available = $15 }
      $1 == "fpr" && (type == "sec" || available != "#") { print type, available, $10 }')"
  [[ "$secret" == "$(printf 'sec # %s\nssb + %s' "$primary" "$signing")" ]] ||
    fail "Expected only the $suite signing subkey, with no primary secret key."

  cd "$repository"
  for arch in "${architectures[@]}"; do
    directory="dists/$suite/main/binary-$arch"
    mkdir -p "$directory" "pool/$suite/$arch"
    {
      apt-ftparchive packages "pool/$suite/$arch"
      apt-ftparchive packages "pool/$suite/all"
    } > "$directory/Packages"
    gzip --no-name --force --keep "$directory/Packages"
  done
  rm -f "dists/$suite/Release" "dists/$suite/InRelease" "dists/$suite/Release.gpg"
  release="$work/Release"
  apt-ftparchive \
    -o APT::FTPArchive::Release::Origin="TWT Cloud" \
    -o APT::FTPArchive::Release::Label=twt-status \
    -o APT::FTPArchive::Release::Suite="$suite" \
    -o APT::FTPArchive::Release::Codename="$suite" \
    -o APT::FTPArchive::Release::Components=main \
    -o APT::FTPArchive::Release::Architectures="${architectures[*]}" \
    release "dists/$suite" > "$release"
  install -m 0644 "$release" "dists/$suite/Release"
  local -a options=(--batch --yes --local-user "$signing!" --digest-algo SHA256
    --pinentry-mode loopback --passphrase-fd 3)
  gpg "${options[@]}" --clearsign --output "dists/$suite/InRelease" "$release" 3<<<"${APT_SIGNING_PASSPHRASE:-}"
  gpg "${options[@]}" --armor --detach-sign --output "dists/$suite/Release.gpg" "$release" 3<<<"${APT_SIGNING_PASSPHRASE:-}"
  verify "$suite" "dists/$suite/InRelease"
)

add() {
  local suite=$1 package arch name version target
  shift
  (($#)) || fail "No package to add."
  for package in "$@"; do
    arch="$(dpkg-deb --field "$package" Architecture)"
    name="$(dpkg-deb --field "$package" Package)"
    version="$(dpkg-deb --field "$package" Version)"
    target="$repository/pool/$suite/$arch/${name}_${version}_$arch.deb"
    package_path "$suite" "${target#"$repository/"}" "$arch" || fail "Unexpected package: $package"
    mkdir -p "${target%/*}"
    if [[ -e "$target" ]]; then
      cmp -s "$package" "$target" || fail "${target##*/} is already published with another content."
    else
      install -m 0644 "$package" "$target"
    fi
  done
  # Keep the last few versions, so that one of them can still be promoted.
  for arch in "${architectures[@]}" all; do
    mkdir -p "$repository/pool/$suite/$arch"
    for name in twt-status twt-status-collector twt-status-archive-keyring; do
      find "$repository/pool/$suite/$arch" -name "${name}_*.deb" |
        sort --version-sort --reverse | tail -n +6 |
        while read -r package; do rm "$package"; done
    done
  done
  index "$suite"
}

package_path() {
  local suite=$1 file=$2 arch=$3
  [[ "$file" =~ ^pool/$suite/all/twt-status-archive-keyring_[0-9]{8}_all\.deb$ ]] ||
    [[ ( "$arch" == amd64 || "$arch" == arm64 ) &&
       "$file" =~ ^pool/$suite/$arch/twt-status(-collector)?_[0-9]+\.[0-9]+\.[0-9]+~test\.[0-9]+_$arch\.deb$ ]]
}

absent() {
  local url=${1%/} suite code
  for suite in test stable; do
    code="$(download "$url/dists/$suite/InRelease" --output /dev/null --write-out '%{http_code}')" ||
      fail "Could not read the $suite index at $url."
    [[ "$code" == 404 ]] || fail "$url/dists/$suite/InRelease answered HTTP $code. Expected 404."
  done
}

fetch() {
  local url=${1%/} suite directory arch name sum file code
  for suite in test stable; do
    directory="$repository/dists/$suite"
    code="$(download "$url/dists/$suite/InRelease" --output "$work/InRelease" --write-out '%{http_code}')"
    # Test exists before Stable has its first promotion.
    [[ "$code" == 404 && "$suite" == stable ]] && continue
    [[ "$code" == 200 ]] || fail "$url/dists/$suite/InRelease answered HTTP $code."
    mkdir -p "$directory"
    install -m 0644 "$work/InRelease" "$directory/InRelease"
    rm -f "$work/clear"
    verify "$suite" --output "$work/clear" "$directory/InRelease"
    for name in Release Release.gpg; do
      download "$url/dists/$suite/$name" --fail --output "$directory/$name"
    done
    cmp -s "$work/clear" "$directory/Release" || fail "$suite: Release differs from InRelease."
    verify "$suite" "$directory/Release.gpg" "$directory/Release"
    grep -qx "Suite: $suite" "$directory/Release" || fail "$url serves another suite as $suite."
    for arch in "${architectures[@]}"; do
      mkdir -p "$directory/main/binary-$arch"
      for name in "main/binary-$arch/Packages" "main/binary-$arch/Packages.gz"; do
        sum="$(awk -v name="$name" '/^[A-Za-z0-9]+:/ { listed = ($0 == "SHA256:") } listed && $3 == name { print $1 }' \
          "$directory/Release")"
        download "$url/dists/$suite/$name" --fail --output "$directory/$name"
        sha256sum --check --quiet <<<"$sum  $directory/$name" || fail "$suite/$name does not match its signed index."
      done
      gzip -dc "$directory/$name" | cmp - "$directory/main/binary-$arch/Packages"
      while read -r sum file; do
        package_path "$suite" "$file" "$arch" || fail "Unexpected file in $suite: $file"
        mkdir -p "$repository/${file%/*}"
        if [[ ! -f "$repository/$file" ]]; then
          download "$url/$file" --fail --output "$repository/$file"
        fi
        sha256sum --check --quiet <<<"$sum  $repository/$file" || fail "$file does not match its signed index."
      done < <(awk '$1 == "Filename:" { file = $2 } $1 == "SHA256:" { sum = $2 }
        /^$/ && file != "" { print sum, file; file = sum = "" }
        END { if (file != "") print sum, file }' "$directory/main/binary-$arch/Packages")
    done
  done
}

if [[ "${1:-}" == absent && $# -eq 2 ]]; then
  absent "$2"
  exit
fi
[[ $# -ge 4 ]] || { sed -n '2,5p' "$0" >&2; exit 2; }
command=$1
mkdir -p "$2"
repository="$(cd -- "$2" && pwd)"
keys="$(cd -- "$3" && pwd)"
shift 3
umask 022
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export GNUPGHOME="$work/gnupg"
install -d -m 0700 "$GNUPGHOME"

case "$command" in
  fetch) fetch "$@" ;;
  add) add test "$@" ;;
  promote)
    version=${1/-test./\~test.}
    [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+~test\.[0-9]+$ ]] || fail "Name a numbered Test version."
    mapfile -t packages < <(find "$repository/pool/test" -name "*_${version}_*.deb" | sort)
    (("${#packages[@]}")) || fail "Test does not serve $1."
    keyring="$(find "$repository/pool/test/all" -name 'twt-status-archive-keyring_*.deb' | sort -V | tail -n 1)"
    [[ -n "$keyring" ]] || fail "Test does not serve the archive keyring."
    mkdir -p "$repository/pool/stable"
    newest="$(find "$repository/pool/stable" -name '*~test.*.deb' -printf '%f\n' | cut -d_ -f2 | sort --version-sort | tail -n 1)"
    if [[ -n "$newest" ]] && dpkg --compare-versions "$version" lt "$newest"; then
      fail "Stable already serves the later $newest."
    fi
    # Stable names a build after its release alone: one build per release number.
    if [[ -n "$(find "$repository/pool/stable" -name "*_${version%\~test.*}~test.*.deb" ! -name "*_${version}_*.deb")" ]]; then
      fail "Stable already serves ${version%\~test.*} from another build."
    fi
    add stable "${packages[@]}" "$keyring"
    ;;
  *) fail "Unknown command: $command" ;;
esac
