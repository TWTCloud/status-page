#!/usr/bin/env bash
twt_status_install() (
  set -euo pipefail

  local usage unsupported root_required conflict change_channel invalid_key unavailable setup pairing
  case "${LC_ALL:-${LC_MESSAGES:-${LANG:-}}}" in
    fr*)
      usage="Options acceptées : --collector, --test."
      unsupported="Cette installation nécessite Debian 13 sur amd64 ou arm64."
      root_required="Exécutez ce script avec sudo bash."
      conflict="L’autre rôle TWT Status est déjà installé. Conservez-le ou retirez son paquet avant de changer de rôle."
      change_channel="Pour changer de canal, modifiez Suites et Signed-By dans la source APT."
      invalid_key="L’empreinte du certificat APT ne correspond pas au canal choisi."
      unavailable="Impossible de charger le dépôt APT. Vérifiez que le canal demandé est publié."
      setup="Pour le premier démarrage, ouvrez https://$(hostname):8788/ et lisez le code avec"
      pairing="Sur le serveur, ouvrez la page d’appairage du collecteur. Sur cette machine, lancez"
      ;;
    *)
      usage="Supported options: --collector, --test."
      unsupported="This installer requires Debian 13 on amd64 or arm64."
      root_required="Run this script with sudo bash."
      conflict="The other TWT Status role is already installed. Keep it or remove its package before changing roles."
      change_channel="To switch channels, edit Suites and Signed-By in the APT source."
      invalid_key="The APT certificate fingerprint does not match the selected channel."
      unavailable="Could not load the APT repository. Check that the selected channel has been published."
      setup="For first-time setup, open https://$(hostname):8788/ and read the startup code with"
      pairing="Open the collector pairing page on the server. On this machine, run"
      ;;
  esac

  local suite=stable package=twt-status other=twt-status-collector arg
  for arg in "$@"; do
    case "$arg" in
      --collector) package=twt-status-collector; other=twt-status ;;
      --test) suite=test ;;
      *) printf '%s\n' "$usage" >&2; exit 2 ;;
    esac
  done
  local ID= VERSION_ID= arch
  # shellcheck source=/dev/null
  if [[ -r /etc/os-release ]]; then . /etc/os-release; fi
  arch="$(dpkg --print-architecture 2>/dev/null || true)"
  if [[ "$ID" != debian || "$VERSION_ID" != 13 || ( "$arch" != amd64 && "$arch" != arm64 ) ]]; then
    printf '%s\n' "$unsupported" >&2
    exit 1
  fi
  if ((EUID != 0)); then printf '%s\n' "$root_required" >&2; exit 1; fi
  case "$(dpkg-query -W -f='${db:Status-Status}' "$other" 2>/dev/null || true)" in
    ''|not-installed|config-files) ;;
    *) printf '%s\n' "$conflict" >&2; exit 1 ;;
  esac

  local url=https://packages.twtstatus.com/apt source=/etc/apt/sources.list.d/twt-status.sources
  local keyring="twt-status-$suite-archive-keyring.gpg" expected installed_suite work fingerprints
  case "$suite" in
    stable) expected=FC88512E24A028C99380E2B25C4071EA57415442 ;;
    test) expected=0FDE78A6DA9ED7AB85B9922CE12EA90DF3D3EB0B ;;
  esac
  if [[ -f "$source" ]]; then
    installed_suite="$(awk 'tolower($1) == "suites:" { print $2 }' "$source")"
    if [[ ( "$installed_suite" == stable || "$installed_suite" == test ) && "$installed_suite" != "$suite" ]]; then
      printf '%s\n' "$change_channel" >&2
      exit 1
    fi
  fi

  work="$(mktemp -d)"
  trap 'rm -rf "$work"' EXIT
  local -a apt=(apt-get -o "Dir::Etc::sourcelist=$work/install.sources" -o Dir::Etc::sourceparts=-
    -o APT::Update::Error-Mode=any -o APT::Get::List-Cleanup=false
    -o Acquire::http::AllowRedirect=false -o Acquire::https::AllowRedirect=false)
  cat > "$work/install.sources" <<'DEBIAN'
Types: deb
URIs: https://deb.debian.org/debian
Suites: trixie trixie-updates
Components: main
Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg

Types: deb
URIs: https://deb.debian.org/debian-security
Suites: trixie-security
Components: main
Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg
DEBIAN
  if ! command -v gpg >/dev/null; then
    "${apt[@]}" update
    "${apt[@]}" install --assume-yes --no-remove --no-install-recommends gpg
  fi
  if ! curl -q --proto '=https' --fail --silent --show-error --max-time 60 \
    --output "$work/$keyring" "$url/$keyring"; then
    printf '%s\n' "$unavailable" >&2
    exit 1
  fi
  install -d -m 0700 "$work/gnupg"
  if ! fingerprints="$(gpg --no-options --homedir "$work/gnupg" --batch --with-colons --show-keys "$work/$keyring" |
    awk -F: '$1 == "pub" || $1 == "sub" { primary = ($1 == "pub") } $1 == "fpr" && primary { print $10 }')" ||
    [[ "$fingerprints" != "$expected" ]]; then
    printf '%s\n' "$invalid_key" >&2
    exit 1
  fi
  install -m 0644 "$work/$keyring" "/usr/share/keyrings/$keyring"
  cat > "$work/twt-status.sources" <<SOURCE
Types: deb
URIs: $url
Suites: $suite
Components: main
Signed-By: /usr/share/keyrings/$keyring
SOURCE
  printf '\n' >> "$work/install.sources"
  cat "$work/twt-status.sources" >> "$work/install.sources"
  if ! "${apt[@]}" update; then
    printf '%s\n' "$unavailable" >&2
    exit 1
  fi
  install -m 0644 "$work/twt-status.sources" "$source"
  "${apt[@]}" install --assume-yes --no-remove --reinstall "$package" twt-status-archive-keyring
  if [[ "$package" == twt-status ]]; then
    printf '\n%s\n  sudo cat /var/lib/twt-status/setup.code\n' "$setup"
  else
    printf '\n%s\n  sudo twt-status-collector-pair https://status.example.com\n' "$pairing"
  fi
)
{ twt_status_install "$@"; }
