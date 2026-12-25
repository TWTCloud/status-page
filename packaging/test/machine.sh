#!/usr/bin/env bash
# Runs as root inside the test machine started by run.sh.
set -euo pipefail

: "${VERSION:?}"
arch="$(dpkg --print-architecture)"
debian_version=${VERSION/-test./\~test.}
server_deb="/debs/status-page_${debian_version}_$arch.deb"
collector_deb="/debs/status-page-collector_${debian_version}_$arch.deb"
database=/var/lib/status-page/status-page.sqlite3
export DEBIAN_FRONTEND=noninteractive
# The distribution indexes give apt the dependencies of the packages.
apt-get update -qq

step() { printf '\n== %s\n' "$*"; }
fail() { echo "FAILED: $*" >&2; exit 1; }
wait_healthy() {
  for ((attempt = 0; attempt < 60; attempt++)); do
    curl --fail --silent --max-time 2 http://127.0.0.1:8787/healthz >/dev/null && return
    sleep 1
  done
  fail "the service did not become healthy"
}

step "Install the server package"
apt-get install -y "$server_deb"
systemctl is-enabled status-page.service
wait_healthy
[[ "$(status-page --version)" == "$VERSION" ]] || fail "unexpected binary version"
[[ "$(systemctl show -p User --value status-page.service)" == status-page ]] || fail "the server does not run as status-page"
[[ "$(stat -c '%U %a' /var/lib/status-page)" == "status-page 700" ]] || fail "unexpected data directory"
if journalctl -u status-page.service | grep -qi 'icmp.*not permitted'; then
  fail "ping monitors would not work"
fi

step "First-time setup and sign-in in the browser"
python3 /source/packaging/test/browser.py setup

step "Removing and purging the package keeps the data"
apt-get remove -y status-page
! systemctl is-active --quiet status-page.service || fail "the service still runs"
[[ -s "$database" && -s /var/lib/status-page/instance.key ]] || fail "removal deleted data"
apt-get purge -y status-page
[[ -s "$database" && -s /var/lib/status-page/instance.key ]] || fail "purge deleted data"

step "Reinstalling resumes the same instance"
apt-get install -y "$server_deb"
wait_healthy
python3 /source/packaging/test/browser.py signed-in "$VERSION"

step "Updating from the web interface"
# A repository and a signing key that only exist on this disposable machine.
next="${VERSION%.*}.$((${VERSION##*.} + 1))"
next_debian=${next/-test./\~test.}
export GNUPGHOME=/root/fixture-gnupg
install -d -m 0700 "$GNUPGHOME"
gpg --batch --quiet --passphrase '' --quick-generate-key 'Package test <packages@example.invalid>' ed25519 sign 1d
key="$(gpg --with-colons --list-keys | awk -F: '$1 == "fpr" && !found { print $10; found = 1 }')"
install -d -m 0755 /etc/apt/keyrings
gpg --export "$key" > /etc/apt/keyrings/status-page.gpg
bash /source/packaging/build-deb.sh /usr/bin/status-page "$next" "$arch" /tmp/next
APT_SIGNING_KEY_ID="$key" bash /source/packaging/apt-repo.sh add /srv/apt test \
  "/tmp/next/status-page_${next_debian}_$arch.deb"
cat > /etc/apt/sources.list.d/status-page.sources <<'SOURCE'
Types: deb
URIs: file:/srv/apt
Suites: test
Components: main
Signed-By: /etc/apt/keyrings/status-page.gpg
SOURCE
# The channel is read when the service starts.
systemctl restart status-page.service
wait_healthy
python3 /source/packaging/test/browser.py update "$next_debian"
for ((attempt = 0; attempt < 120; attempt++)); do
  report="$(cat /var/lib/status-page-update/install.json 2>/dev/null || true)"
  [[ "$report" != *'"stage":"failed"'* ]] || fail "the update failed: $report"
  [[ "$report" == *'"stage":"succeeded"'* ]] && break
  sleep 1
done
[[ "$report" == *'"stage":"succeeded"'* ]] || fail "the update did not finish: $report"
[[ "$(dpkg-query -W -f='${Version}' status-page)" == "$next_debian" ]] || fail "the package was not updated"
[[ -s /var/lib/status-page/before-update.sqlite3 ]] || fail "no backup was taken before the update"
wait_healthy
python3 /source/packaging/test/browser.py updated

step "Promotion serves Stable the same package"
APT_SIGNING_KEY_ID="$key" bash /source/packaging/apt-repo.sh promote /srv/apt "$next"
cmp /srv/apt/pool/{test,stable}/"$arch/status-page_${next_debian}_$arch.deb" || fail "promotion changed the package"
sed -i 's/^Suites: test$/Suites: stable/' /etc/apt/sources.list.d/status-page.sources
systemctl restart status-page.service
wait_healthy
python3 /source/packaging/test/browser.py signed-in "${VERSION%-test.*}"

step "A later publication starts from what is published"
bash /source/packaging/apt-repo.sh fetch /tmp/published file:///srv/apt /etc/apt/keyrings/status-page.gpg
pool() { (cd "$1" && find pool -type f -exec sha256sum {} + | sort); }
[[ "$(pool /tmp/published)" == "$(pool /srv/apt)" ]] || fail "the fetched repository differs"

step "Only a 404 opens a first publication"
python3 - >/dev/null 2>&1 <<'PY' &
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Status(BaseHTTPRequestHandler):
    """Answers with the status named by the first segment of the path."""

    def do_GET(self):
        self.send_response(int(self.path.split("/")[1]))
        self.send_header("Content-Length", "0")
        self.end_headers()


ThreadingHTTPServer(("127.0.0.1", 8799), Status).serve_forever()
PY
server=$!
for ((attempt = 0; attempt < 50; attempt++)); do
  curl --silent --output /dev/null http://127.0.0.1:8799/404 && break
  sleep 0.1
done
bash /source/packaging/apt-repo.sh absent http://127.0.0.1:8799/404 || fail "a 404 was refused"
# Nothing listens on port 1: a network error.
for url in http://127.0.0.1:8799/{200,301,403,500,503} http://127.0.0.1:1; do
  ! bash /source/packaging/apt-repo.sh absent "$url" || fail "$url was taken for an absence"
done
kill "$server"

step "The collector package replaces the server package and waits for its pairing"
apt-get install -y "$collector_deb"
[[ "$(dpkg-query -W -f='${db:Status-Status}' status-page 2>/dev/null)" != installed ]] ||
  fail "both packages are installed"
[[ -s "$database" ]] || fail "switching packages deleted the server data"
systemctl is-enabled status-page-collector.service
! systemctl is-active --quiet status-page-collector.service || fail "an unpaired collector runs"
[[ "$(stat -c '%U %a' /var/lib/status-page-collector)" == "status-page 700" ]] ||
  fail "unexpected collector data directory"
if STATUS_PAGE_AGENT_PAIRING_CODE=unused status-page-collector-pair https://127.0.0.1:1; then
  fail "pairing with an unreachable server succeeded"
fi
[[ ! -e /var/lib/status-page-collector/collector.json ]] || fail "a failed pairing was saved"
apt-get purge -y status-page-collector
[[ -d /var/lib/status-page-collector ]] || fail "purge deleted the collector data"

echo "The Debian packages passed."
