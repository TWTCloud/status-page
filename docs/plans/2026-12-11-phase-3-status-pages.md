# Phase 3: public status pages, implementation plan

> **For agentic workers:** one implementation pull request per task group.
> Read [the specification](../design/all-in-one.md), especially sections 5,
> 9, 10, 12, 13 and 14, and the global constraints below. The
> [Phase 1 plan](2026-12-11-phase-1-engine.md) defines the engine interfaces.
> The [mockups](../mockups/status/index.html) are the review surface for
> William's approval before work on the production presentation begins.

**Goal:** ship self-hosted public status pages for 1.0, with published
components, 90-day uptime, incident timelines, announced maintenance,
embeds, feeds, an offline snapshot and scheduled database backups with a
tested restore.

**Architecture:** authenticated commands write through scoped repositories.
A separate read-only router resolves a published page, builds an allow-listed
public projection, and serves JSON, badges and feeds. The same static assets
can run from the binary or a CDN and read a fallback projection when the
live service fails. Public snapshots and private database backups use
separate storage and access policies.

**Tech stack:** tokio, axum, serde, SQLite/WAL through rusqlite, static
HTML/CSS/JavaScript with browser APIs, and the existing reqwest/rustls
stack. Reuse the Phase 2 API types and middleware. Choose maintained
Markdown, XML, compression and S3 signing support within the dependency
policy and verify the static musl build. A Rust integration test validates
the public contract against JSON Schema Draft 2020-12.

**Spec:** [all-in-one design](../design/all-in-one.md), sections 5, 6, 8.4,
9, 10, 12–14. Phase 6 owns custom-domain registration, DNS verification,
hosted quotas and the operator UI.

## Global constraints

- Keep the single non-root binary and the Phase 1 build and test gates. Use
  only native browser APIs on the public skeleton. Assets, including any
  page branding images, come from the page origin. Public requests carry
  no credentials and the public router issues no cookies.
- Reuse Phase 1 G1's `Settings`, `Store::{open,read,write}`,
  `OrgScope` and monitor repository. Each tenant-owned row has `org_id`
  and an organisation-leading index. Composite references keep page,
  group, monitor and event ownership consistent in the database; route
  handlers issue no SQL. Read `heartbeat` and `stat_daily` through scoped
  projection queries in the store, using the existing `Beat`, `Status`
  and bucket semantics. No Phase 1 signature or engine behavior changes.
- Tenant context comes from authentication on management routes and from
  a trusted host/path binding on public routes. Self-hosted published pages
  have globally unique slugs on the instance path origin. A dedicated
  bound host serves only its mapped page; a conflicting slug or nested
  resource resolves to the same 404 as a missing resource. Unknown
  forwarded hosts confer no authority.
- All public serializers use explicit DTO allow-lists, including nested
  fields. Use independent, stable public identifiers for page, component,
  group, event and update. Public copy is explicitly authored. Code never
  derives it from a probe, raw heartbeat, account or internal monitor
  metadata. UTC Unix seconds remain the storage representation; public
  timestamps use RFC 3339 UTC.
- Apply §9.4 to HTML, JSON, badges, widgets, feeds and fallbacks. Public
  routes use GET/HEAD, rate-limit by trusted client address, allow
  noncredentialed CORS, and send a restrictive CSP on HTML. Apply
  `X-Robots-Tag: noindex, nofollow` to unlisted pages and derivatives.
  Keep authorization and publication checks ahead of validators/cache hits.
  Add no public mutation or subscriber registration.
- Keep task ownership disjoint. Only P3-I modifies shared registration
  files and allocates numbered migrations against the actual merged
  migration list. Earlier groups use their own test harnesses and fake
  ports where an upstream implementation has yet to land. They can develop
  against G1 storage with seeded Phase 1 data even while the engine is
  being built. Full integration is verified against the merged Phase 1
  engine and Phase 2 authentication and maintenance contracts.
- Run Rust integration, image, concurrent-write backup and browser
  acceptance suites on authorized GitHub Actions runners. Validate
  documentation and use a lightweight static preview during mockup review.
  A 1.0 release follows the normal release process.

## Review focus

1. Anonymous GET and HEAD return published JSON without a token, cookies
   or side effects. Default summary, detail, embeds and feeds use
   `Cache-Control: public, max-age=0, s-maxage=60` and
   `CDN-Cache-Control: max-age=60`; history uses 300 s for shared caches.
   Errors, private responses and failed bindings are `no-store`. HEAD
   matches GET headers with no body. [3.4: `anonymous_json_and_cache_headers`]
2. Targets, beat messages, hidden monitor names, internal IDs and tags
   never appear in JSON, HTML, XML, SVG or copied snapshots. Untrusted copy
   remains inert in each output context. [3.4: `projection_has_only_public_fields`;
   3.5: `public_copy_renders_as_text`; 3.6: `embed_and_feed_escape_public_copy`;
   3.7: `snapshot_contains_only_public_bytes`]
3. A cross-tenant resource or binding mismatch, a suspended tenant, a
   draft or an unpublished page is indistinguishable from a missing
   resource (404), including conditional requests and cached derivatives.
   Anonymous API writes cannot change storage, even when a cookie, token
   scope or CSRF check fails. [3.2: `foreign_page_references_are_404`;
   3.3: `incident_writes_require_scope_and_csrf`; 3.4:
   `public_not_found_is_uniform`; 3.7: `revoked_snapshot_is_unreachable`;
   3.9: `anonymous_route_inventory_is_denied_by_default`]
4. Draft creation is enabled by default. An automatic draft stays private
   until a human confirms it. Retries and repeated DOWN beats do not
   multiply drafts. [3.3:
   `automatic_draft_requires_confirmation`]
5. A frozen snapshot shows its timestamp and expires at 24 hours. A failed
   backup or restore preserves the last good database and copies. [3.7:
   `fallback_only_on_origin_failure`, `snapshot_expires_at_24_hours`; 3.8:
   `failed_upload_keeps_verified_copies`, `restore_failure_preserves_database`]

## Order and parallel work

| Group (pull request) | Tasks | After | Owns (paths and responsibility) |
|---|---|---|---|
| P3-A | 3.1 | — | `docs/mockups/status/data/{status.schema,example,component,group}.json`, `tests/public_contract.rs`, `Cargo.toml` and `Cargo.lock` for the dev-dependency; wire contract and fixtures |
| P3-B | 3.2 | Phase 1 G1 | `src/store/pages/`, `src/http/manage_pages.rs`, `tests/phase3_pages.rs`; page and component management |
| P3-C | 3.3 | Phase 1 G1 | `src/store/incidents/`, `src/http/manage_incidents.rs`, `tests/phase3_incidents.rs`; incidents and maintenance publication |
| P3-D | 3.4 | Phase 1 G1, P3-A | `src/public_json/`, `src/store/public_status.rs`, `tests/phase3_public_json.rs`; publication gate and JSON projection |
| P3-E | 3.5 | P3-A | `web/public-status/`, `tests/phase3_skeleton/`; static skeleton, including widget client and fallback UI |
| P3-F | 3.6 | P3-A | `src/public_extras/`, `tests/phase3_embeds_feeds.rs`; small state endpoint, SVG and feeds |
| P3-G | 3.7 | P3-A | `src/public_snapshot/`, `tests/phase3_snapshot.rs`; revocable frozen public projection |
| P3-H | 3.8 | Phase 1 G1 | `src/backup/`, `tests/phase3_backup.rs`, `docs/operations/phase3-backups.md`; private copies and restore |
| P3-I | 3.9 | P3-B–H, Phase 1 G3, Phase 2 auth + maintenance | `src/{main,lib,settings}.rs`, module registration, numbered migrations, OpenAPI registration, `tests/phase3_acceptance.rs`; wiring and acceptance |

The mockups supply P3-A's proposed schema and fixtures. P3-A adds the
Rust contract test.
Once the contract is agreed, P3-E, P3-F and P3-G can develop against its
fixtures without waiting for G1 or a running server. P3-B, P3-C and P3-D can
start from G1 while Phase 2 is in progress. P3-C uses a fake maintenance
provider and a seeded beat source during development. P3-D publishes the
consumer ports in 3.4 with P3-A agreed shapes, so P3-F and P3-G can test
against fakes independently. The final integration binds these ports, uses
real Phase 2 middleware and verifies Phase 1 data has the planned shape.

---

### Task 3.1: public JSON contract

**Files:** `docs/mockups/status/data/status.schema.json`, the combined
fixture and two standalone embed fixtures in `data/` (the detail example
is derived from an event). Add `tests/public_contract.rs` and update
`Cargo.toml` and `Cargo.lock` for the validator.

**Test dependency:** add
`jsonschema = { version = "0.65.0", default-features = false }` under
`[dev-dependencies]`. Its declared MSRV is Rust 1.85.0, within the
repository's Rust 1.89 minimum. The fixture uses local fragment references
and standard formats. Disabling default features keeps HTTP and file
resolution and their TLS dependencies out of the validator. Use the
existing `cargo test --locked` CI step and verify the test on the Linux
musl runner with
`cargo test --locked --target x86_64-unknown-linux-musl --test public_contract`.

**Interfaces (produces):**

| GET / HEAD under `/p/{slug}/` | Schema definition | Contract |
|---|---|---|
| `summary.json` | `summary` | `page`, `status`, ordered `components`, active `incidents`, and upcoming or in-progress `scheduled_maintenances` |
| `history.json` | `history` | One ordered series per published leaf component, exactly 90 UTC dates ending on the date of `page.updated_at` |
| `incidents.json?month=YYYY-MM&cursor=…` | `incident_list` | Resolved incidents and completed maintenances, combined cursor; month optional |
| `incidents/{id}.json` | `incident_detail` | `page` and one published `incident`, including maintenance where applicable |
| `components/{id}.json` | `embed_state` | One component or group, with state, localized label, color and nullable metrics |

Use Statuspage names where equivalent, including `page.name`, `group`,
`group_id`, `incident_updates`, `display_at` and `scheduled_for`.
Groups are flagged entries in `components`. `unknown`, freshness and
daily history are extensions. Keep the fixture wrapper out of HTTP
responses. Stable paging uses publication-independent event time and a
public-ID tie breaker, with the cursor bound to page and month. In v1, public
timeline bodies are plain text rendered from stored, sanitized Markdown.
The authenticated API retains the authored Markdown for editing.
Dates, references, ordering and publication rules also have semantic tests.

- [ ] **Step 1:** implement the four assertions below in
  `tests/public_contract.rs`. Select Draft 2020-12 and enable format
  validation explicitly for dates, timestamps and URIs.
  - `test_example_matches_public_schema`: validate the schema against
    its meta-schema and validate the combined example. Check that the
    banner variants cover the five specified indicators.
  - `test_endpoint_examples_match_their_definitions`: validate summary,
    history, archive, each event detail and both embeds against their
    respective definitions. Check that page metadata agrees across
    documents, the embeds match the summary's component and group
    identities, names, states and freshness, and each incident or
    maintenance points to published components by ID and name. Verify
    that each timeline is newest first and its latest update matches
    the event status.
  - `test_internal_fields_are_rejected`: add an internal target, tenant
    ID, monitor ID, monitor name, beat message or tag field to a component
    and an internal author ID to an update. Each mutated payload fails
    validation.
  - `test_history_has_90_consecutive_days_and_public_references`: assert
    unique component IDs, valid parent group references, and one series
    per published leaf. Check 90 consecutive UTC dates ending on the date
    of the history timestamp. Each daily event resolves by ID and name
    to an event in the summary or archive and affects the series component.
- [ ] **Step 2:** run the Rust tests in CI and confirm the musl check.
  Approve field names and documented extensions. Keep the
  checked-in fixtures as the examples for producer and consumer tests.

### Task 3.2: pages, groups and components

**Files:** `src/store/pages/{mod.rs,repo.rs,schema.sql}`,
`src/http/manage_pages.rs`, `tests/phase3_pages.rs`.

**Interfaces (produces):** `PageRepo` scoped create, list, get, update,
publish, unpublish and delete; scoped group/component CRUD, reorder and
override commands. Expose `/api/v1/pages` and nested `components` and
`groups`. A page has a distinct lifecycle (`draft`, `published`) and
visibility (`public`, `unlisted`). A component has a separate public
name, description, position and publication flag, and refers to a monitor
or monitor group through G1's monitor repository. Presentation groups
organize components independently of the monitor hierarchy. Manage branding,
locale and footer links through public-safe fields.

Restrict writes to permitted Phase 2 roles/scopes, audit writes, validate
references in the same scope and transaction, and recheck when publishing.
Delete or unpublish related projections on change, including affected
component references. Public series and group status use published members
only. A published component that intentionally represents a monitor group
may expose its aggregate state; its private child names, IDs and raw
results never appear.

- [ ] **Step 1:** `foreign_page_references_are_404` (two organisations;
  foreign page, group, monitor and component IDs fail without mutation);
  `draft_visibility_is_independent_of_unlisted`;
  `page_publish_requires_public_names`;
  `component_reorder_and_override_are_atomic` (rollback preserves original
  order/state); `hidden_members_are_absent_from_display_group`.
- [ ] **Steps 2–5:** fail, implement, pass, commit; open P3-B.

### Task 3.3: incidents, updates and announced maintenance

**Files:** `src/store/incidents/` (repository, schema, draft worker,
templates and published maintenance adapter), `src/http/manage_incidents.rs`,
`tests/phase3_incidents.rs`.

**Interfaces (consumes):** `OrgScope`, Phase 1 `Beat` and `Status`,
Phase 2 permissions, audit and maintenance scheduler. **Produces:**
scoped incident create, update, publish, resolve and timeline commands at
`/api/v1/incidents` and `/api/v1/incidents/{id}/updates`, with explicit
`publish` and `resolve` actions. Announce windows via the existing
`/api/v1/maintenances` resource, reusing its start/end and recurrence
semantics. A published occurrence has dedicated public copy and a stable
public ID. The internal maintenance rule or recurrence setup remains private.

Validate incident transitions, impact, update body and affected components.
Support organisation-scoped reusable draft templates. Link any incident
override to its incident and clear it atomically at resolution without
clearing an operator override. Writes follow scoped bearer or session + CSRF,
audit and `Idempotency-Key` conventions. Automatic drafts are enabled by
default. A bounded observer reconciles committed DOWN episodes using scoped
important beats and a durable deduplication key per page/component/episode.
Only explicit, authenticated human confirmation publishes a draft. The
observer reads committed beats through the scoped repository.
An incident publication/update invalidates and refreshes the public snapshot
after commit.

- [ ] **Step 1:** `incident_writes_require_scope_and_csrf` (anonymous,
  viewer, wrong page scope and missing CSRF leave rows unchanged);
  `automatic_draft_requires_confirmation` (default configuration creates
  one invisible draft even on replay and restart, an authorized manual
  publish makes it visible);
  `resolve_clears_only_its_override`; `incident_write_retry_is_idempotent`;
  `maintenance_occurrence_matches_phase2_window` (including recurrence
  over DST); `incident_publication_has_no_private_markdown`.
- [ ] **Steps 2–5:** fail, implement, pass, commit; open P3-C.

### Task 3.4: public path, scope and projection

**Files:** `src/public_json/` (DTOs, policy, resolvers and JSON handlers),
`src/store/public_status.rs`, `tests/phase3_public_json.rs`.

**Interfaces (produces):** `resolve_page(host, slug) -> PublishedPage`
(an opaque authorization capability with a publication revision), plus
`summary`, `history`, `incident_list`, `incident_detail` and
`embed_state` reads taking that capability. Use a scoped read transaction
per projection so revision, component membership and data agree. P3-F
consumes the state read and a bounded published incident/maintenance update
iterator; P3-G consumes the same serializers and publication revision.
Pass ports to consumers at integration; the store adapter owns SQL.
Resolution is the only public entry that derives a scope from a trusted
binding. A fresh gate applies on cache reads and HEAD as on GET.

Project automatic state from `Status` and optional explicit public latency
thresholds. A published monitor group with some children DOWN maps to
partial outage, all DOWN to major; exclusive effective maintenance maps
to under maintenance. Explicit incident/operator overrides win over
automatic state (operator override takes precedence). Indicator precedence
is critical, major, minor, maintenance, unknown, none. An announced future
window leaves the current banner unchanged. No usable data is unknown;
when collectors arrive, retain last known state with `data_delayed` and
switch to unknown after the specified 10 minutes. A draft can never supply
a public override.

Use `stat_daily` and its up/down counts for weighted uptime, including the
Phase 1 interpretation of PENDING; buckets with no denominator are null.
Derive outage minutes from observed DOWN intervals in scoped beat history,
clipped to the UTC day and ending at recovery, maintenance, a data gap or
the projection time. Do not extrapolate uncovered time. Return null if
retention prevents a defensible estimate. Link only published public events
that overlap that component and day. Keep history useful if recent beats
have expired but daily statistics are still available.

- [ ] **Step 1:** `anonymous_json_and_cache_headers` (GET/HEAD, no cookie
  or auth, correct default directives, CORS and no body for HEAD);
  `projection_has_only_public_fields` (seed private canaries and check
  export plus nested allow-lists); `public_not_found_is_uniform`
  (wrong tenant/host, component, unpublished/suspended, stale ETag);
  `history_uses_utc_boundaries_and_retained_statistics` (90 exact dates,
  clips intervals, preserves null gaps and recomputes weighted rate);
  `banner_state_precedence_and_future_maintenance`;
  `incident_paging_is_stable_at_equal_timestamps`;
  `unlisted_stays_out_of_index`; `public_client_rate_limit_is_enforced`.
- [ ] **Steps 2–5:** fail, implement, pass, commit; open P3-D.

### Task 3.5: static skeleton

**Files:** `web/public-status/`, `tests/phase3_skeleton/`. Use the
[reviewed mockups](../mockups/status/index.html) as the starting point.

**Interfaces (consumes):** only P3-A's JSON and relative route conventions.
Resolve the self-hosted path or use same-origin host routing. Load summary
and history together, and isolate a history-only failure from the summary.
Use the detail route for direct links. Filter the archive by UTC date and
use month and cursor parameters for paging.
Show the global status banner first, then active incidents and scheduled
maintenance, then collapsible component groups with 90 UTC days and
individually inspectable tooltips. Include RSS/Atom links, a loading state,
a retryable error and an explicitly dated frozen copy that expires at
24 hours. Make charts keyboard and touch operable and convey status without
relying on color. Localize the public interface in French and English.
Use inert text insertion and safe links.

- [ ] **Step 1:** `skeleton_renders_contract_fixture_without_third_parties`;
  `daily_tooltip_is_available_by_pointer_and_keyboard`;
  `timeline_deep_link_and_archive_paging`;
  `public_copy_renders_as_text` (markup stays inert);
  `summary_survives_history_failure`;
  `loading_failure_and_frozen_copy_are_distinct`;
  `frozen_copy_switches_to_unavailable_at_24_hours`;
  `mobile_dark_and_zoom_have_no_horizontal_overflow`.
- [ ] **Steps 2–5:** fail, implement, pass, commit; open P3-E.

### Task 3.6: badges, footer widget and feeds

**Files:** `src/public_extras/`, `tests/phase3_embeds_feeds.rs`.

**Interfaces (consumes):** P3-A `embed_state` format and P3-D projection
ports. GET/HEAD `components/{id}.json` resolves either a public leaf or
group and returns a small JSON view. GET/HEAD
`components/{id}/badge/{status|uptime|response-time}.svg` derives SVG from
that same view and displays unavailable metrics explicitly. Group metrics
are null until an aggregation policy is agreed. The P3-E footer widget
fetches only the small state document with credentials omitted, pairs
text with a colored dot and links to the status page. Serve RSS 2.0 at
`rss.xml` and Atom at `atom.xml`; use stable entry IDs, UTC times, scoped
canonical links and escaped public text from published event updates.

- [ ] **Step 1:** `embed_matches_summary_for_components_and_groups`;
  `widget_fetches_only_small_state` (widget network check in P3-E);
  `embed_and_feed_escape_public_copy` (parse the XML and assert no active
  elements or references); `rss_and_atom_have_stable_entry_ids`;
  `feeds_include_published_incidents_and_maintenance_only`;
  `embed_has_same_gate_and_cache_as_summary`.
- [ ] **Steps 2–5:** fail, implement, pass, commit; open P3-F.

### Task 3.7: frozen public fallback

**Files:** `src/public_snapshot/`, `tests/phase3_snapshot.rs`.

**Interfaces (consumes):** P3-A payload schemas and P3-D public projection
port. **Produces:** `publish_revision(page, revision, documents)` and
revocable same-origin fallback reads under `/p/{slug}/snapshot/`. Optional
`snapshot` storage writes a coherent set of public documents every minute
and refreshes immediately after public incidents change. Write a new
immutable generation, then atomically switch its manifest. Record the UTC
generation timestamp in the manifest and preserve the tenant binding when
resolving it. Display the snapshot timestamp prominently. The gateway and
the skeleton enforce a 24-hour limit from that timestamp. At expiry, the
skeleton replaces the frozen status with the data-unavailable view, including
on a page left open across the deadline.

Keep the S3 bucket private. The fallback gateway must remain available
independently of the live server and enforce an active publication
revision before serving any bytes, also on cache hits. Publish/visibility
changes, removal of a component and organisation suspension fence out old
generations before acknowledging the change. If the gateway cannot
establish an active binding, it fails closed. Use a short-lived URL/cache
policy behind that gate, capped by the remaining snapshot lifetime. Missing,
expired or revoked fallback resources return a generic 404.
Use fallback for a network failure or upstream 5xx, never a 404 (or other
4xx). If no coherent copy is available, show the error view. Bound upload
size, retries and age, and report failures through operator health.

- [ ] **Step 1:** `snapshot_contains_only_public_bytes` (validate each
  document against the same schema; internal canaries absent);
  `failed_upload_keeps_complete_previous_generation`;
  `fallback_only_on_origin_failure` (origin 5xx, 404, missing snapshot and
  timestamp label); `snapshot_expires_at_24_hours` (display just before
  expiry, reject at expiry, including cached generations);
  `revoked_snapshot_is_unreachable` (unpublish, suspend, remove component,
  stale ETag and wrong host); `incident_refresh_uses_committed_revision`.
- [ ] **Steps 2–5:** fail, implement, pass, commit; open P3-G.

### Task 3.8: database backup and restore

**Files:** `src/backup/`, `tests/phase3_backup.rs`,
`docs/operations/phase3-backups.md`.

**Interfaces (consumes):** Phase 1 `Store` and SQLite online
`backup <path>`. **Produces:** a configurable optional S3 copy job (hourly
default, 48 verified copies by default), `restore <path-or-object>` and an
operator-readable last-success/last-error report. Use the existing online
backup path to capture a consistent WAL database, compress and checksum it,
upload and verify it, then prune the oldest verified copies under this
instance's prefix. Use a single-flight job with bounded retry and a
restart-safe object identity. Store settings with operator configuration;
S3 credentials come from files or environment and are never stored in the
database. Grant only the bucket/prefix permissions the job needs.

Backup storage is private, separate from public snapshots. Protect the
instance key separately, because encrypted rows need the same key after a
restore. Restore offline into a private staging file, verify integrity,
schema compatibility and key availability, and replace the active file
atomically under an exclusive lock with the service stopped and WAL
sidecars safely handled. Preserve a pre-restore copy and document the
rollback. Health output and tooling redact credentials and sensitive URLs.

- [ ] **Step 1:** `online_backup_contains_committed_wal_data` (concurrent
  writes, integrity check); `hourly_copy_defaults_to_48` (49 verified
  copies leaves the latest 48 in its prefix);
  `failed_upload_keeps_verified_copies`;
  `restore_failure_preserves_database` (bad checksum, unsupported
  schema, wrong key and active server); `restored_secrets_open_with_original_key`;
  `backups_and_public_snapshots_have_separate_storage`.
- [ ] **Steps 2–5:** fail, implement, pass, commit; open P3-H.

### Task 3.9: integrated route and release acceptance

**Files:** shared module declarations and registration only, numbered
migrations assembled from owned schema files, existing settings and CLI
entry points, OpenAPI registration, asset delivery and
`tests/phase3_acceptance.rs`. Coordinate registrations with Phase 2 before
allocating migration numbers.

**Interfaces (consumes):** all groups plus Phase 1 G3 `Beat`/statistics and
Phase 2 auth/maintenance. **Produces:** wired public and management routers,
versioned management OpenAPI, server settings and operator CLI. Make the
ordinary origin and the independent fallback configuration explicit.

- [ ] **Step 1:** `anonymous_route_inventory_is_denied_by_default` (all
  registered private business routes reject anonymous access with 401/404;
  explicitly specified protocol, sign-in or health entry points follow
  their own contract and never confer write access);
  `two_orgs_never_share_public_payloads` (all derivative routes);
  `engine_beat_to_public_incident_lifecycle` (draft, publish, resolve);
  `server_and_static_assets_use_the_same_contract`;
  `full_frozen_copy_and_restore_drill`.
- [ ] **Steps 2–5:** integrate, verify exact-head CI (format, clippy, tests,
  musl build and image), commit; open P3-I.

## Decisions for review

- Approve public indicator precedence and nulls when evidence is missing.
  Confirm the override hierarchy and the availability and response-time
  metric policy for groups.
- Review the revised mockups, including the history interaction and footer
  integration in both themes.
- Choose the independent, revocable fallback gateway based on measured
  availability and response latency. Confirm the S3 client after measuring
  its static build and binary size.
