# TWT Status

**[twtstatus.com](https://twtstatus.com)**: overview, live demo and
installation, in five languages.

TWT Status is a self-hosted monitoring service and status page, written in
Rust and shipped as one container image and as Debian packages.

- **Monitoring:** HTTP, keyword, JSONPath, DNS, TCP, ICMP, WebSocket, push and
  group monitors, with certificate expiry checks. Check results and uptime
  statistics are stored in SQLite.
- **Notifications:** webhook, Discord, ntfy, Telegram, Slack, Microsoft Teams,
  Gotify, Pushover, Matrix, Google Chat, Mattermost and email.
- **Administration:** accounts with two-factor authentication, organisations,
  roles, API tokens, maintenance windows and an audit log, in English and
  French, with a versioned HTTP API described by OpenAPI.
- **Status pages:** public pages, components, incidents and maintenance
  announcements, served as a static page and cacheable public JSON, with
  badges, an embeddable widget and RSS and Atom feeds.
- **Collectors:** monitors can run from private or shared collectors, agents
  that use the same image and connect outbound over HTTPS.
- **Operations:** import from an Uptime Kuma export, scheduled backups to
  S3-compatible storage and a frozen copy of public pages for outages.

The repository, the packages, the image and the program are named `twt-status`.

## Start with Docker

The image is available for Linux amd64 and arm64
on Docker Hub (`twtcloud/twt-status`) and GHCR (`ghcr.io/twtcloud/twt-status`).
No build step is needed on the host. Choose a tag:

| Tag | Follows |
| --- | --- |
| `stable`, `latest`, `1` | Stable channel, for normal use (`1` stays on 1.x) |
| `1.5.0` | a specific Stable release |
| `main`, `test` | Test channel, published from `main` |
| `1.6.0-test.N`, `sha-<commit>` | a specific Test build |

Releases up to `1.3.0` are only available under the former image name,
`status-page`.

Use the `stable` image and an empty volume for the browser setup.

```bash
image=ghcr.io/twtcloud/twt-status:stable
docker run -d --pull always --name twt-status --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --sysctl 'net.ipv4.ping_group_range=65532 65532' \
  --publish 8787:8788 \
  --mount type=volume,source=twt-status-data,target=/var/lib/twt-status \
  "$image"
```

Run `docker logs twt-status` and find the line starting with `Startup code:`.
Open `https://192.0.2.10:8787/` using the Docker host's actual IP
address or DNS name. To publish only on the Docker host, use
`--publish 127.0.0.1:8787:8788` and open
[https://127.0.0.1:8787/](https://127.0.0.1:8787/). Compare the
browser's certificate fingerprint with the SHA-256 fingerprint in the
`setup_certificate` event before accepting the exception. Enter the code and
choose **Server** to create the account and organisation. The address you
opened becomes the default administration address. Choose
**Collector for an existing server** to enter its public HTTPS address and a
pairing code from that server. The volume preserves the chosen role. Once paired,
the collector's local page shows the server, last contact and assigned monitor
count. Docker checks `/healthz` on the container's internal HTTP port `8787`.

The setup guides show how to verify the certificate from another machine and
how to start behind a reverse proxy or Cloudflare Tunnel.
[English setup guide](docs/operations/onboarding.en.md) · [Guide de démarrage en français](docs/operations/onboarding.fr.md)

## Start with Compose

From the repository checkout, start the service defined in
[examples/compose.yaml](examples/compose.yaml).

```bash
docker compose -f examples/compose.yaml up -d --wait --pull always
docker compose -f examples/compose.yaml logs twt-status
```

Compose defaults to `ghcr.io/twtcloud/twt-status:stable` and publishes HTTPS on
`127.0.0.1:8787`. Set `TWT_STATUS_IMAGE` to choose another registry or tag. An
installation that follows Test keeps `ghcr.io/twtcloud/twt-status:main` there:
Stable cannot open a database upgraded by a newer Test build.
Deployments that use a mounted settings file or an earlier release use the
HTTP mapping `127.0.0.1:8787:8787` under their existing TLS proxy.

### Updates

Open **Platform → Updates** as a platform administrator to see the running
version, the latest version for its channel, and the changes in that version.
Numbered Test builds are published from `main`. Stable reuses
all the layers of a published Test image and adds its channel and release
version to the image configuration. Each installation follows its image's
channel. To switch, recreate the container with `:test` or `:stable`, keeping
its configuration and data volume. `:main` installations continue to follow Test.

The server checks the public channel feed at startup and once a day. It sends
no account, token or instance ID. Use **Check now** for a manual check, disable
checks on the page, or set `TWT_STATUS_UPDATE_CHECK=0` to disable them at
startup. The page supplies a command to run on the Docker host. For a container
named differently from the Docker quickstart or Compose example, set
`TWT_STATUS_CONTAINER_NAME` to its actual name.

To enable **Update** in the browser, set `TWT_STATUS_DOCKER_UPDATES=1`, bind
`/var/run/docker.sock` into the container read-write, and add the socket's
numeric group ID to the container's supplemental groups. **The container then
controls Docker and therefore the entire host.** Grant this access only to a
trusted installation. The updater backs up SQLite, recreates the container with
its Docker configuration and rolls back both the container and the database if
`/healthz` fails. The page lists collectors that report a different build.

A collector installed with the same access to Docker can be updated from that
page: the pairing screen offers the command, and it is off by default. The order
carries a version number only; the collector downloads the official image of
that version itself and restores its previous container if the new one stops.
**Whoever takes control of such a collector controls its whole machine.**
[English Docker update instructions](docs/operations/onboarding.en.md#docker-updates) ·
[Mises à jour Docker en français](docs/operations/onboarding.fr.md#mises-à-jour-docker) ·
[Docker Engine security](https://docs.docker.com/engine/security/#docker-daemon-attack-surface)

Releases up to 1.3.0 were named `status-page`:
[Upgrade from 1.3.0](docs/operations/upgrade-from-1.3.en.md)
([en français](docs/operations/upgrade-from-1.3.fr.md)).

## Install on Debian 13

The `twt-status` and `twt-status-collector` packages run as systemd services.
The Debian 13 guides show how to install from the signed APT repository,
choose a channel and finish server setup or collector pairing. The repository
opens with version 1.6.0. Until then, use Docker.
[English guide](docs/operations/debian.en.md) · [Guide en français](docs/operations/debian.fr.md)

## Settings and storage

The container runs as UID and GID `65532`. Its read-only root filesystem uses
`/var/lib/twt-status` for writable data. A fresh named volume inherits the
correct ownership and mode `0700`. Preserve the volume across upgrades. It
contains `status-page.sqlite3` and the `instance.key` that the server generates
on first startup to encrypt configuration secrets. Back up the database and
retain the instance key to restore the web settings and their secrets.

Use **Platform → Settings** in the administration menu for changes to the
address, proxies, mail, Telegram API and OIDC. A value supplied by a mounted
`settings.json` takes priority and shows its source in the interface. Set
`listen`, `data_dir` and `secret_key_file` in the file when customising the
server's startup and storage.

For a reverse proxy, forward to the container's HTTP port `8787` and terminate
TLS at the proxy. Preserve the browser's `Host` and set `X-Forwarded-Proto` to
`https` on HTTPS requests. The HTTP port can be published to host loopback, for
example with `--publish 127.0.0.1:8786:8787`. Open its address in a browser to
configure a fresh instance. During **Review**, you can confirm or edit the
proposed trusted proxy address or leave it unset. After setup, use
**Platform → Settings** to change the public HTTPS address or trusted proxies.
When starting from a file, copy [settings.example.json](examples/settings.example.json), set
`public_url` to the external URL, and mount it at
`/etc/twt-status/settings.json` in read-only mode. This keeps the existing
HTTP entry point and skips the assistant. Keep `listen` at `0.0.0.0:8787`
when publishing that port from the container.

Behind a reverse proxy, a tunnel or a CDN, also set `trusted_proxies` to the
address ranges of the proxies that connect to the server. Use
`["127.0.0.1/32"]` when the proxy and the server binary run on the same host.
In a container, a proxy on the Docker host usually connects from the gateway
address of the container's network, which `docker network inspect` shows.
To configure the ranges at launch, set `TWT_STATUS_TRUSTED_PROXIES` to a
comma-separated list of CIDRs such as `192.0.2.20/32,192.0.2.21/32`. The
variable applies during setup and appears as the source of the read-only
value in **Platform → Settings**.

For a connection from a listed proxy, the server takes the client address from
the rightmost `X-Forwarded-For` entry that is not itself a listed proxy, so the
proxy must append the address it received the request from. Any other connection
is identified by its own address. That address keys these limits:

- 180 public status requests per minute.
- 30 new sign-in sessions per 15 minutes. Opening a sign-in page without a
  valid sign-in cookie starts one.
- 30 submitted sign-in, recovery, invitation and account security forms per
  15 minutes.

With the default empty list, all visitors behind the proxy share its address
and these limits. Requests over a limit are answered with `429`.

The ping group range in the examples lets the container group open datagram
ICMP sockets on Linux while all capabilities remain dropped.

## Administration

On a new instance, the browser assistant creates the first administrator.
For a self-hosted deployment using a settings file, `create-admin` uses the
same settings, data directory and user as the server.

```bash
twt-status create-admin --email admin@example.com --password-file ./admin-password --settings ./settings.json
```

The password file must be private and owned by the service user. The password
must have at least 12 characters, which also applies to passwords set through
an invitation or a password reset. Sign in at the address of the server
and open the default organisation. Sensitive actions, such as creating a token or deleting
an organisation, ask for the account's password again; see
[Sensitive actions](#sensitive-actions).

For local password recovery on a self-hosted instance, run the command as the
service user with the running server's settings and data directory. Supply the
email of an active platform administrator who already has a local password.

```bash
twt-status reset-admin-password --email admin@example.com --password-file ./new-password --settings ./settings.json
```

In Docker, run `/usr/local/bin/twt-status` via `docker exec` in the server
container and give it the path to the password file inside the container.
Use a private regular file owned by the service user, with mode `0600`,
and remove it after the reset. The command replaces the local password,
revokes the account's existing sessions and invalidates pending password
recovery and sign-in codes. Platform and organisation roles, enrolled TOTP and
recovery codes are preserved. The administrator signs in with the new password
and their existing second factor if enrolled.

Configure and test SMTP from **Platform settings**, and add a Telegram
notification channel from the organisation's notification settings. For
file-based deployments, set `smtp` with `host`, `from`, and, for an authenticated
relay, `username` and `password_file`. The default is required STARTTLS on
port 587. Use `tls: "implicit"` for implicit TLS on port 465. Set `telegram_api`
to the instance's Bot API base URL. This is the only place to choose a server
other than `https://api.telegram.org`. Settings files default to `mode: "self-hosted"`.

### Console and previous administration

The home page, the first start and the links in account emails open the console,
at `/console/`. It needs JavaScript. The previous administration stays at `/app`,
with the same accounts and sessions, and each links to the other. Open sign-up
still uses its screens. On a collector, `/console/` shows what `/collector`
shows.

To keep only the previous administration, start the server with
`TWT_STATUS_CONSOLE=0`: `/` then leads to `/app`, the first start to `/setup`,
and nothing answers at `/console/`. The [plan](docs/plans/2026-12-24-admin-console.md)
of the console lists what each area covers.

### Monitor addresses and check results

In the monitor form, enter `example.com` to use HTTPS for HTTP, keyword and
JSONPath checks, or WSS for a WebSocket check. An explicit `http://` or
`ws://` is kept for the corresponding monitor type. The monitor detail and
edit form show the saved address. Use an explicit scheme with a single-label
host and a port, such as `https://intranet:8443`.

On the monitor detail, the measurement table shows each period once the
monitor is old enough for it. For monitors younger than 24 hours,
**Since creation** shows the number of recorded checks. Older monitors
with an unknown creation date show **Available measurements** until their
recorded checks establish a full period. The interval view lists
intervals with recorded checks, newest first, up to 50 per page.

### Several organisations on one instance

A platform administrator can limit the monitors, pages, private collectors and
shortest interval of an organisation, its emails a day and the addresses its
monitors may contact, suspend it, and open sign-up. By default there is no
limit and sign-up is closed. Read
[quotas, allowed targets and open sign-up](docs/operations/hosted-mode.md)
before opening sign-up to the Internet.

### Sign-in through an identity provider

People can also sign in through an OpenID Connect provider, GitHub, a trusted
reverse proxy or Cloudflare Access. [one-auth](https://github.com/TWTCloud/one-auth)
does the protocol work and supplies the setting names. Configure an OIDC
provider from **Platform settings**. Existing deployments can use the `auth`
block of the settings file or `AUTH_*` environment variables. `check-settings`
and the server reject simultaneous configuration through both external
sources. Providers apply to the whole instance, in hosted mode too.

Register `<public_url origin>/app/sign-in/oidc/<name>/callback` as the
redirect URI, such as `https://status.example.com/app/sign-in/oidc/keycloak/callback`.
Give each provider a confidential client with the authorization code flow and
PKCE S256. A client secret is better kept in a file named by
`client_secret_file` (`AUTH_OIDC_<NAME>_CLIENT_SECRET_FILE`). Requests to
providers trust the public certificate authorities only: a provider behind a
private CA cannot be reached yet.

Who may sign in:

- A provider identity opens a session only for the account it is linked to.
  There is no automatic linking by email address, and an unknown person is
  refused.
- An invitation can be accepted through a provider: the provider must report
  the invited address as verified. This creates the account, without a
  password, and links it.
- An existing account links a provider from its account page, with its
  password and second factor. An account that has no second factor and does
  not sign in with a password may confirm at its provider instead, within 5
  minutes. A session alone never adds a way to sign in. A linked provider can be unlinked there, unless it is
  the only way left to sign in.
- Password sign-in stays on by default. With `local.enabled: false`
  (`AUTH_LOCAL_ENABLED=false`), passwords and emailed codes keep working only
  for platform administrators, such as the one `create-admin` makes, as a
  break-glass account. `create-admin` itself never depends on these settings.

A linked OpenID Connect provider can confirm a sensitive action: the server
asks it for a fresh sign-in (`prompt=login`, `max_age=60`) and accepts the
answer only for the same person with a recent `auth_time`. A provider that
cannot prove one, such as GitHub, a trusted proxy or Cloudflare Access, cannot
confirm: the account then needs a password, set from “Forgot password” on the
sign-in page. Signing out closes the status page session only, not the
provider's. Roles stay managed in organisations: provider groups are not read.

### Sensitive actions

Adding a collector, creating a token, changing rights or deleting an
organisation asks for a confirmation that stays valid for 5 minutes. A platform
administrator chooses what it takes under **Platform → Settings**, for every
account: nothing, the password (default), the verification code, or both. With
nothing, any open session can do those actions. Asking for a code makes every
account turn on two-factor authentication. Signing in, changing or disabling
one's own two-factor authentication and linking a provider keep asking for
every factor the account has, whatever this setting says.

A provider sign-in does not ask for the account's own second factor: require
one at the provider. Removing someone at the provider or the proxy stops their
next sign-in only. A session already open stays valid for up to 12 hours of
inactivity and 7 days in all: also remove the person from its organisations.

Keycloak, in a settings file:

```json
"auth": {
  "oidc": {
    "providers": [{
      "name": "keycloak",
      "issuer": "https://sso.example.com/realms/main",
      "client_id": "twt-status",
      "client_secret_file": "/run/secrets/keycloak-client-secret",
      "label": "Keycloak"
    }]
  }
}
```

The same with environment variables:

```bash
AUTH_OIDC_PROVIDERS=keycloak
AUTH_OIDC_KEYCLOAK_ISSUER=https://sso.example.com/realms/main
AUTH_OIDC_KEYCLOAK_CLIENT_ID=twt-status
AUTH_OIDC_KEYCLOAK_CLIENT_SECRET_FILE=/run/secrets/keycloak-client-secret
AUTH_OIDC_KEYCLOAK_LABEL=Keycloak
```

Authentik, whose provider needs an RSA or EC signing key, and a mapping that
sends `email_verified` only for addresses it really verified (since 2025.10,
its default mapping sends `false`, which stops every invitation):

```bash
AUTH_OIDC_PROVIDERS=authentik
AUTH_OIDC_AUTHENTIK_ISSUER=https://auth.example.com/application/o/twt-status/
AUTH_OIDC_AUTHENTIK_CLIENT_ID=twt-status
AUTH_OIDC_AUTHENTIK_CLIENT_SECRET_FILE=/run/secrets/authentik-client-secret
AUTH_OIDC_AUTHENTIK_LABEL=Authentik
```

Authelia, with a client that requires PKCE S256 and uses
`client_secret_basic`; Authelia reports every address as verified, so an
invitation relies on the address entered when inviting:

```bash
AUTH_OIDC_PROVIDERS=authelia
AUTH_OIDC_AUTHELIA_ISSUER=https://auth.example.com
AUTH_OIDC_AUTHELIA_CLIENT_ID=twt-status
AUTH_OIDC_AUTHELIA_CLIENT_SECRET_FILE=/run/secrets/authelia-client-secret
AUTH_OIDC_AUTHELIA_LABEL=Authelia
```

Cloudflare Access in front of the administration, which verifies the
`Cf-Access-Jwt-Assertion` token of each request against the team's keys. Keep
the origin reachable only through Cloudflare, with a tunnel for instance:

```bash
AUTH_PROXY_CLOUDFLARE_ACCESS_TEAM_DOMAIN=https://example.cloudflareaccess.com
AUTH_PROXY_CLOUDFLARE_ACCESS_AUDIENCE=<Application Audience (AUD) Tag>
# Only when every login method of the Access application proves the address:
AUTH_PROXY_ASSUME_EMAIL_VERIFIED=true
```

Another reverse proxy that authenticates people sets their name in a header:
list the proxy's addresses in `AUTH_PROXY_TRUSTED_NETWORKS` and name the header
in `AUTH_PROXY_USER_HEADER` (and optionally `AUTH_PROXY_EMAIL_HEADER`). The
header is read only from those addresses, and a duplicated header is refused.
The proxy must set or remove these headers on every request it forwards, paths
it does not protect included: a header sent by the client and passed on as it
is would sign anyone in.
Behind a proxy, the sign-in page shows a "Continue with my proxy identity"
button rather than signing in on its own, so that signing out stays effective.

Only Keycloak is tested by CI, against a real server. one-auth's
[provider guides](https://github.com/TWTCloud/one-auth/blob/main/docs/providers.md)
cover these providers and others (Google, Microsoft Entra ID, GitLab, GitHub)
in more detail; a first sign-in in a test environment confirms the settings.

## Status pages

Pages, components and incidents are managed through the HTTP API. Create an
API token with the `write` scope in the organisation's **Access** screen and
keep it in a private file. The OpenAPI document at `/api/v1/openapi.json`
lists every operation.

```bash
base=https://status.example.com
auth="Authorization: Bearer $(cat ./api-token)"
page=$(curl -fsS -H "$auth" -H 'Content-Type: application/json' \
  -d '{"slug":"example","title":"Example services","visibility":"public"}' \
  "$base/api/v1/pages" | jq .id)
curl -fsS -H "$auth" -H 'Content-Type: application/json' \
  -d '{"monitor_id":1,"name":"Website","published":true}' \
  "$base/api/v1/pages/$page/components"
curl -fsS -H "$auth" -X POST "$base/api/v1/pages/$page/publish"
```

Each component follows one monitor. Groups, ordering, operator overrides,
incidents (`/api/v1/incidents`) and their updates use the same token. An
`"visibility":"unlisted"` page is reachable by its URL and asks search engines
not to index it.

When a monitor confirms an outage, the page can publish a message without
waiting for a person. `PUT /api/v1/pages/{page}/automation`, or the page's
settings in the console, chooses for the page, and for any component that
differs from it: `manual` prepares a draft, `delayed` publishes it after
`delay_seconds` unless somebody acts first, `immediate` publishes it at once.
Slowdowns have their own rule, which can also be `off`. Any action of a person
on the incident stops its automatic messages. Pages created through the API
start with drafts only.

Visitors can follow a page by email once its owner allows it, in the page's
settings or with `PUT /api/v1/pages/{page}/subscriptions`. The instance needs a
mail relay. A visitor confirms the address, follows the page or some of its
components, and receives one message when an incident starts and one when it
ends, or every message. Each one has a one-click unsubscribe. Addresses are
encrypted at rest, and people who manage the page can list, export and delete
them. In hosted mode, `max_emails_per_day` counts these messages apart from the
alerts of the team, so that a large page cannot use up their share.

Visitors can also subscribe to browser notifications from an HTTPS status page.
Open the page’s subscription settings in the console and turn on **Offer browser
notifications**, or send `{"browser":true}` to
`PUT /api/v1/pages/{page}/subscriptions`. Visitors choose the whole page or
specific services and receive the start and end of an incident by default.
They can opt into intermediate updates or unsubscribe from the same form.
On iPhone and iPad, add the page to the Home Screen, then open it from its icon.

Browser notifications use the browser’s push service. The instance encrypts
each message for the device and signs it with a key stored encrypted in SQLite.
Keep the instance key and the SQLite backup together for restoration. If you
change the page address or activate or remove a custom domain, visitors must
subscribe again. The worker displays notifications and opens their incidents.

An organisation can invite people to receive SMS for a page. A person confirms
the number with a code and can stop from a link in each message. Configure the
organisation’s HTTPS gateway under **Notifications**, then enable SMS in the
page’s subscription settings. See [the SMS guide](docs/operations/sms.md).

When publishing a maintenance announcement on a page with email subscriptions,
choose whether to email the subscribers of the affected services and those
following the whole page. You can also schedule one reminder, with a suggested
lead time of 24 hours. In the API, use `"notify_subscribers": true` and, for
a reminder, `"reminder_hours": 24` in the announcement. The reminder uses elapsed
hours before the start, even across a clock change. The schedule uses the
organisation’s time zone, and the emails show UTC like the public page data.
A reminder whose deadline has already passed when you publish is skipped.
Moving the occurrence moves its pending reminder. Withdrawing the announcement
or cancelling its occurrence sends an email only to subscribers whose
announcement was accepted by the mail relay.

Once an incident is over, a person can write its report: what happened, the
impact, the cause if it is known, and what changes. It stays a draft until
`POST /api/v1/incidents/{id}/report/publish`, then appears below the incident
and in the feeds, with the dates, the duration and the components filled in.
`{"notify_subscribers": true}` also emails it to the subscribers the incident
concerned. Reopening the incident returns the report to draft.

A component can show its average response time over a day, a week or 90 days.
This is off by default, because response times can reveal how a system is
built: turn it on for one component with `public_response_times`.

A component can also follow a supplier's own status page instead of a monitor,
with `"supplier": {"url": "…", "component_id": "…"}` in place of `monitor_id`.
The page must publish a `summary.json` in the usual format, as TWT Status does. The state shows where it
comes from and when it was read, and becomes unknown when it cannot be read. An
organisation follows at most 20 addresses.

A page also has five appearance fields, in the API and in its settings form:
`bar_style` (`solid`, `rounded` or `markers`), `layout` (`legend`, `list` or
`cards`), `theme` (`auto`, `light` or `dark`), `powered_by` (the footer
mention) and `github_link` (the button to the source code). The first value of
each list and `true` are the defaults. A `PUT` that omits a field sets it back
to its default.

The published page is served at `/p/{slug}/`, with its history at
`/p/{slug}/history`. The browser loads a static shell and reads public JSON
from the same origin: `summary.json`, `history.json`, `incidents.json`,
`incidents/{id}.json` and `components/{id}.json` under `/p/{slug}/`. These
responses need no token and set no cookie. They carry
`CDN-Cache-Control: max-age=60` (`max-age=300` for `history.json`), so a CDN
in front of the server absorbs traffic peaks while the server answers each
document at most once per cache lifetime and edge location.
See [public status assets](web/public-status/README.md) for the widget and
for hosting the shell elsewhere.

### Behind Cloudflare

Expose the server on its public host name through a proxied DNS record or a
Cloudflare Tunnel, and set `public_url` to that origin. Cloudflare caches
the shell's CSS and scripts by default, but not HTML or JSON. Add a cache
rule for the host with **Eligible for cache** on requests whose path starts
with `/p/`, and keep the edge TTL on **Use cache-control header if present**
so that the server's `CDN-Cache-Control` sets the lifetime. Do not cache
`/app`, `/api` or `/healthz`.

Frozen snapshot responses send `no-store` and are never cached. To keep a
page readable while the server is down, configure the optional `snapshot`
publisher described in [frozen public snapshots](src/public_snapshot/README.md).

### Custom domains

Organisations can serve their pages on their own host names, with a `CNAME` and
a `TXT` record. Set `TWT_STATUS_CUSTOM_DOMAINS_TARGET`, or `custom_domains` in
the settings file, and let the reverse proxy obtain certificates on demand:
[custom domains guide](docs/operations/custom-domains.md).

### Hosting the page on another origin

The server can serve only the public data while static hosting serves the
page files. Set `public_origin` to the origin that serves the data, for
example `https://api.status.example.com`, and `shell_origin` to the origin
that hosts the page, for example `https://status.example.com`. Page links in
the public JSON, the snapshots and the feeds then point to `shell_origin`, and
the server answers its own page addresses with a permanent redirect there.
Public JSON responses allow reads from any origin and expose `X-Robots-Tag`,
so the page can keep unlisted pages out of search indexes.

`twt-status export-shell` writes the page files for that static host. It
needs no settings, database or network access, so a CI job can run it from
the same image as the server and deploy pages that always match the server's
version. The files hold no page setting: a change of title, theme or layout
reaches the deployed page without a new export. `--api` is the data origin, and the optional `--page` names the page
shown at `/`, `/history` and `/incidents/{id}`; paths under `/p/{slug}/` keep
naming their own page. The output directory must be missing or empty.

```bash
mkdir -p dist
docker run --rm --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --user "$(id -u):$(id -g)" \
  --mount "type=bind,source=$PWD/dist,target=/out" \
  "$image" export-shell --api https://api.status.example.com --page example --out /out
```

The directory holds `index.html`, the files under `public-status/`, and a
`_headers` file with the page's security headers, whose CSP allows reads from
`--api` only. To publish it with Cloudflare Workers static assets, serve
`index.html` for every path that matches no file:

```jsonc
{
  "name": "twt-status",
  "compatibility_date": "2026-12-01",
  "assets": {
    "directory": "./dist",
    "not_found_handling": "single-page-application"
  }
}
```

See the [public page guide](web/public-status/README.md#browser-notifications)
for the worker and manifests used by browser notifications.

Cloudflare applies `_headers` to the files it serves and does not publish it.
When the server's machine is down, the page still loads and says that the
data is unavailable.

## Remote collectors

Set the server's public HTTPS address under **Platform → Settings**. Use
an address the remote machine can reach. Create a private collector under
the organisation's **Collectors**, or a shared collector under
**Platform → Shared collectors** as a platform administrator. Confirm your
identity when prompted: with the password, unless a platform administrator
chose otherwise.

Open the pairing screen, then copy and run its complete Docker command on
the remote machine. It uses the configured HTTPS address and the published
server build, supplies the pairing code through `TWT_STATUS_AGENT_PAIRING_CODE`
and mounts a private named volume. The code can be used once within one hour.
Generating a new code invalidates any unused code. The collector stores the
key it uses for subsequent requests and its queue in the volume. Keep the
volume across restarts and upgrades.

You can also start the image with an empty volume, open the local setup assistant
and choose **Collector for an existing server**. Enter the same HTTPS address
and pairing code there. The server's pairing screen updates to **Online** on the
first contact. Choose the collector when creating or editing a monitor. Push
and group monitors run on the local collector.

The generated command publishes the local collector status page on a
loopback-only HTTPS port. On the collector machine, find the port with the
`docker port` command shown on the pairing screen.

Previously paired collectors can continue to use
`twt-status agent --server-url https://status.example.com --token-file ./agent-token --data-dir ./agent-data`.
If running this legacy command in Docker, mount the token file read-only for
UID `65532` and use `--no-healthcheck` as before. Collectors initiate outbound
HTTPS connections to the server.

For a custom Docker build, set the build argument `TWT_STATUS_COLLECTOR_IMAGE`
to the published image reference collectors should use.

For a private CA or local qualification, terminate HTTPS at a reverse proxy
using a certificate whose subject alternative name matches the agent's URL.
Set `TWT_STATUS_AGENT_CA_FILE` to the PEM CA certificate bundle when starting
the agent. In Docker, mount the bundle read-only and use its container path.
The bundle extends the default trust roots and the agent verifies the
certificate chain and hostname.

## Domain names

A `domain` monitor reads the registration of a domain once a day and warns the
team 60, 30, 14, 7 and 1 days before it expires, or at once when the registry
suspends it. Some registries, such as those of `.eu` and `.de`, publish no
date: type it in the console. A registry that cannot be read shows as unknown,
without an alert. The same monitor can follow the DNS settings of the domain:
name servers, mail servers, SPF, DMARC and the DKIM selectors you name. A
change confirmed by a second resolver alerts the team with the values before
and after, and a person accepts it or corrects the domain. Domains never appear
on a public page. The server needs [some outbound
connections](docs/operations/phase5-monitors.md#domain-names).

## Import, export and backup

Start the server once to create the instance key. Adapt
[monitors.example.json](examples/monitors.example.json) to your targets and
save it as `monitors.json`. On a Linux Docker host with the default UID mapping,
prepare it for the container user.

```bash
chmod 0600 monitors.json
sudo chown 65532:65532 monitors.json
```

For the Docker deployment, run the import against the same named volume and
restart the server to load the monitors.

```bash
docker run --rm --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --mount type=volume,source=twt-status-data,target=/var/lib/twt-status \
  --mount "type=bind,source=$PWD/monitors.json,target=/etc/twt-status/monitors.json,readonly" \
  "$image" import /etc/twt-status/monitors.json
docker restart twt-status
```

With Compose, use its service and volume.

```bash
docker compose -f examples/compose.yaml run --rm --no-deps \
  -v "$PWD/monitors.json:/etc/twt-status/monitors.json:ro" \
  twt-status import /etc/twt-status/monitors.json
docker compose -f examples/compose.yaml restart twt-status
```

If you added a settings mount to `docker run`, pass it to the import container
too. Imports apply atomically. Monitors and notification channels with matching
names in the same organisation are updated. The command prints record counts.
`import-kuma` reads the database of an Uptime Kuma installation instead of this
JSON file. See the [migration guide](docs/migrating-from-uptime-kuma.md) for the
steps, field mappings and JSONPath examples.

Export writes monitor and notification configuration as JSON. Secret values
appear as `{"set":true}` markers. An import keeps a marked value only if its
destination is unchanged, as in the console. Otherwise, write the value in the
file. Remote monitors export a document-local
`location` reference such as `collector-1`. Before importing, add a top-level
`"locations": {"collector-1": 42}` mapping to the target collector IDs visible
in the target organisation. Every remote reference needs a mapping to a
collector eligible for that probe. Local monitor entries omit `location`.

A `pages` list carries the appearance of the status pages that differ from the
defaults: `slug`, `bar_style`, `layout`, `theme`, `powered_by` and
`github_link`. An import
applies it to the page with that slug in the organisation. If drafts share a
slug, it takes the published page, then the oldest. It creates no page, and
prints unknown slugs under `pages_skipped`. An omitted field takes its default
value. A page at the defaults is not exported, so an import leaves the
appearance of the same page on the target unchanged. Titles, components and
images are not part of this file.

Backup takes an online SQLite snapshot at a
new path. Keep a copy off the volume and store the original instance key
separately so encrypted settings can be recovered.

```bash
(umask 077 && docker exec twt-status /usr/local/bin/twt-status \
  export --organization default > monitors-export.json)
docker exec twt-status /usr/local/bin/twt-status \
  backup /var/lib/twt-status/twt-status-backup.sqlite3
docker cp twt-status:/var/lib/twt-status/twt-status-backup.sqlite3 ./twt-status-backup.sqlite3
```

With Compose, use `docker compose -f examples/compose.yaml exec -T twt-status`
in place of `docker exec twt-status`, and `docker compose -f examples/compose.yaml cp`
in place of `docker cp`.

### Scheduled backups and restore

The server can also upload a verified, compressed copy of the database to a
private S3-compatible bucket on a schedule. Set the `backup` block in
`settings.json`. The bucket permissions, retention, verification and rollback
are described in
[scheduled database backups and offline restore](docs/operations/phase3-backups.md).

`restore` replaces the database while the service is stopped. It takes an
exclusive lock on the data directory and fails if the server is running. It
checks the checksum, the SQLite integrity and the instance key, keeps the
replaced database as `before-restore-*.sqlite3` in the data directory and
prints that path. Restore with the instance key that was in use when the copy
was taken.

For a raw backup made with `backup`, record its SHA-256 digest when you copy it
out, for example with `sha256sum twt-status-backup.sqlite3`. The file given to
`restore` must have mode `0600` and belong to UID `65532`.

```bash
chmod 0600 twt-status-backup.sqlite3
sudo chown 65532:65532 twt-status-backup.sqlite3
docker stop twt-status
docker run --rm --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  --mount type=volume,source=twt-status-data,target=/var/lib/twt-status \
  --mount "type=bind,source=$PWD/twt-status-backup.sqlite3,target=/restore/backup.sqlite3,readonly" \
  "$image" restore /restore/backup.sqlite3 --sha256 "$backup_sha256"
docker start twt-status
```

With Compose:

```bash
docker compose -f examples/compose.yaml stop twt-status
docker compose -f examples/compose.yaml run --rm --no-deps \
  -v "$PWD/twt-status-backup.sqlite3:/restore/backup.sqlite3:ro" \
  twt-status restore /restore/backup.sqlite3 --sha256 "$backup_sha256"
docker compose -f examples/compose.yaml start twt-status
```

To restore a copy from the bucket, mount the settings file that holds the
`backup` block and its credentials file, and pass the object key instead of the
file and digest: `restore database-backups/<instance>/<slot>.sqlite3.gz`.

## Monitor capabilities by build

A build with no Cargo features includes the baseline probes, SMTP, RADIUS,
SIP OPTIONS, WebSocket upgrade and per-monitor HTTP/SOCKS proxy support.
The standard published image enables all ten optional protocol probes.
Individual Cargo features select them for custom builds. The same binary can run
as a server or as an outbound agent. Before assigning a probe, the server
checks the capabilities of the collector selected for it.

See [phase 5 monitor operations](docs/operations/phase5-monitors.md) for
the feature flags, certificate expiry coverage and image settings.

## Build and test

Use stable Rust and a C compiler for the bundled libraries.

```bash
(cd web/public-status && npm ci && npm run build && npm run typecheck && npm test)
(cd web && npm test)
(cd console && npm ci && npm run typecheck && npm test && npm run build)
cargo build --release --locked
./target/release/twt-status check-settings --settings examples/settings.example.json
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

The public page and the console are embedded when `web/public-status/dist` and
`console/dist` exist at compile time: build them before `cargo build` to serve
them. The tests of the public page need it built.

The container build uses static musl and a distroless runtime. The image workflow
tests the running container on native amd64 and arm64 runners. See the
[all-in-one design](docs/design/all-in-one.md) for the architecture and roadmap.

Use the [interface component guidelines](docs/design/ui-components.md) for
changes to the administration and public status pages. The [UI audit](tools/ui-audit/README.md)
runs the screens and keyboard checks against fictitious loopback data.

## Contribute

Reports and ideas are welcome. See [CONTRIBUTING](CONTRIBUTING.md).

## License

Copyright (C) 2026 TWT Cloud

TWT Status is free software under version 3 of the
[GNU Affero General Public License](LICENSE) (`AGPL-3.0-only`). You can use it,
modify it and share it. If you distribute a modified version, or let people use
one over a network, you must offer them its source code.

- **Attribution:** the [additional terms](LICENSE_ADDITIONAL_TERMS) ask to keep
  "Powered by TWT Cloud" in the management console. They require neither a logo
  nor a link, and you can add your own name. A public status page can still hide
  the line.
- **Source code:** the console links to the source of the version it runs. To
  build your own version, pass `--build-arg SOURCE=<address of your repository>`
  and `--build-arg REVISION=<commit>` to `docker build`.
- **Widget:** [`widget.js`](web/public-status/widget.js) is under the
  [MIT license](web/public-status/LICENSE-widget), to be placed on any site.
- **Earlier versions:** those up to 1.4.0 remain under the MIT license or the
  Apache License 2.0, at your option. The last commit under these licenses is
  `99fffde7f0fdb007e838290380ac2e4b59064793`.
- **Third-party components:** each keeps its own license. The image and the
  Debian packages carry their texts in
  `/usr/share/doc/twt-status/third-party/` (`twt-status-collector` for the
  collector package).
