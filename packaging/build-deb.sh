#!/usr/bin/env bash
# Package an already built binary, the one of the image, for Debian 13. Nothing is compiled.
# Usage: build-deb.sh BINARY VERSION ARCH OUTPUT_DIR
#   BINARY has beside it, in third-party/, the notices of the image it comes from.
#   VERSION is what the binary reports, for example 1.5.0-test.42.
set -euo pipefail

[[ $# == 4 ]] || { sed -n '2,5p' "$0" >&2; exit 2; }
binary=$1 version=$2 arch=$3 output=$4
[[ -f "$binary" ]] || { echo "No binary at $binary" >&2; exit 1; }
notices="$(dirname -- "$binary")/third-party"
[[ -f "$notices/NOTICES.txt" ]] || { echo "No third-party notices at $notices" >&2; exit 1; }
number='(0|[1-9][0-9]*)'
[[ "$version" =~ ^$number\.$number\.$number(-test\.$number)?$ ]] || { echo "Invalid version: $version" >&2; exit 1; }
[[ "$arch" == amd64 || "$arch" == arm64 ]] || { echo "Unsupported architecture: $arch" >&2; exit 1; }
# "~" sorts a Test build before the release of the same number.
debian_version=${version/-test./\~test.}
maintainer=${DEB_MAINTAINER:-TWT Cloud <maintainers@example.invalid>}

packaging="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
umask 022
mkdir -p "$output"

for package in twt-status twt-status-collector; do
  root="$work/$package"
  install -d "$root/DEBIAN" "$root/usr/bin" "$root/usr/lib/twt-status" \
    "$root/usr/lib/systemd/system" "$root/usr/lib/sysusers.d" "$root/usr/share/doc/$package"
  install -m 0755 "$binary" "$root/usr/bin/twt-status"
  printf '%s\n' "$package" > "$root/usr/lib/twt-status/apt-package"
  install -m 0644 "$packaging/systemd/$package.service" "$packaging/systemd/twt-status-update.service" \
    "$packaging/systemd/twt-status-update.path" "$root/usr/lib/systemd/system/"
  install -m 0644 "$packaging/systemd/sysusers.conf" "$root/usr/lib/sysusers.d/twt-status.conf"
  {
    printf 'Copyright (C) 2026 TWT Cloud\nSource: https://github.com/TWTCloud/twt-status\n\n'
    cat "$packaging/../LICENSE_ADDITIONAL_TERMS"
    printf '\n'
    cat "$packaging/../LICENSE"
  } > "$root/usr/share/doc/$package/copyright"
  cp -R "$notices" "$root/usr/share/doc/$package/third-party"
  install -m 0644 "$packaging/../web/public-status/LICENSE-widget" "$root/usr/share/doc/$package/"
  if [[ "$package" == twt-status ]]; then
    other=twt-status-collector
    summary="monitoring service and status pages"
    install -m 0644 "$packaging/../examples/settings.example.json" "$root/usr/share/doc/$package/"
  else
    other=twt-status
    summary="collector running checks for a remote twt-status server"
    install -m 0755 "$packaging/debian/twt-status-collector-pair" "$root/usr/bin/"
  fi
  # Both packages ship the same program: a machine is a server or a collector.
  cat > "$root/DEBIAN/control" <<CONTROL
Package: $package
Version: $debian_version
Architecture: $arch
Maintainer: $maintainer
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: ca-certificates, systemd
Recommends: twt-status-archive-keyring
Conflicts: $other
Section: net
Priority: optional
Homepage: https://github.com/TWTCloud/twt-status
Description: twt-status $summary
CONTROL
  for script in postinst prerm postrm; do
    sed "s/@PACKAGE@/$package/g" "$packaging/debian/$script" > "$root/DEBIAN/$script"
    chmod 0755 "$root/DEBIAN/$script"
  done
  dpkg-deb --root-owner-group -Zxz --build "$root" "$output/${package}_${debian_version}_$arch.deb"
done

package=twt-status-archive-keyring
root="$work/$package"
version=20261228
install -d "$root/DEBIAN" "$root/usr/share/keyrings" "$root/usr/share/doc/$package"
install -m 0644 "$packaging/../LICENSE" "$root/usr/share/doc/$package/copyright"
for suite in stable test; do
  install -m 0644 "$packaging/keys/$suite/archive-keyring.gpg" \
    "$root/usr/share/keyrings/twt-status-$suite-archive-keyring.gpg"
done
cat > "$root/DEBIAN/control" <<CONTROL
Package: $package
Version: $version
Architecture: all
Maintainer: $maintainer
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Section: misc
Priority: optional
Description: OpenPGP certificates for the TWT Status APT repository
CONTROL
# Both architectures and all builds carrying these certificates must produce identical bytes.
SOURCE_DATE_EPOCH="$(date -u -d "${version:0:4}-${version:4:2}-${version:6:2}" +%s)" \
  dpkg-deb --root-owner-group -Zxz --build "$root" "$output/${package}_${version}_all.deb"
