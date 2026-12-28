# status-page: all-in-one monitoring and status pages

Design document, version 2. It replaces version 1 of this file and the
collector + JSON files + PostgreSQL design of release 0.1. Implementation
plans live in `docs/plans/`, one per phase.

## 1. Intent

A single, self-hostable Rust service that does three things well:

1. **Monitors** services the way Uptime Kuma does (own timer per monitor,
   every check kept, retries, pending, maintenance, certificate expiry) with
   Kuma's monitor types, except the heaviest ones (see 8.2).
2. **Is administered** from a web interface as complete as Kuma's, and from
   an authenticated API comparable to Cachet 3 and Atlassian Statuspage
   (incidents, maintenances, components, monitors).
3. **Publishes professional status pages**: the structure and incident
   communication of Atlassian Statuspage with the visual quality of Cachet 3.
   A static page skeleton (on a CDN or served by the tool) is filled from
   public JSON files.

**Why:** today, a team needs Uptime Kuma for monitoring and a second product
for a credible public page, and still lacks a clean way to watch private
networks. One tool, light enough for a home lab and solid enough for a
company, closes that gap. The project is public and reusable; its first
operator is TWT Cloud.

## 2. Uses

| Use | Who | What runs |
|---|---|---|
| **Self-hosted** | Home lab, company | One container: server and built-in collector on one machine. One organisation, no public sign-up. |
| **Hosted, free** | Anyone, on the operator's instance | Sign-up with an email address, quota of monitors with a minimum interval (like Uptime Robot), a page on a sub-domain of the operator. Public targets only, checked by the operator's shared collectors. |
| **Hosted, private collectors** (later, paid) | Companies | The organisation installs the collector in its network, pairs it with its account, monitors internal services, shows them on its page. |

No billing in this design: plans are quotas set by the operator.

## 3. Goals, non-goals, anti-goals

**Goals:** the three uses above from one binary; feature parity with Kuma
for monitoring and administration (minus 8.2's exclusions); status pages on
a par with Statuspage; a documented API; small footprint (self-hosted
instance with 20 monitors: under 100 MB of RAM, image under 40 MB).

**Non-goals (for now):** billing and payment; checking one monitor from
several collectors with a consensus; a real-browser monitor; per-page editor
roles; email subscriptions for page visitors (RSS and Atom are in).

**Anti-goals (failure even if it works):**
- The hosted service can be used to scan or attack private networks, or to
  flood a target through many free accounts.
- One organisation sees or changes anything of another.
- A public page or public JSON reveals a monitor's target, a message, an
  internal name, or anything not explicitly published.
- An unauthenticated request performs any action that needs rights.
- A user migrating from Kuma loses a behaviour they relied on without a
  documented replacement.

## 4. Approaches considered

- **A. Multi-organisation from the first phase, one binary (chosen by
  William on 11/12/2026).** Every row belongs to an organisation. The
  self-hosted mode is an instance with one organisation, sign-up closed and
  no quotas; the hosted mode turns on sign-up, quotas and the shared
  collector policy. Isolation is built and tested from the start.
- **B. Single organisation first, multi later.** Faster start, but every
  table, query and permission check must be reworked later, where
  cross-tenant leaks come from.
- **C. One isolated instance per customer** behind a control service.
  Strongest isolation, but a container and a database per free account does
  not fit a free tier at volume.

## 5. Architecture

```
 Cloudflare (or any CDN / the tool itself)
   static page skeleton ──fetch──► public JSON  ◄── CDN cache (60 s) ◄──┐
                                                                        │
 ┌──────────────────────────── status-page server ────────────────────────┐
 │ public router (GET only, no cookies)  /p/{page}/*.json, badges, feeds   │
 │ API router  /api/v1/*  (session + CSRF, or bearer token with scope)     │
 │ interface   /app/*  (organisation)   /platform/*  (operator)            │
 │ engine: one task per monitor of the built-in collector                  │
 │ ingestion of results from collectors (agents)                           │
 │ notification outbox, mailer, maintenance scheduler, retention           │
 │ SQLite (WAL) ── scheduled copy ──► S3-compatible storage (optional)     │
 └────────────────────────────────────────────────────────────────────────┘
        ▲ outbound HTTPS only (configuration long poll, result batches)
 status-page agent (shared collector run by the operator, or private
 collector run by an organisation in its network)
```

- **Roles:** `status-page server` and `status-page agent`, same binary, same
  repository, same image. The server includes a built-in collector
  (location `local`).
- **Modes:** setting `mode`: `self-hosted` (default) or `hosted`.
- **Stack (builder may refine):** tokio, axum, reqwest + rustls (aws-lc-rs),
  rusqlite (bundled) with numbered embedded migrations, askama templates,
  htmx and small vanilla JavaScript modules, uPlot for charts, assets
  embedded in the binary. The React administration console (section 14) is built by
  Node in CI and in the image build, then embedded too.
- **Dependency policy.** The goal is a light, fast, maintainable tool, not
  Rust for its own sake:
  - accepted: Rust crates, and C libraries compiled into the binary (SQLite
    through rusqlite, a C client such as librdkafka when it is the reference
    one), provided they are maintained and keep the static musl build;
  - in the browser only: HTML, CSS, htmx, uPlot, small JavaScript modules of our
    own and the React console in `console/`, all embedded in the binary;
  - refused: any language runtime in the image (PHP, Node.js, Python, JVM),
    a second process in the container;
  - a monitor type whose dependency noticeably grows the binary sits behind
    a Cargo feature; whether the published image enables it is decided on
    measured size in phase 5.
- **Settings file** (read before the database opens): `listen`, `data_dir`,
  `public_url`, `public_origin`, `shell_origin`, `secret_key_file`,
  `trusted_proxies`, `mode`, `log_level`, SMTP settings (password from a
  file). Everything else is stored in the database and edited in the
  interface.

## 6. Organisations, accounts and roles

- **Platform** (the operator): platform administrators manage
  organisations, plans, shared collectors, abuse reports and instance
  settings in `/platform`. In self-hosted mode the first account created
  with `status-page create-admin` is platform administrator and owner of
  the single organisation.
- **Organisation**: owns monitors, collectors, notification channels,
  maintenances, pages, incidents, tokens. Members have one role:

  | Role | Can |
  |---|---|
  | `owner` | everything, members, deletion of the organisation (at least one owner) |
  | `admin` | everything except deleting the organisation |
  | `editor` | incidents, maintenances, pages; pause and resume monitors |
  | `viewer` | read only |

- **Accounts** belong to the tool: email and password (Argon2id), email
  verification, password reset, optional TOTP with recovery codes, sessions
  (cookie `HttpOnly; Secure; SameSite=Lax`, CSRF token on every change),
  login and sign-up rate limits. An account can belong to several
  organisations. Invitations by email. OIDC sign-in can come later.
- **Plans** (hosted mode): `max_monitors`, `min_interval_s`, `max_pages`,
  `allowed_types`, `retention_days`, `private_collectors`,
  `custom_domains`, `max_channels`. Suggested free plan (operator's call):
  10 monitors, 5 minutes, 1 page, HTTP/keyword/JSON/DNS/port/ping/push/group,
  90 days.
- **Isolation rule:** every query goes through a repository that requires an
  `OrgScope`; no handler builds SQL itself; an integration test creates two
  organisations and checks every API route and page with the other's
  identifiers (404, never 403, to hide existence).
- **Privacy (hosted):** account and organisation deletion with their data,
  export of an organisation's data as JSON, no third-party tracker on public
  pages, operator legal pages linked from the footer.

## 7. Collectors

- **Location** = where a monitor runs: `local` (built-in), a **shared**
  collector (operator-run, offered to every organisation, shown by region
  such as "Paris"), or a **private** collector (owned by one organisation).
  Each monitor has exactly one location.
- **Agents call the server, never the reverse**: outbound HTTPS only, no
  port opened on either side. Pairing: an organisation (or the platform,
  for shared ones) creates a collector, gets a token of scope `agent`,
  starts `status-page agent` with it.
- **Protocol** (public API endpoints, any client can implement it):
  `GET /api/v1/agents/self/monitors` (long poll with `ETag`, 30 s),
  `POST /api/v1/agents/self/heartbeats` (batches of beats computed by the
  agent's engine, each with a UUID; idempotent).
- **Network cut:** the agent queues beats on disk (7 days or 100 MB) and
  sends them in order on reconnection; the server notifies only beats newer
  than 10 minutes and sends one "delayed results" summary.
- **Offline:** no contact for 90 s → collector offline, alert to the
  organisation (and the platform for shared ones), monitors "no data";
  public components keep their last state marked "data delayed", then
  "unknown" after 10 minutes.
- **Clock:** batches more than 60 s off the server clock are refused.
- **Shared collector target policy (hosted mode, anti-abuse):** targets are
  resolved by the collector and the connection is refused when the address
  is loopback, private (RFC 1918, ULA), link-local, CGNAT, multicast,
  reserved, documentation, or a cloud metadata address; the check is made on
  the address actually connected to, after every redirect, so DNS rebinding
  does not bypass it. Monitor types restricted by the plan (no SNMP,
  databases or SMTP on shared collectors). A per-target-host limit across the
  whole instance (default 12 checks per minute) stops many accounts from
  flooding one target. Private collectors and self-hosted instances have no
  such policy: monitoring private services is their purpose.

## 8. Monitoring

### 8.1 Monitor fields and beat rules

Fields common to every type: `name`, `description`, `type`, `active`,
`location`, `interval` (20–86 400 s, default 60, never below the plan's
minimum), `retry_interval` (default = interval), `max_retries` (0–10,
default 0), `timeout` (default 48 s, at most 80 % of the interval),
`resend_interval` (consecutive down beats between reminders, 0 = never),
`upside_down`, `parent` (group), `tags`, notification channels,
`expiry_notification` (TLS types).

Each check produces one heartbeat (`time`, `status`, `msg`, `ping_ms`,
`important`, `retries`, UUID). Rules, in order:

1. **Maintenance:** inside an active window the status is `MAINTENANCE`,
   retries reset, nothing is sent.
2. **Probe** with the monitor's timeout; `upside_down` swaps UP and DOWN.
3. **Retries:** a failure while `retries < max_retries` gives `PENDING`,
   `retries += 1`, next check after `retry_interval`.
4. Otherwise a failure is `DOWN` (next check after `retry_interval`); a
   success is `UP` and decrements `retries`.
5. **Important** beat: the first one, and every change between UP, DOWN and
   MAINTENANCE (PENDING never is).
6. **Notifications** on important beats to DOWN or UP (not a first UP), and
   a reminder every `resend_interval` consecutive DOWN beats.
7. **Certificate expiry:** TLS details read during checks; one
   notification per threshold of `tls_expiry_notify_days` (default 7, 14,
   21) per certificate fingerprint.
8. **Statistics:** minutely (24 h), hourly (30 days) and daily (365 days)
   buckets with up, down, maintenance counts and ping average, minimum and
   maximum. Uptime = up / (up + down); PENDING is counted as Kuma's
   `uptime-calculator.js` counts it (checked against its source in phase 1).
9. **Scheduling:** one task per active monitor; saving restarts it; a global
   cap on concurrent checks (default 64); after a restart each monitor checks
   once at once, then follows its interval (no burst after a pause).
10. **Groups:** a group's status comes from its children: DOWN if one is
    DOWN, PENDING if one is PENDING, MAINTENANCE if all are, UP otherwise;
    groups nest up to 5 levels. A group is how several checks (ping IPv4,
    ping IPv6, DNS, LDAP of a domain controller) make one service.

Retention: heartbeats kept `retention_days` (self-hosted default 180,
hosted from the plan), deleted in batches.

### 8.2 Monitor types

| Type | Kuma name | Phase | Notes |
|---|---|---|---|
| `http`, `keyword`, `json-query` | HTTP(s), Keyword, Json Query | 1 | JSONPath (RFC 9535) instead of JSONata; method, headers, body, basic auth, accepted codes, redirects, ignore TLS |
| `dns` | DNS | 1 | record types A, AAAA, CAA, CNAME, MX, NS, PTR, SOA, SRV, TXT; resolver and port; conditions |
| `port` | TCP Port | 1 | optional TLS handshake and certificate expiry |
| `ping` | Ping | 1 | unprivileged ICMP, IPv4 and IPv6 |
| `push` | Push | 1 | results posted to the API with a `push` token |
| `group` | Group | 1 | see rule 10 |
| `snmp` | SNMP | 5 | v1, v2c, v3 (auth and privacy); OID value with a condition |
| `mysql`, `postgres`, `sqlserver`, `mongodb`, `redis` | MySQL/MariaDB, PostgreSQL, SQL Server, MongoDB, Redis | 5 | connect, authenticate, optional read-only query; drivers per the dependency policy (section 5) |
| `smtp` | SMTP | 5 | banner, optional STARTTLS and certificate |
| `grpc-keyword` | gRPC(s) - Keyword | 5 | |
| `mqtt`, `rabbitmq`, `kafka-producer` | MQTT, RabbitMQ, Kafka Producer | 5 | |
| `radius`, `sip-options`, `websocket-upgrade` | RADIUS, SIP Options, WebSocket Upgrade | 5 | |
| — | HTTP and SOCKS proxies per monitor | 5 | Kuma's "Proxies" setting |
| `game-server` | GameDig, Steam | 7 | Minecraft Java and Source (A2S) queries, other protocols on demand |
| `docker` | Docker Container | 7 | a read-only proxy, or a socket declared by the operator |
| `tailscale-ping` | Tailscale Ping | 7 | through the `tailscaled` socket declared by the operator, without the `tailscale` command |
| `globalping` | Globalping | 7 | ping, HTTP and DNS from one public probe; depends on an external service |
| — | Real browser | not planned | needs Chromium, too heavy |

Every type is a variant of one `Kind` enum with its own module; adding one
never touches the others.

### 8.3 Notifications

Channels per organisation (secrets encrypted with the instance key, never
returned). Phase 1: webhook, Discord. Phase 2: email (the mailer exists for
accounts), Slack, Microsoft Teams, Telegram, ntfy. Phase 7: Gotify,
Pushover, Matrix, Google Chat, Mattermost and others on demand. Deliveries
through an outbox: retried with back-off for 24 h, never blocking a check.
Texts are short and never contain response bodies or credentials. A channel
can be the organisation's default.

### 8.4 Maintenance

Kuma's strategies (manual, single, recurring interval, recurring weekdays,
recurring days of month, cron + duration) with an IANA time zone; targets
are monitors, groups or whole pages. The API can start and end a manual
maintenance (`POST /api/v1/maintenances/{id}/start`, `/end`) or create a
"maintenance now for N minutes" on a monitor or group, so that a planned
intervention never raises an outage. Maintenances shown on pages as
scheduled or in progress.

## 9. Status pages

### 9.1 Content

- **Page:** slug, title, description, logo, favicon, colours, language
  (French, English), footer links, visibility (public, or unlisted: reachable
  by its address but not indexed). Self-hosted: any number of pages and
  domains (behind the operator's reverse proxy). Hosted: a sub-domain
  `{slug}.{hosted_domain}`, and custom domains through a CNAME (9.3).
- **Components:** a monitor or a group published under a public name and
  description, inside collapsible component groups. Component state as in
  Statuspage: operational, degraded performance, partial outage, major
  outage, under maintenance. Automatic from the monitor (DOWN → major
  outage; PENDING → degraded performance; MAINTENANCE → under maintenance;
  a group with some children down → partial outage; response time above a
  per-component threshold → degraded performance), and overridable by hand
  or by the API during an incident.
- **Overall banner:** "All systems operational" or the worst state, with
  active incidents and maintenances on top.
- **90-day bars** per component with daily tooltips (uptime, outage
  minutes, incidents of the day).
- **Incidents:** title, impact (none, minor, major, critical), affected
  components and their state, timeline of updates (investigating,
  identified, monitoring, resolved) in sanitised Markdown; templates;
  monthly incident history page; automatic messages when a published
  component goes down or slows down: a draft, a publication after a delay
  or at once, chosen per page and per component.
- **Scheduled maintenances** from 8.4.
- **Subscriptions:** RSS and Atom feeds of incidents and maintenances.
- **Embeds:** badges (SVG: status, uptime, response time) and a small
  status widget script for a site footer (coloured dot and text).
- **Quality:** responsive, dark mode, WCAG 2.2 AA, no third-party request,
  no cookie.

### 9.2 Delivery: static skeleton and public JSON

- The **skeleton** is a set of static files (HTML, CSS, JS, fonts), the same
  for every page and every visitor. It finds its page from the host name (or
  a `/p/{slug}` path in self-hosted mode) and fetches public JSON. It can be
  deployed on Cloudflare Pages (one deployment for every page of an
  instance) or served by the tool. The
  [external page plan](../plans/2026-12-16-external-status-shell.md)
  specifies how to export it and host it on another origin.
- **Public JSON** (read only, no token, no cookie), per page:
  `/p/{slug}/summary.json` (page, components, groups, active incidents and
  maintenances: the shape of Statuspage's `summary.json`), `history.json`
  (90 days), `incidents.json` (paginated history), and per published
  component or group `/p/{slug}/components/{id}.json` (state, label,
  colour) for embeds. Responses carry `Cache-Control` for browsers and
  `CDN-Cache-Control: max-age=60` (300 for history).
- **Fallback:** every minute, and at once when an incident changes, the
  server uploads the public JSON of each page to S3-compatible storage
  (`snapshot` setting, optional). When the server does not answer, the
  skeleton reads the snapshot and shows "data delayed since …".

### 9.3 Custom domains (CNAME, the Shopify way)

An organisation serves its page on its own name, for example
`status.example.com`, with one DNS record and no server of its own.

1. In the page settings, the organisation adds `status.example.com`. The
   tool shows two records to create at its DNS provider: a `CNAME` to the
   instance's target (`pages.{hosted_domain}`) and a `TXT`
   `_status-page.status.example.com` holding a random token that ties the
   domain to this organisation.
2. The tool checks the `TXT` record, then registers the host name with the
   **domain provider** of the instance and waits until the provider reports
   the name and its TLS certificate as active. Until then the domain shows
   "pending" in the interface and serves nothing.
3. Requests arriving with that host name are mapped to the page; any host
   name not active for a page gets the same generic `404`.
4. Removing the domain, deleting the page or suspending the organisation
   unregisters the host name at once, so a forgotten `CNAME` never serves
   anything (no dangling-domain takeover).

Domain providers (one per instance). `reverse-proxy` is built, by the
[custom domains plan](../plans/2026-12-25-custom-domains.md); `cloudflare-saas`
is not:

- **`cloudflare-saas`** (hosted mode): Cloudflare for SaaS custom
  hostnames, created and deleted through the Cloudflare API with a token
  limited to that zone. Free, Pro and Business plans include 100 host names,
  then USD 0.10 per host name per month (Cloudflare documentation,
  December 2026). The origin behind the fallback host name is either the
  status-page server itself (through a tunnel, with the skeleton cached at
  the edge) or a Worker serving the skeleton as static assets; a spike in
  phase 6 chooses, the goal being no per-request cost.
- **`reverse-proxy`** (self-hosted): the operator's reverse proxy terminates
  TLS; the tool exposes an "is this host allowed?" endpoint for on-demand
  certificate issuance (Caddy's `ask`), answering yes only for active
  domains.

### 9.4 Public surface security

- A separate router, `GET` and `HEAD` only, never reads cookies, sends
  `Access-Control-Allow-Origin: *` without credentials, `Content-Security-Policy`
  on HTML.
- It serves only what is published: components marked public on a public or
  unlisted page; never a monitor target, message, internal name, tag or
  identifier other than the component's public id.
- Unknown and unpublished things answer the same `404`.
- A test lists every route of the application and fails if a route outside
  the public router answers anything but `401`/`404` without a session or
  token, and if a public response contains a field outside an allow-list.
- Rate limiting per client address on the public router (the CDN absorbs
  normal traffic).

## 10. Authenticated API

`/api/v1`, JSON, described by OpenAPI 3.1 at `/api/v1/openapi.json`. The
interface, scripts, CI jobs, agents and home-made probes use the same
endpoints.

- **Resources:** `monitors` (with `pause`, `resume`), `monitors/{id}/heartbeats`,
  `monitors/{id}/stats`, `notifications`, `maintenances` (with `start`,
  `end`), `pages`, `pages/{id}/components`, `pages/{id}/groups`,
  `incidents`, `incidents/{id}/updates`, `collectors`, `tokens`, `members`,
  `organisation`; platform endpoints under `/api/v1/platform/*`.
- **Tokens:** prefix `sp_`, shown once, stored as SHA-256, bound to one
  organisation (or the platform), with a name, optional expiry, last use and
  one scope: `read`, `write`, `admin`, `pages` (incidents and maintenances
  of listed pages), `agent` (one collector), `push` (one monitor).
- **Posting results:** `POST /api/v1/monitors/{id}/heartbeats` (one result,
  the server applies the rules) and the agent batch endpoint of 7.
- **Conventions:** RFC 9457 errors, cursor pagination, `Idempotency-Key`,
  rate limits per token with `RateLimit` headers, write-only secrets
  (`{"set": true}`), every change in the organisation's audit log.

## 11. Administration interface

**Organisation (`/app`)**, modelled on Kuma's screens:
- dashboard: live list (server-sent events) with filters, tags, search,
  status counts, bulk pause/resume;
- monitor detail: recent checks, response-time chart (24 h, 7 d, 30 d,
  1 y), certificate, important events, clone. The measurement table shows
  periods covered by the monitor's age, or the measurements since creation
  for monitors under 24 hours old. Its interval view shows recorded checks,
  newest interval first, with 50 intervals per page;
- monitor form adapted to each type, with a "test now" button. Addresses
  entered without a scheme use HTTPS for HTTP, keyword and JSONPath probes
  and WSS for WebSocket probes;
- notifications, maintenances (calendar view), collectors (pairing,
  status, version), pages (editor with live preview), incidents (timeline
  editor, templates), members and invitations, tokens, audit log, settings,
  usage against the plan.

The interface exists in French and English from phase 2 (one message
catalogue, language chosen per user), and shows times in the user's time
zone.

**Platform (`/platform`):** organisations (search, plan, suspend, delete),
plans, users, shared collectors, abuse reports (from a "report this page"
link on hosted pages), instance settings, health (database size, queue
lengths, collectors).

## 12. Storage and operations

- SQLite (WAL) with one writer and a pool of readers; numbered migrations
  embedded in the binary, a snapshot before each migration; every table
  except platform ones carries `org_id`. Expected to serve a hosted instance
  of several thousand monitors; a PostgreSQL backend is not planned and
  would be decided on measurements.
- Backups built in, no Litestream: `status-page backup <path>` (SQLite
  online backup) and, when S3-compatible storage is configured, a copy of
  the database taken on a schedule (default every hour), compressed and
  uploaded, keeping a configurable number of copies (default 48), with
  `status-page restore` to bring one back. Credentials come from files or
  the environment, never from the database. Arrives in phase 3 with 1.0.
- Secrets in the database sealed with AES-256-GCM (instance key from a
  file).
- `/healthz`, structured logs without secrets or personal data, optional
  Prometheus metrics for the platform.
- Upgrades: one image tag per release, migrations forward only, release
  notes list breaking changes.

## 13. Phases

| Phase | Delivers | Outcome |
|---|---|---|
| 1 Engine | Data model with organisations, built-in collector, beat rules, phase 1 types, heartbeats and statistics, webhook and Discord, certificate expiry, push endpoint, import from a file | Headless monitoring |
| 2 Administration | Accounts, organisations, roles, tokens, the API, the interface (organisation side), maintenances, mailer, more channels | Replaces Kuma for monitoring |
| 3 Status pages | Pages, components, incidents, public JSON, skeleton, badges and widget, feeds, snapshot fallback, scheduled copy of the database to S3 | **1.0**, self-hosted |
| 4 Collectors | Agents, private and shared collectors, pairing, offline queue | Private networks |
| 5 More monitors | SNMP, databases, SMTP, gRPC, MQTT, RabbitMQ, Kafka, RADIUS, SIP, WebSocket | Enterprise coverage |
| 6 Hosted mode | Sign-up, plans and quotas, platform interface, shared collector policy, abuse handling, privacy tools, custom domains by CNAME (9.3) | Free hosted service |
| 7 Extensions | More channels, Docker, game servers, Tailscale, Globalping, OIDC, import from a Kuma database | — |

Phases 1–3 can overlap once phase 1's data model is merged. Each phase gets
its implementation plan before it starts; interface phases (2, 3) start with
mockups validated by William.

## 14. Calls made in this design (to check)

These were not decided by William; each can be changed before the plans:

- Interface and public pages in French and English from the start.
- Automatic incident *draft* when a published component goes down. Changed
  on 2026-12-27: each page can also publish it without a person, see
  [the plan](../plans/2026-12-27-automatic-incident-messages.md).
- Component state mapping of 9.1, including "degraded performance" from a
  response-time threshold.
- Retention defaults (180 days self-hosted) and the suggested free plan.
- Per-target-host limit of 12 checks a minute on shared collectors.
- Footprint targets (under 100 MB of RAM for 20 monitors, image under
  40 MB).
- Phase order: collectors (4) before the extra monitor types (5), which
  mostly need private collectors; hosted mode (6) after both.
- SQLite only; a PostgreSQL backend decided later on measurements.
- Custom domains: CNAME plus a `TXT` ownership record, Cloudflare for SaaS
  as the hosted provider, in phase 6.
- Server-rendered interface (askama, htmx, small JS modules). Changed on
  2026-12-24: a React console, approved as a mockup, is added under `/console/`
  beside it, opt-in until it covers every function
  ([plan](../plans/2026-12-24-admin-console.md)). The public status page and
  the image's lack of a JavaScript runtime do not change.

## 15. Left to the builder

Database schema details, crate choices beyond those named, internal module
layout, exact JSON field names (consistent with Statuspage where a
Statuspage equivalent exists), visual design within section 9 (validated on
mockups).
