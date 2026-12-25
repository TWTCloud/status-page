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
