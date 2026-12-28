#!/usr/bin/env bash
# Runs as root inside a fresh Debian 13 machine started by run.sh.
set -euo pipefail

: "${VERSION:?}"
role=$1
arch="$(dpkg --print-architecture)"
debian_version=${VERSION/-test./\~test.}
server_deb="/debs/twt-status_${debian_version}_$arch.deb"
collector_deb="/debs/twt-status-collector_${debian_version}_$arch.deb"
keyrings=(/debs/twt-status-archive-keyring_*_all.deb)
(("${#keyrings[@]}" == 1))
database=/var/lib/twt-status/status-page.sqlite3
source=/etc/apt/sources.list.d/twt-status.sources
export DEBIAN_FRONTEND=noninteractive
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"
keys="$work/keys"
site=/srv/apt
repo=/source/packaging/apt-repo.sh

step() { printf '\n== %s\n' "$*"; }
fail() { echo "FAILED: $*" >&2; exit 1; }
wait_healthy() {
  for ((attempt = 0; attempt < 60; attempt++)); do
    curl --fail --silent --max-time 2 http://127.0.0.1:8787/healthz >/dev/null && return
    sleep 1
  done
  fail "the service did not become healthy"
}
publish() {
  local suite=$1
  shift
  APT_SIGNING_KEY="$(gpg --homedir "$work/$suite" --batch --armor --export-secret-subkeys)" bash "$repo" "$@"
}
installed() { [[ "$(dpkg-query -W -f='${db:Status-Status}' "$1" 2>/dev/null)" == installed ]]; }

step "Build a repository with two disposable signing subkeys"
dpkg-deb --raw-extract "${keyrings[0]}" keyring
for suite in stable test; do
  mkdir -m 0700 "$work/$suite"
  mkdir -p "$keys/$suite"
  gpg --homedir "$work/$suite" --batch --quiet --pinentry-mode loopback --passphrase '' \
    --quick-generate-key "TWT Status APT fixture ($suite)" ed25519 cert 1d
  primary="$(gpg --homedir "$work/$suite" --with-colons --list-keys | awk -F: '$1 == "fpr" { print $10 }')"
  gpg --homedir "$work/$suite" --batch --quiet --pinentry-mode loopback --passphrase '' \
    --quick-add-key "$primary" ed25519 sign 1d
  gpg --homedir "$work/$suite" --with-colons --list-keys | awk -F: '$1 == "fpr" && ++n == 2 { print $10 }' \
    > "$keys/$suite/signing.fingerprint"
  printf '%s\n' "$primary" > "$keys/$suite/primary.fingerprint"
  gpg --homedir "$work/$suite" --export "$primary" > "$keys/$suite/archive-keyring.gpg"
  certificate="twt-status-$suite-archive-keyring.gpg"
  cmp "/source/packaging/keys/$suite/archive-keyring.gpg" "keyring/usr/share/keyrings/$certificate"
  cp "$keys/$suite/archive-keyring.gpg" "keyring/usr/share/keyrings/$certificate"
  install -D -m 0644 "$keys/$suite/archive-keyring.gpg" "$site/$certificate"
done
fixture="$work/${keyrings[0]##*/}"
dpkg-deb --root-owner-group --build keyring "$fixture"
if APT_SIGNING_KEY="$(gpg --homedir "$work/test" --batch --armor --export-secret-keys)" \
  bash "$repo" add "$work/primary-rejected" "$keys" "$server_deb"; then
  fail "the primary secret key was accepted"
fi
if publish stable add "$work/wrong-key" "$keys" "$server_deb"; then
  fail "the other suite's signing subkey was accepted"
fi
publish test add "$site" "$keys" "$server_deb" "$collector_deb" "$fixture"
[[ ! -e "$site/dists/stable" ]] || fail "Stable was created by the Test publication"

sed -e 's|https://packages.twtstatus.com/apt|file:///srv/apt|' -e "s|'=https'|'=file'|" \
  -e "s/$(cat /source/packaging/keys/stable/primary.fingerprint)/$(cat "$keys/stable/primary.fingerprint")/" \
  -e "s/$(cat /source/packaging/keys/test/primary.fingerprint)/$(cat "$keys/test/primary.fingerprint")/" \
  /source/packaging/install.sh > install.sh

step "Reject a truncated installer, an unsupported OS, and a wrong certificate"
for size in "$(($(wc -c < install.sh) / 2))" "$(($(wc -c < install.sh) - 2))"; do
  if head -c "$size" install.sh | bash -s -- --test; then fail "a truncated installer succeeded"; fi
done
printf 'ID=debian\nVERSION_ID=12\n' > os-release
sed "s|/etc/os-release|$work/os-release|g" install.sh > unsupported.sh
if LANG=C bash unsupported.sh --test > error 2>&1; then fail "Debian 12 was accepted"; fi
grep -Fq 'requires Debian 13 on amd64 or arm64' error || fail "no explanation for the unsupported system"
cp "$keys/stable/archive-keyring.gpg" "$site/twt-status-test-archive-keyring.gpg"
if LANG=C bash install.sh --test > error 2>&1; then fail "a wrong certificate was accepted"; fi
grep -Fq 'fingerprint does not match' error || fail "the wrong certificate was not reported"
[[ ! -e "$source" && ! -e /usr/share/keyrings/twt-status-test-archive-keyring.gpg ]] ||
  fail "a failed verification changed the system"
! installed twt-status || fail "the server was installed by a rejected installer"
cp "$keys/test/archive-keyring.gpg" "$site/twt-status-test-archive-keyring.gpg"

step "An unpublished Stable source fails, then Stable receives the same files"
if LANG=C bash install.sh > error 2>&1; then fail "an unpublished Stable suite was accepted"; fi
grep -Fq 'selected channel has been published' error || fail "the missing suite was not reported"
[[ ! -e "$source" ]] || fail "the script enabled an unpublished source"
python3 - >/dev/null 2>&1 <<'PY' &
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer


class Fixture(SimpleHTTPRequestHandler):
    def do_GET(self):
        if self.path.startswith("/status/"):
            self.send_response(int(self.path.split("/")[2]))
            self.send_header("Content-Length", "0")
            self.end_headers()
        else:
            super().do_GET()


ThreadingHTTPServer(("127.0.0.1", 8799), partial(Fixture, directory="/srv")).serve_forever()
PY
http=$!
url=http://127.0.0.1:8799/apt
for ((attempt = 0; attempt < 50; attempt++)); do
  curl --silent --fail --output /dev/null "$url/dists/test/InRelease" && break
  sleep 0.1
done
bash "$repo" absent http://127.0.0.1:8799/empty
for existing in "$url" http://127.0.0.1:8799/status/{301,403,500,503} http://127.0.0.1:1; do
  if bash "$repo" absent "$existing"; then fail "$existing was taken for a first publication"; fi
done
bash "$repo" fetch "$work/published" "$keys" "$url"
diff -r "$site/dists" published/dists
publish stable promote "$work/published" "$keys" "$VERSION"
diff -r "$site/dists/test" published/dists/test
cp -R published/dists/stable "$site/dists/"
cp -R published/pool/stable "$site/pool/"
for package in "$server_deb" "$collector_deb" "$fixture"; do
  cmp "$package" "$site/pool/stable/$(dpkg-deb --field "$package" Architecture)/${package##*/}"
done
bash "$repo" fetch "$work/verified" "$keys" "$url"
diff -r "$site/dists" verified/dists
# This run has packages for one architecture only, and a web server has no empty directories.
find "$site/pool" -type d -empty -delete
diff -r "$site/pool" verified/pool
for suite in stable test; do
  other=stable
  if [[ "$suite" == stable ]]; then other=test; fi
  if gpgv --keyring "$keys/$other/archive-keyring.gpg" "$site/dists/$suite/InRelease"; then
    fail "$suite accepted the other channel's signature"
  fi
  cp "$site/dists/$suite/InRelease" "$work/signed"
  cp "$site/dists/$other/InRelease" "$site/dists/$suite/InRelease"
  if bash "$repo" fetch "$work/invalid-$suite" "$keys" "$url" > error 2>&1; then
    fail "fetch accepted $suite with the other channel's signature"
  fi
  grep -Fq "Invalid signature for $suite." error || fail "fetch did not reject the signature for $suite"
  cp "$work/signed" "$site/dists/$suite/InRelease"
done
kill "$http"

if [[ "$role" == collector ]]; then
  step "Install and repair the collector on a fresh machine"
  apt-get purge -y gpg
  ! installed gpg || fail "gpg is still installed before bootstrapping"
  bash install.sh --collector
  grep -Fxq 'Suites: stable' "$source"
  grep -Fxq 'Signed-By: /usr/share/keyrings/twt-status-stable-archive-keyring.gpg' "$source"
  installed twt-status-collector
  installed twt-status-archive-keyring
  rm /usr/share/keyrings/twt-status-test-archive-keyring.gpg
  bash install.sh --collector
  cmp "$keys/test/archive-keyring.gpg" /usr/share/keyrings/twt-status-test-archive-keyring.gpg
  if LANG=C bash install.sh > error 2>&1; then fail "the collector was replaced"; fi
  grep -Fq 'other TWT Status role is already installed' error
  installed twt-status-collector
  ! installed twt-status || fail "the server was installed"
  systemctl is-enabled twt-status-collector.service
  ! systemctl is-active --quiet twt-status-collector.service || fail "an unpaired collector runs"
  [[ "$(stat -c '%U %a' /var/lib/twt-status-collector)" == "twt-status 700" ]] ||
    fail "unexpected collector data directory"
  if TWT_STATUS_AGENT_PAIRING_CODE=unused twt-status-collector-pair https://127.0.0.1:1; then
    fail "pairing with an unreachable server succeeded"
  fi
  [[ ! -e /var/lib/twt-status-collector/collector.json ]] || fail "a failed pairing was saved"
  apt-get purge -y twt-status-collector
  [[ -d /var/lib/twt-status-collector ]] || fail "purge deleted the collector data"
  exit
fi

step "Install and repair the server on a fresh machine"
bash install.sh --test
grep -Fxq 'Suites: test' "$source"
grep -Fxq 'Signed-By: /usr/share/keyrings/twt-status-test-archive-keyring.gpg' "$source"
installed twt-status-archive-keyring
cmp "$keys/stable/archive-keyring.gpg" /usr/share/keyrings/twt-status-stable-archive-keyring.gpg
rm /usr/share/keyrings/twt-status-test-archive-keyring.gpg
bash install.sh --test
cmp "$keys/test/archive-keyring.gpg" /usr/share/keyrings/twt-status-test-archive-keyring.gpg
if LANG=C bash install.sh --test --collector > error 2>&1; then fail "the server was replaced"; fi
grep -Fq 'other TWT Status role is already installed' error
installed twt-status
! installed twt-status-collector || fail "the collector was installed"
systemctl is-enabled twt-status.service
wait_healthy
[[ "$(twt-status --version)" == "$VERSION" ]] || fail "unexpected binary version"
grep -q 'GNU AFFERO GENERAL PUBLIC LICENSE' /usr/share/doc/twt-status/copyright || fail "the licence is missing"
# This slim Debian installs no documentation but the copyright files: read the package itself.
dpkg-deb --extract "$server_deb" package
notices="$work/package/usr/share/doc/twt-status/third-party"
grep -q '^tokio ' "$notices/NOTICES.txt" || fail "the third-party notices are missing"
[[ "$(systemctl show -p User --value twt-status.service)" == twt-status ]] || fail "the server does not run as twt-status"
[[ "$(stat -c '%U %a' /var/lib/twt-status)" == "twt-status 700" ]] || fail "unexpected data directory"
if journalctl -u twt-status.service | grep -qi 'icmp.*not permitted'; then
  fail "ping monitors would not work"
fi

step "First-time setup and sign-in in the browser"
python3 /source/packaging/test/browser.py setup

step "Removing and purging the package keeps the data"
apt-get remove -y twt-status
! systemctl is-active --quiet twt-status.service || fail "the service still runs"
[[ -s "$database" && -s /var/lib/twt-status/instance.key ]] || fail "removal deleted data"
apt-get purge -y twt-status
[[ -s "$database" && -s /var/lib/twt-status/instance.key ]] || fail "purge deleted data"

step "A downloaded package works without a repository or keyring"
mv "$source" saved.sources
apt-get purge -y twt-status-archive-keyring
apt-get install -y "$server_deb"
! installed twt-status-archive-keyring || fail "the archive keyring is required for a standalone package"
wait_healthy
python3 /source/packaging/test/browser.py signed-in "$VERSION"
dpkg -i "$fixture"
mv saved.sources "$source"
systemctl restart twt-status.service
wait_healthy

step "Updating from the web interface leaves Stable byte for byte"
# Stable accepts one build per release number, so the next build belongs to the next release.
release=${VERSION%-test.*}
next="${release%.*}.$((${release##*.} + 1))-test.$((${VERSION##*.} + 1))"
next_debian=${next/-test./\~test.}
mkdir image
cp -R /usr/bin/twt-status "$notices" image/
bash /source/packaging/build-deb.sh image/twt-status "$next" "$arch" next
publish test add "$site" "$keys" "next/twt-status_${next_debian}_$arch.deb"
diff -r "$site/dists/stable" verified/dists/stable
python3 /source/packaging/test/browser.py update "$next_debian"
for ((attempt = 0; attempt < 120; attempt++)); do
  report="$(cat /var/lib/twt-status-update/install.json 2>/dev/null || true)"
  [[ "$report" != *'"stage":"failed"'* ]] || fail "the update failed: $report"
  [[ "$report" == *'"stage":"succeeded"'* ]] && break
  sleep 1
done
[[ "$report" == *'"stage":"succeeded"'* ]] || fail "the update did not finish: $report"
[[ "$(dpkg-query -W -f='${Version}' twt-status)" == "$next_debian" ]] || fail "the package was not updated"
[[ -s /var/lib/twt-status/before-update.sqlite3 ]] || fail "no backup was taken before the update"
wait_healthy
python3 /source/packaging/test/browser.py updated

step "Changing channels changes the key"
publish stable promote "$site" "$keys" "$next"
cmp "$site"/pool/{test,stable}/"$arch/twt-status_${next_debian}_$arch.deb"
sed -i -e 's/^Suites: test$/Suites: stable/' -e 's/twt-status-test-archive-keyring/twt-status-stable-archive-keyring/' "$source"
systemctl restart twt-status.service
wait_healthy
python3 /source/packaging/test/browser.py signed-in "${VERSION%-test.*}"

step "Replacing the package directly preserves the data"
apt-get install -y "$collector_deb"
! installed twt-status || fail "both packages are installed"
[[ -s "$database" ]] || fail "switching packages deleted the server data"
echo "The Debian packages passed."
