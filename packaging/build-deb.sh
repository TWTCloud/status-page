#!/usr/bin/env bash
# Package an already built binary, the one of the image, for Debian 13. Nothing is compiled.
# Usage: build-deb.sh BINARY VERSION ARCH OUTPUT_DIR
#   VERSION is what the binary reports, for example 1.4.0-test.42.
set -euo pipefail

[[ $# == 4 ]] || { sed -n '2,4p' "$0" >&2; exit 2; }
binary=$1 version=$2 arch=$3 output=$4
[[ -f "$binary" ]] || { echo "No binary at $binary" >&2; exit 1; }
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

for package in status-page status-page-collector; do
  root="$work/$package"
  install -d "$root/DEBIAN" "$root/usr/bin" "$root/usr/lib/status-page" \
    "$root/usr/lib/systemd/system" "$root/usr/lib/sysusers.d" "$root/usr/share/doc/$package"
  install -m 0755 "$binary" "$root/usr/bin/status-page"
  printf '%s\n' "$package" > "$root/usr/lib/status-page/apt-package"
  install -m 0644 "$packaging/systemd/$package.service" "$packaging/systemd/status-page-update.service" \
    "$packaging/systemd/status-page-update.path" "$root/usr/lib/systemd/system/"
  install -m 0644 "$packaging/systemd/sysusers.conf" "$root/usr/lib/sysusers.d/status-page.conf"
  cat "$packaging/../LICENSE-MIT" "$packaging/../LICENSE-APACHE" > "$root/usr/share/doc/$package/copyright"
  if [[ "$package" == status-page ]]; then
    other=status-page-collector
    summary="monitoring service and status pages"
    install -m 0644 "$packaging/../examples/settings.example.json" "$root/usr/share/doc/$package/"
  else
    other=status-page
    summary="collector running checks for a remote status-page server"
    install -m 0755 "$packaging/debian/status-page-collector-pair" "$root/usr/bin/"
  fi
  # Both packages ship the same program: a machine is a server or a collector.
  cat > "$root/DEBIAN/control" <<CONTROL
Package: $package
Version: $debian_version
Architecture: $arch
Maintainer: $maintainer
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: ca-certificates, systemd
Conflicts: $other
Section: net
Priority: optional
Homepage: https://github.com/TWTCloud/status-page
Description: status-page $summary
CONTROL
  for script in postinst prerm postrm; do
    sed "s/@PACKAGE@/$package/g" "$packaging/debian/$script" > "$root/DEBIAN/$script"
    chmod 0755 "$root/DEBIAN/$script"
  done
  dpkg-deb --root-owner-group -Zxz --build "$root" "$output/${package}_${debian_version}_$arch.deb"
done
