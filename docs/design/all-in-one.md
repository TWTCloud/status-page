# status-page: all-in-one monitoring and status pages

Design document. It replaces the collector + JSON files + PostgreSQL design of
version 0.1, and the plan `docs/plans/2026-12-11-uptime-kuma-parity.md`.

## Goal

One self-hosted Rust service that:

1. **monitors** services exactly the way Uptime Kuma does: each monitor runs
   on its own timer, every check is stored as a heartbeat, retries, pending,
   upside down, resend, maintenance and certificate expiry behave like Kuma;
2. is **configured from a web administration interface** (monitors,
   notifications, maintenances, status pages, incidents), backed by an API;
3. **publishes professional status pages**, in the spirit of Atlassian
   Statuspage (structure, incident communication, public API) with the visual
   quality of Cachet 3, either served by the service itself or deployed as
   static files on a CDN that reads the service's public JSON.

## Non-goals (for now)

Monitors checked from several locations at once with a consensus between
them (each monitor runs in exactly one location); per-page editor roles; email subscriptions for page
visitors; the long tail of Uptime Kuma monitor types and notification
providers (they are added later as new variants, see "Phases").

## Architecture

```
                     ┌──────────────────────── status-page server ─────────────────────┐
  monitors (DB) ───► │ scheduler: one tokio task per active monitor                     │
                     │   └─ probe ─► beat state machine ─► heartbeat + stats (SQLite)   │
                     │                     └─ important beat ─► notification outbox     │
                     │ axum HTTP server                                                  │
                     │   /admin/…   administration UI (sessions, CSRF, TOTP)             │
                     │   /api/v1/…  the API: interface, scripts, agents, probes          │
                     │              (session, or bearer token with scopes)               │
                     │   /api/v2/…  public status API (Atlassian Statuspage shape)       │
                     │   /          public status pages (host → page)                    │
                     └──────────────────────────────────────────────────────────────────┘
                          │ SQLite (WAL) in data_dir ── Litestream ──► S3-compatible storage
```

- **Two roles, one binary, one repository.** `status-page server` is the
  central service described here: storage, administration, pages, and its
  own collection (the built-in location `local`). `status-page agent` is a
  collection-only process deployed in another network (see "Collection
  agents"). Each runs as one process in one container. The other commands
  are tools: `check-settings`, `migrate`, `backup <path>`, `create-admin`,
  `import <file>`, `export`.
- **Async runtime**: tokio. HTTP server: axum. Outgoing HTTP: reqwest with
  rustls (aws-lc-rs), no system proxy. Everything stays statically linkable
  for the musl image.
- **Settings file** (`/etc/status-page/settings.json`): only what the process
  needs before it can open the database: `listen`, `data_dir`, `public_url`,
  `secret_key_file`, `trusted_proxies`, `log_level`. Everything else lives in
  the database and is edited in the interface.

## Collection agents

Some targets are not reachable from the server (a private network, another
site, another region). An **agent** runs there and checks them on the
server's behalf.

**Direction: the agent always calls the server, never the reverse.** The
server already exposes HTTPS for its pages; the agent only needs outbound
HTTPS. No port is opened in the private network, and none is added on the
server. This is how commercial monitoring services run their "private
locations".

- **Locations.** The server knows locations: `local` (itself) and one per
  agent. Every monitor has exactly one location. An administrator creates an
  agent in the interface, which issues an API token with the `agent` scope
  bound to it (see "API"), and assigns monitors to it.
- **An agent is an API client like any other.** It uses only public
  endpoints of `/api/v1`, so anyone can write their own probe or collector
  the same way.
- **Configuration (agent → server).** `GET /api/v1/agents/self/monitors` with
  `Authorization: Bearer <token>` returns the monitors of that agent only,
  with the secrets they need (sent over TLS, kept in memory by the agent,
  never written to its disk). The request is a long poll: the server answers
  at once when the configuration changed since the `ETag` the agent sent,
  otherwise after 30 seconds with `304`. A change made in the interface thus
  reaches the agent within a second.
- **Results (agent → server).** The agent runs the same engine as the server
  (same probes, same beat rules, same timers) and sends its heartbeats in
  batches: `POST /api/v1/agents/self/heartbeats`, every 5 seconds or 100 beats.
  Each beat has a UUID, so a batch sent twice is stored once. The server
  stores them, updates statistics and sends the notifications: agents never
  notify by themselves.
- **Network cut.** The agent keeps checking and queues its beats on its disk
  (bounded: 7 days or 100 MB, oldest dropped first). On reconnection it sends
  the backlog in order. The server stores late beats with their real time but
  notifies only beats less than 10 minutes old, and sends one summary
  ("agent X delivered N delayed results") instead of a flood.
- **Agent offline.** No contact for 90 seconds: the agent is marked offline,
  administrators get an "agent offline" notification, and its monitors show
  "no data" in the interface. Public components keep their last state with
  the mention "data delayed", and switch to "unknown" after 10 minutes.
- **Clock.** The agent sends its clock with every request; beyond 60 seconds
  of difference the server refuses the batch and reports the drift.
- **Footprint.** The agent has no web interface, no public route and no
  database server: one binary, a settings file (`server_url`, `token_file`,
  `data_dir`, optional `ca_file` and `proxy`), and its queue on disk.
- **Security.** A token only reads its own monitors and only writes beats for
  them. A revoked token stops the agent at its next request. Every field of a
  batch is validated by the server as if it came from the Internet.

## Storage

SQLite in `data_dir/status-page.db`, WAL mode, `foreign_keys = ON`,
`busy_timeout = 5000`. Access through `rusqlite` (bundled SQLite) on a
dedicated writer thread fed by a channel, plus a small pool of read
connections. Schema changes are numbered migrations embedded in the binary
(`rusqlite_migration`), applied at start-up after an automatic snapshot.

| Table | Content | Retention |
|---|---|---|
| `monitor`, `monitor_notification`, `monitor_tag` | Monitor definitions | Kept |
| `heartbeat` | One row per check: `monitor_id`, `time`, `status`, `msg`, `ping_ms`, `important`, `duration_s`, `retries` | `keep_data_days`, default 180 (0 = forever) |
| `stat_minutely` / `stat_hourly` / `stat_daily` | Per bucket: `up`, `down`, `maintenance` counts, `ping_avg/min/max` | 24 h / 30 days / 365 days |
| `notification` | Channels; secret fields encrypted | Kept |
| `notification_outbox` | Pending deliveries | Until sent, 24 h max |
| `maintenance`, `maintenance_monitor`, `maintenance_page` | Windows | Kept |
| `status_page`, `status_page_domain`, `status_page_group`, `status_page_component` | Pages and their layout | Kept |
| `incident`, `incident_update`, `incident_component` | Incident communication | Kept |
| `user`, `session`, `api_key`, `audit_log` | Administration | Sessions 30 days idle, audit 365 days |
| `setting` | Instance settings (`keep_data_days`, `tls_expiry_notify_days`, …) | Kept |

Order of magnitude: 20 monitors checked every 60 s give about 29 000
heartbeats a day, about 500 MB for 180 days. `keep_data_days` bounds it.

Backups: Litestream replicates the database continuously to S3-compatible
storage (documented compose file); `status-page backup <path>` writes a
consistent snapshot with SQLite's online backup API.

Secrets stored in the database (notification URLs, tokens, SMTP passwords,
basic-auth passwords of monitors) are encrypted with AES-256-GCM using the
key read from `secret_key_file`. The API accepts them and never returns them:
it answers `"set": true`.

## Monitoring, the Uptime Kuma way

### Monitor fields (all types)

`name`, `description`, `type`, `active`, `interval` (20–86 400 s, default
60), `retry_interval` (20–86 400, default = interval), `max_retries` (0–10,
default 0), `timeout` (seconds, default 48, at most 80 % of interval),
`resend_interval` (number of consecutive down beats between reminders,
0 = never), `upside_down`, `parent` (group monitor), `tags`, notification
channels, `expiry_notification` (TLS types).

### Types in phase 1

| Type | Kuma equivalent | Specific fields |
|---|---|---|
| `http` | HTTP(s) | `url`, `method`, `headers`, `body`, `body_encoding`, `basic_auth`, `accepted_status_codes` (default `200-299`), `max_redirects` (default 10), `ignore_tls` |
| `keyword` | HTTP(s) - Keyword | `http` fields + `keyword`, `invert_keyword` |
| `json-query` | HTTP(s) - Json Query | `http` fields + `json_path` (RFC 9535 JSONPath), `json_operator` (`==`, `!=`, `<`, `<=`, `>`, `>=`, `contains`), `expected_value` |
| `dns` | DNS | `hostname`, `dns_resolve_type` (A, AAAA, CAA, CNAME, MX, NS, PTR, SOA, SRV, TXT), `dns_resolve_server` (default `1.1.1.1`), `port` (53), conditions |
| `port` | TCP Port | `hostname`, `port`, optional TLS handshake |
| `ping` | Ping | `hostname`, `packet_count` (default 1), per-packet timeout |
| `push` | Push | results posted to the API with a token of scope `push` for this monitor; down when nothing arrives within `interval` |
| `group` | Group | children through `parent`; down when a child is down |

JSON queries use the RFC 9535 standard instead of Kuma's JSONata: a
standardised, side-effect-free language with a maintained Rust
implementation. The migration guide gives the equivalent of common JSONata
expressions.

### Beat rules

Each check produces one heartbeat. Rules, in order:

1. **Maintenance**: if an active maintenance window covers the monitor, the
   status is `MAINTENANCE`, retries reset to 0, nothing is sent.
2. **Probe** with the monitor's timeout; `upside_down` swaps UP and DOWN.
3. **Retries**: a failure while `retries < max_retries` gives `PENDING`
   and `retries += 1`; the next check comes after `retry_interval`.
4. Otherwise a failure is `DOWN`; a success is `UP` and decrements `retries`.
5. **Important** heartbeat: the first beat of a monitor, and every change
   between UP, DOWN and MAINTENANCE (PENDING is never important). Important
   beats are what notifications and the outage history use.
6. **Notifications** are sent for important beats to UP or DOWN (not for the
   first beat if it is UP), and every `resend_interval` consecutive DOWN beats
   as a reminder.
7. **Certificate expiry**: TLS details are read at each check of an `http`,
   `keyword`, `json-query` or TLS `port` monitor; one notification per
   threshold of `tls_expiry_notify_days` (default 7, 14, 21) per
   certificate, remembered until the certificate changes.
8. **Statistics**: each heartbeat updates the minutely, hourly and daily
   buckets. Uptime = up / (up + down); maintenance is excluded. PENDING is
   counted the way Kuma's `uptime-calculator.js` counts it (to be checked
   against its source when task 1.4 is written; the test names the rule).
9. **Scheduling**: one tokio task per active monitor; saving a monitor
   restarts its task; at most `max_concurrent_checks` (default 64) checks run
   at the same time. After a restart every monitor checks once immediately.

### Notifications

Channel types in phase 1: webhook (JSON), Discord. Phase 4: Slack,
Telegram, ntfy, email (SMTP), Microsoft Teams, Gotify, Pushover. A channel
can be "default" (attached to new monitors). Deliveries go through the
`notification_outbox` table: retried with back-off for 24 h, never blocking
a check. Texts are short and never contain response bodies or credentials.

### Maintenance windows

Strategies of Kuma: manual, single window, recurring interval, recurring
weekdays, recurring days of month, cron + duration; each with an IANA time
zone (`jiff`, bundled tz database; `croner` for cron). A window targets
monitors and/or status pages, and is shown on those pages as a scheduled
maintenance.

## Status pages, the Statuspage way

- **Pages**: several per instance (one per client or site): slug, title,
  description, logo, favicon, colours, footer, language (FR, EN), custom
  domains, visibility (public or hidden).
- **Components**: monitors shown under a public name, grouped (collapsible
  groups), each with its current state and a 90-day uptime bar with daily
  tooltips. Component states follow Statuspage: operational, degraded
  performance, partial outage, major outage, under maintenance; mapping from
  monitor status and response time is documented and adjustable per
  component (manual override for incidents).
- **Overall banner**: "All systems operational" or the worst current
  state, with the active incident on top.
- **Incidents**: title, impact (none, minor, major, critical), affected
  components, timeline of updates (investigating, identified, monitoring,
  resolved), Markdown body (sanitised); incident history page per month.
- **Scheduled maintenances**: upcoming and in progress, from maintenance
  windows or written by hand.
- **Public API** compatible with the Atlassian Statuspage v2 shape:
  `/api/v2/summary.json`, `status.json`, `components.json`,
  `incidents.json`, `incidents/unresolved.json`,
  `scheduled-maintenances/upcoming.json`, per page (`?page=` is not used:
  the page comes from the host or the `/p/{slug}` prefix). Existing widgets
  and monitoring tools that read Statuspage pages can read ours.
- **Delivery**: served by the service itself (host → page), or deployed as
  static files on a CDN that call the public API cross-origin. Public
  responses carry `Cache-Control` for browsers and `CDN-Cache-Control:
  max-age=60` so that a CDN absorbs the load.

## API

One versioned REST API, `/api/v1`, in JSON, described by an OpenAPI 3.1
document served at `/api/v1/openapi.json`. Everything the interface does goes
through it: the interface itself (session cookie and CSRF token), scripts and
CI jobs, collection agents and custom probes (bearer tokens).

- **Resources**: `monitors`, `monitors/{id}/heartbeats`, `notifications`,
  `maintenances`, `pages`, `pages/{id}/components`, `pages/{id}/groups`,
  `incidents`, `incidents/{id}/updates`, `agents`, `tokens`, `users`,
  `settings`, `audit`.
- **Tokens**: prefix `sp_`, shown once, stored as SHA-256, with a name, an
  optional expiry date, the date of last use, and one scope:

  | Scope | Allows |
  |---|---|
  | `read` | Reading everything except secrets |
  | `write` | `read` + creating, changing and deleting monitors, notifications, maintenances, pages and incidents |
  | `admin` | Everything, users and tokens included |
  | `pages` | Incidents and maintenances of the listed pages only (for a CI job or an on-call tool) |
  | `agent` | Bound to one agent: reading the monitors assigned to it, with their secrets, and posting their heartbeats |
  | `push` | Bound to one monitor: posting its heartbeats |

- **Posting results.** `POST /api/v1/monitors/{id}/heartbeats` takes one
  result (`status`, `msg`, `ping_ms`) to which the server applies the beat
  rules: push monitors, scripts, custom probes.
  `POST /api/v1/agents/self/heartbeats` takes batches of beats already
  computed by an agent's engine.
- **Conventions**: errors as RFC 9457 `application/problem+json`; cursor
  pagination; `Idempotency-Key` accepted on every `POST`; rate limit per token
  with `RateLimit` headers; secrets write-only (`{"set": true}` on read).
- Uptime Kuma push URLs carry their token in the path; ours never do. The
  migration guide shows how to replace them.

## Administration

- **Users**: instance administrators (phase 2); per-page editors later.
  Passwords with Argon2id; optional TOTP; login rate-limited.
- **Sessions**: server-side, cookie `HttpOnly; Secure; SameSite=Strict`,
  CSRF token on every state-changing request.
- **API tokens**: see "API".
- **Audit log** of every change (who, what, when), never with secret values.
- **Interface**: server-rendered HTML (askama templates) with htmx and
  server-sent events for live status, assets embedded in the binary. No
  JavaScript build chain. Screens: dashboard (live list, filters, tags),
  monitor detail (heartbeat bar, response-time chart, uptime 24 h / 30 d /
  1 y, certificate, recent important events), monitor form per type,
  notifications, maintenances, status pages editor, incidents, users,
  API keys, settings.

## Security

All inputs validated on the server. No secret in a URL (push tokens in the
`Authorization` header). Monitor targets may be private addresses (that is
the point of monitoring), so only administrators can create monitors.
Response bodies are read up to 2 MiB and never stored. Public pages and API
never show monitor targets, messages or internal names (components have
public names). Logs never contain secrets, bodies or personal data.

## Phases

| Phase | Delivers | Production ready? |
|---|---|---|
| 1 Engine | Daemon, SQLite, scheduler, beat rules, the 8 types, heartbeats and statistics, webhook and Discord notifications, certificate expiry, `import` of monitors from a JSON file, single-container image with Litestream | No (no interface) |
| 2 Administration | Users, sessions, TOTP, API tokens and scopes, the API (`/api/v1`, OpenAPI), web interface for everything above, maintenance windows, audit log | Monitoring only |
| 3 Status pages | Pages, components, groups, incidents, scheduled maintenances, Statuspage-compatible API, page design (Statuspage structure, Cachet 3 look), custom domains, static export for a CDN | **Yes: version 1.0** |
| 4 Agents | `status-page agent`, locations, enrolment and revocation in the interface, configuration long poll, heartbeat batches, offline queue, agent-offline alerts | — |
| 5 Extensions | More monitor types and notification providers, badges, Prometheus metrics, CDN integration (cache purge on incident), import from an Uptime Kuma database | — |

Phase 1 already keeps the engine and the probes independent of the
database and of the HTTP server, so that phase 4 reuses them unchanged in the
agent.

Each phase has its own implementation plan in `docs/plans/`, written when
the phase starts. Phase 1: `docs/plans/2026-12-11-phase-1-engine.md`.
