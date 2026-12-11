# status-page

A small, self-hosted status page for one or many tenants (sites, customers,
products). One static binary does three things:

- `collect-once` probes your services, writes one public JSON file per tenant
  and records outages and daily availability in PostgreSQL; `collect`
  repeats it on a fixed interval where no timer exists (containers);
- `serve` is a read-only HTTP server for those JSON files and, optionally,
  for the status page itself;
- `check-config` and `health` help you operate it.

The page is plain HTML, CSS and JavaScript. It shows the current state of
each service, 90 days of availability bars and the published incidents and
maintenance with their updates.

## Architecture

```
 visitors ──► CDN (optional) ──► static page (web/)
                    │                  │ fetch
                    ▼                  ▼
            reverse proxy / tunnel ──► status-page serve   (127.0.0.1, read-only)
                                           │ reads
                                           ▼
                                  public directory: <tenant>.json, <tenant>-history.json
                                           ▲ writes (atomic)
   timer or `collect` loop, every minute ──► status-page collect-once ──► probes (HTTP, Uptime Kuma)
                                           │  local state + bounded spool
                                           ▼
                                      PostgreSQL (history only)
```

- **The current state never depends on the database.** Each pass probes,
  updates a private local state file and rewrites `<tenant>.json`. Database
  writes go through a local spool and are replayed when the database is back.
- **The database stores history, not measurements.** Only state changes
  (outages: start, end, duration) and one summary per service and UTC day
  (checks, `up` checks, `unknown` checks, seconds of outage) are stored, plus
  incidents and maintenance. A free-tier database (a few hundred MB, a few
  connections) is enough.
- **History is rebuilt at most every five minutes** into
  `<tenant>-history.json` when the database is reachable. If it is not, the
  previous file stays in place.
- **`serve` never touches the database**: it only reads files. TLS and public
  exposure belong to the reverse proxy or tunnel in front of it.

Two ways to publish the page:

| Mode | Page | Data URLs | CORS |
|---|---|---|---|
| CDN (default) | `web/` deployed on any static host or CDN | `https://data.example.com/<tenant>.json` and `<tenant>-history.json`, served by `serve` | `Access-Control-Allow-Origin` = the tenant's `origin` |
| Page served by `serve` | `serve.page` maps a host name to a tenant and serves `web/` at `/` | `/api/v1/status.json` and `/api/v1/history.json` on the same host | none needed |

The same page works in both modes: only `status-config.js` changes.

## Build

Rust 1.89 or later.

```bash
cargo build --release --locked
./target/release/status-page check-config --config examples/config.example.json
```

A fully static Linux binary (recommended for servers):

```bash
rustup target add x86_64-unknown-linux-musl
sudo apt-get install musl-tools            # provides musl-gcc
CC_x86_64_unknown_linux_musl=musl-gcc \
  cargo build --release --locked --target x86_64-unknown-linux-musl
```

TLS uses rustls with the aws-lc-rs provider; outbound HTTPS checks trust
the Mozilla root store bundled at build time (webpki-roots). Rebuild to
refresh it.

## Install

The commands below are an example for a systemd-based Linux server.

```bash
# 1. Account and binary
sudo useradd --system --user-group --home-dir /var/lib/status-page --no-create-home --shell /usr/sbin/nologin status-page
sudo install -m 0755 status-page /usr/local/bin/status-page

# 2. Configuration (no secret in it), readable by the service group only
sudo install -d -m 0750 -o root -g status-page /etc/status-page
sudo install -m 0640 -o root -g status-page examples/config.example.json /etc/status-page/config.json
sudoedit /etc/status-page/config.json

# 3. Database URI, root-only; systemd hands a private copy to the collector
sudo install -m 0600 -o root -g root /dev/null /etc/status-page/db-uri
sudoedit /etc/status-page/db-uri          # one line: postgresql://user:password@host:port/dbname

# 4. Schema, once, as the database owner
psql "postgresql://owner@db.example.com/dbname" -v ON_ERROR_STOP=1 -f sql/schema.sql

# 5. Units
sudo install -m 0644 systemd/status-page-*.service systemd/status-page-*.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo -u status-page status-page check-config --config /etc/status-page/config.json
sudo systemctl start status-page-collect.service     # one pass, check the journal
sudo systemctl enable --now status-page-collect.timer status-page-serve.service
```

If you serve the page with `serve`, copy `web/` to a directory such as
`/usr/share/status-page/web` (owned by root, not writable by others) and set
`serve.page.dir` to it. The page files are indexed when `serve` starts:
restart it after changing them.

## Docker

Images for `linux/amd64` and `linux/arm64` are published on GitHub
Container Registry (`ghcr.io/<owner>/status-page`) and on Docker Hub
(`<namespace>/status-page`).

| Tag | Content |
|---|---|
| `1.2.3`, `1.2`, `1`, `latest` | releases, from `v*` Git tags (a `0.x` release gets no major tag; a pre-release gets only its full version) |
| `main` | latest commit on the main branch, for testing |

The image is distroless (no shell, no package manager) and runs as the
unprivileged uid and gid 65532. Paths inside the image:

| Path | Use |
|---|---|
| `/usr/local/bin/status-page` | entrypoint; the default command is `serve` |
| `/etc/status-page/config.json` | configuration, mount it read-only (start from `examples/config.container.json`) |
| `/var/lib/status-page` | volume: state, spool, health file and public JSON, shared by both containers |
| `/usr/share/status-page/web` | the page, for `serve.page.dir` |

In a container, run `collect --interval 60` instead of a systemd timer. The
interval is 10 to 3600 seconds; passes start on interval boundaries of the
clock, a pass that overruns skips the missed slots, and an error is logged
without stopping the loop. `SIGTERM` or `SIGINT` lets the current pass
finish, then the loop exits: give it a stop timeout of about 60 seconds.
`collect` reads the configuration once: restart it after a change. `serve`
exits at once on `SIGTERM`.

The database URI is a file, read only if it is private to the reading
account. Since the image runs as uid 65532:

```bash
install -m 0600 /dev/null db-uri
$EDITOR db-uri                  # one line: postgresql://user:password@db.example.com:5432/dbname
sudo chown 65532:65532 db-uri
```

The configuration file has no secret; it must be owned by root or by uid
65532 and writable by nobody else (for example root, mode 0644).

With `docker run`:

```bash
docker volume create status-data
docker run -d --name status-collect --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true --stop-timeout 60 \
  -v "$PWD/config.json:/etc/status-page/config.json:ro" \
  -v "$PWD/db-uri:/run/secrets/db-uri:ro" \
  -v status-data:/var/lib/status-page \
  ghcr.io/example/status-page:1 collect --interval 60 --credential-file /run/secrets/db-uri
docker run -d --name status-serve --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges:true \
  -v "$PWD/config.json:/etc/status-page/config.json:ro" \
  -v status-data:/var/lib/status-page \
  -p 127.0.0.1:8787:8787 \
  ghcr.io/example/status-page:1
```

With Docker Compose, see [`examples/compose.yaml`](examples/compose.yaml):
two services on the same image and volume, the configuration mounted
read-only and the URI passed as a Compose secret (a file).

Inside a container, `serve.listen` must be `0.0.0.0:8787` (as in
`examples/config.container.json`); publish the port on the loopback only and
put a reverse proxy or tunnel in front of it. The image health check runs
`status-page health`, which reads the health file in the shared volume: a
container is healthy when a pass ran in the last two minutes and the current
JSON is fresh. With an interval above 60 seconds, override or disable it.

Every image carries build provenance (`mode=max`) and an SBOM. To inspect
them:

```bash
docker buildx imagetools inspect ghcr.io/example/status-page:1 --format '{{ json .Provenance }}'
docker buildx imagetools inspect ghcr.io/example/status-page:1 --format '{{ json .SBOM }}'
```

Pin a digest (`image@sha256:…`) in production rather than a moving tag.

## Configuration

`/etc/status-page/config.json`, validated at load time. Unknown fields are
refused, so typos fail early. Commented reference:

```jsonc
{
  "version": 1,                       // configuration format version
  "enabled": true,                    // false: collect-once refuses to run
  "schema": "status",                 // PostgreSQL schema ("status" or "status_<suffix>")
  "database_cert_sha256": "…",        // SHA-256 of the database server certificate (64 hex, lowercase)
  "state_dir": "/var/lib/status-page",          // private: state, spool, health, lock
  "public_dir": "/var/lib/status-page/public",  // the JSON files served by `serve`
  "timeout_seconds": 8,               // per HTTP request, 1–30
  "kuma_max_age_seconds": 300,        // older Kuma heartbeats are "unknown", 1–86400
  "stale_after_seconds": 300,         // older readings are "unknown"; `serve` answers 503, 60–3600
  "spool_files": 1440,                // spool bounds: files 1–1440,
  "spool_bytes": 16777216,            //   bytes 64 KiB–16 MiB,
  "spool_age_seconds": 86400,         //   age 300–86400 (older writes are dropped and counted)
  "flush_per_run": 16,                // spool entries replayed per pass, 1–16
  "retention_days": 90,               // daily summaries and closed outages, 30–400
  "purge_batch": 128,                 // rows deleted per purge, 1–256
  "serve": {
    "listen": "127.0.0.1:8787",
    "max_connections": 16,            // worker threads and queue size, 1–64
    "page": {                         // optional: serve the page too
      "dir": "/usr/share/status-page/web",
      "hosts": { "status.example.com": "acme" }   // host name -> tenant
    }
  },
  "tenants": [
    {
      "slug": "acme",                 // [a-z0-9-], not ending in "-history"
      "name": "Acme",
      "origin": "https://status.example.com",     // optional: CORS origin of the page (CDN mode)
      "probes": [
        { "type": "http", "id": "website", "name": "Website", "url": "https://www.example.com/" },
        {
          "type": "kuma",             // optional source: a published Uptime Kuma status page
          "status_url": "https://kuma.example.org/status/acme",
          "monitors": [ { "id": "mail", "name": "Mail", "monitor_id": 1 } ]
        }
      ]
    }
  ]
}
```

Probe types:

- `http`: a GET without following redirects, without any proxy from the
  environment, with the configured timeout. HTTPS only (plain HTTP is
  allowed on the loopback). A response below 400 is `up`; an error, a
  timeout or a status of 400 or more is `down`.
- `kuma`: reads the public API of a published Uptime Kuma status page. Only
  monitors listed on that page are used; a missing or old heartbeat is
  `unknown`, never `up`.

Limits: 32 tenants, 100 services per tenant. Services appear in the order
of the probes. The collector writes tenants and services (names, order) to
the database when the configuration changes; it never deletes them.

Outages: an outage opens on the first `down` reading and closes on the next
`up`; `unknown` leaves it as it is. The time between two readings counts as
outage only while an outage is open and when the gap is at most
`stale_after_seconds`: a stopped collector does not invent downtime.
Availability for a day is `up / (checks - unknown)`.

## Database

`sql/schema.sql` creates one schema shared by every tenant:

| Table | Content | Purged |
|---|---|---|
| `status_tenants`, `status_services` | Catalog, written from the configuration | never |
| `status_outages` | One row per outage; open outages have `ended_at` NULL | closed outages older than `retention_days` |
| `status_daily` | One row per tenant, service and UTC day | days older than `retention_days` |
| `status_events`, `status_event_updates` | Incidents and maintenance (only `published` ones are shown) | never |

The schema comment is a marker (`status-delivery-v2`) checked before every
write; any other schema is refused. Every transaction uses
`statement_timeout = 3s` and `lock_timeout = 1s`. No extension and no access
to `pg_database` is needed. `sql/roles.example.sql` lists the minimal grants.

Writing incidents is not part of this release: insert them with SQL (or a
future admin tool) and set `published = true`.

### TLS and certificate pinning

The collector always uses TLS and accepts the server only if the SHA-256 of
its certificate equals `database_cert_sha256`. Host name and CA chain are not
used, which suits managed offers that present a self-signed certificate under
a shared host name. The handshake signature and the certificate validity
period are still checked. To read the fingerprint:

```bash
openssl s_client -starttls postgres -connect db.example.com:5432 </dev/null 2>/dev/null \
  | openssl x509 -outform der | sha256sum
```

Compare it with the value shown by your provider when possible. When the
certificate is renewed, update the configuration.

### Backups

Free database tiers often have no backup. A nightly logical dump on the
server is enough for this data. Example, with the password in a `pgpass`
file (mode 0600), never on the command line:

```bash
# /etc/cron.d/status-page-backup (example)
15 3 * * * status-page-backup PGPASSFILE=/etc/status-page/backup.pgpass PGSSLMODE=require \
  pg_dump --host=db.example.com --port=5432 --username=backup_user --dbname=dbname \
  --schema=status --format=custom --file=/var/backups/status-page/status-$(date -u +\%F).dump
```

Keep a few days of dumps, check that they restore (`pg_restore --list`), and
store a copy off the server.

## Public JSON

`<tenant>.json`, rewritten on every pass:

```json
{
  "version": 1, "tenant": "acme", "name": "Acme",
  "collectedAt": "2026-01-01T12:00:00Z", "staleAfterSeconds": 300,
  "services": [
    { "id": "website", "name": "Website", "source": "http", "state": "up",
      "checkedAt": "2026-01-01T12:00:00Z", "downSince": null }
  ]
}
```

`<tenant>-history.json`, rebuilt at most every five minutes:

```json
{
  "version": 1, "tenant": "acme", "generatedAt": "2026-01-01T12:00:00Z", "days": 90,
  "services": [ { "id": "website", "name": "Website",
                  "days": [ { "date": "2026-01-01", "uptime": 99.93, "downSeconds": 60 } ] } ],
  "events": [ { "id": "…", "kind": "incident", "title": "…", "state": "resolved",
                "startsAt": null, "endsAt": null, "createdAt": "…", "updatedAt": "…",
                "updates": [ { "state": "resolved", "message": "…", "createdAt": "…" } ] } ]
}
```

`uptime` is `null` for a day without data. Each file only contains its own
tenant's data.

## Serving and caching

`serve` answers `GET` and `HEAD` only (other methods: 405). A query string
gives 400, any other path 404. There is no directory listing; page files
come from an index built at start (regular files only, no links, no dot
files). It runs a fixed pool of workers, with 5 s socket timeouts, an 8 KiB
request limit and no request body.

| Path | `Cache-Control` | `Cloudflare-CDN-Cache-Control` |
|---|---|---|
| `/<tenant>.json`, `/api/v1/status.json` | `public, max-age=0, must-revalidate` | `public, max-age=60, stale-if-error=300` |
| `/<tenant>-history.json`, `/api/v1/history.json` | `public, max-age=300, must-revalidate` | `public, max-age=300, stale-if-error=600` |
| page HTML and `status-config.js` | `public, max-age=0, must-revalidate` | — |
| other page files | `public, max-age=3600` | — |
| errors | `no-store` | — |

All JSON responses carry `Content-Type: application/json; charset=utf-8` and
`X-Content-Type-Options: nosniff`; in CDN mode, `Access-Control-Allow-Origin`
is the tenant's exact `origin`, never `*`. The page is served with a strict
Content Security Policy.

When the current file is older than `stale_after_seconds`, `serve` answers
**503 with `no-store`**: a CDN with `stale-if-error` keeps serving its last
good copy for a few minutes instead of caching an old state as new, and the
page itself shows "Data is out of date" when the data it gets is too old.

### CDN example: Cloudflare

Cloudflare does not cache JSON by default. Add a Cache Rule on the data host
name (or path), for example *Hostname equals `data.example.com`* → *Eligible
for cache*, *Edge TTL: use cache-control header if present*. Cloudflare then
honors `Cloudflare-CDN-Cache-Control` at the edge while browsers follow
`Cache-Control`. Any other CDN works the same way with its own rule for
JSON files; adapt the CDN-specific header if needed.

## Operations

- `status-page health --health-file /var/lib/status-page/health.json` prints
  a JSON summary and exits 0 when ready: a pass started in the last two
  minutes and the current JSON published within `stale_after_seconds`.
  `databaseOk` and `spoolFiles` show whether history is up to date.
- `collect-once` exits 1 when anything failed, including an unavailable
  database (the JSON is still published). Errors are short codes; database
  errors add the SQLSTATE. No URI, host name or password is ever printed.
- Files: the configuration must not be writable by group or others; the
  database URI file must be private (0600). State, spool and health live in a
  0700 directory; a lock prevents concurrent passes. Every write is atomic
  (temporary file, fsync, rename).
- Spool: one file per tenant and pass, at most 64 KiB, bounded in number,
  size and age. Newer daily summaries replace older ones that carry no state
  change, so a long database outage keeps the spool small. Unexpected files
  stop the pass and are left in place for inspection.

## Security

- The collector only makes outbound requests: probes and the database.
- `serve` is read-only: it reads the public JSON files and the page files,
  nothing else, and listens on the loopback by default.
- The database URI is read from a file, never from arguments or the
  environment, and is never logged.
- Use a dedicated, unprivileged account and the provided hardened units.
- Report vulnerabilities privately to the maintainers rather than in a public
  issue.

## Development

```bash
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
(cd web && node --test)
```

The image is built and tested by `.github/workflows/image.yml` on both
architectures (`.github/scripts/test-image.sh`) before anything is
published; pull requests never publish. Images go to GHCR with the workflow
token. Docker Hub is used only when the repository variables
`DOCKERHUB_NAMESPACE` and `DOCKERHUB_USERNAME` and the secret
`DOCKERHUB_TOKEN` (an access token with write access) are all set;
otherwise that step is skipped with a warning. The user name is a variable,
not a secret: GitHub masks secret values in every log, which would also
hide the image names when the user name equals the namespace.

The test against a real PostgreSQL is ignored by default. Point it at a
disposable database; it creates a uniquely named schema and drops it at the
end, even on failure:

```bash
STATUS_TEST_DB_URI_FILE=/path/to/private/uri-file \
STATUS_TEST_DB_CERT_SHA256=<server certificate sha256> \
cargo test --test postgres -- --ignored
```

## Roadmap

The next versions turn the tool into an all-in-one service: monitoring the
way Uptime Kuma does, a web administration interface and professional status
pages. See `docs/design/all-in-one.md` and the plans in `docs/plans/`.

- Administration UI for incidents, maintenance and pages.
- An API to manage tenants, probes and pages, with the configuration stored
  in the database (the configuration model is already separate from its
  loading).
- More probe types: TCP, DNS, TLS certificate expiry, keyword checks.
- Several pages per tenant and custom branding.
- CDN integration: cache rules, cache purge when an incident is published,
  page deployment.

## License

Copyright TWT Cloud. Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE)
or [MIT license](LICENSE-MIT) at your option. The bundled Hanken Grotesk font
is under the SIL Open Font License ([web/fonts/OFL-hankengrotesk.txt](web/fonts/OFL-hankengrotesk.txt)).
