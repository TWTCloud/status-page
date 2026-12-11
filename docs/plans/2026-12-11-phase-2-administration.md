# Phase 2 — administration implementation plan

> **For agentic workers.** Open one pull request per task group. Follow the
> checkbox steps in order. Read the design and the Global constraints before
> starting. William reviews the [interface mockups](../mockups/admin/index.html)
> before interface implementation begins.

**Goal.** Manage self-hosted monitoring from the organisation interface and
from an authenticated API. Deliver accounts, memberships, sessions and TOTP,
API tokens, monitor and group administration, maintenance, transactional
email, and the five new notification providers. Begin work as soon as phase 1
G1 lands. Page, component and incident management arrive in phase 3, collector
management and pairing in phase 4, and public sign-up, plan enforcement and the
platform interface in phase 6. This phase delivers the organisation-side
bootstrap and the access model those phases will use.

**Architecture.** axum serves `/api/v1` and `/app` in the same process as the
engine. htmx can request fragments from the same API operations used by
scripts, with a content type for HTML. Full pages and normal form posts use
the same authorised commands and queries through the server-rendered adapter.
Handlers construct the phase 1 `OrgScope` after authentication and membership
or token checks. Scoped repositories use the existing SQLite writer and read
pool. The engine keeps its `Monitor`, `Registry`, `apply` and `Sink` contracts.
The maintenance resolver supplies the existing `in_maintenance` input at check
time. The notification dispatcher keeps the phase 1 outbox and the account
mailer runs in the same process with a durable queue for transactional email.

**Tech stack.** Phase 1 tokio, axum, rusqlite, reqwest + rustls, aws-lc-rs and
tracing, plus Argon2id, an RFC 6238 TOTP library, an IANA time-zone and cron
parser, and an SMTP client with rustls. Askama, embedded htmx and uPlot, and
small native JS modules. One message catalogue with English and French entries.
Choose crate versions during implementation and verify the static musl build.

**Spec.** [All-in-one design](../design/all-in-one.md), especially sections 5,
6, 8.3, 8.4 and 10–14. [Phase 1 plan](2026-12-11-phase-1-engine.md) owns the
engine interfaces and its migration numbers.

## Global constraints

- Use phase 1 `Store`, `OrgScope`, `Monitor`, `Kind`, `Timing`, `validate`,
  `FieldError`, `Secret`, `seal`, `open` and monitor repository functions as
  defined. Keep SQL inside repositories and the store. Owned rows have an
  organisation foreign key and an index beginning with `org_id`. All owned
  lookups and reference checks use the resolved scope. Store times as Unix
  seconds UTC and display them in the user's IANA zone.
- Organisation roles follow design section 6. `owner` can delete the
  organisation. `admin` can otherwise administer it, including members and
  tokens. `editor` manages maintenance, pauses or resumes monitors and groups,
  and manages incidents when phase 3 exposes them.
  `viewer` reads. Preserve at least one owner transactionally. For requests
  with resource IDs, do scoped lookup before returning a role denial so a
  foreign ID and a missing ID have the same generic 404, including nested
  references and cursors. A session must have live membership for the URL's
  organisation. A bearer uses its bound organisation. Reject ambiguous
  requests carrying both credentials. Recheck access after role changes,
  suspension, revocation and for long-lived streams.
- Authenticated API uses `application/problem+json` (RFC 9457), OpenAPI 3.1
  at `/api/v1/openapi.json`, bounded cursor pagination, scoped
  `Idempotency-Key` and per-token limits with `RateLimit` headers. The key
  binds actor, organisation, method and path to a request fingerprint.
  Persist it with the mutation, return conflict on changed payload and
  prevent concurrent re-execution. One-time secret responses persist only
  completion metadata and return an already-issued conflict on replay.
- Passwords use salted Argon2id PHC hashes with bounded verification work.
  Store random API, session and one-time secrets by digest. Seal reversible
  secrets such as TOTP seeds, SMTP job contents and provider credentials with
  the phase 1 instance key. Persist short-lived mail jobs containing a code
  only in sealed form and remove the payload at terminal delivery or expiry.
  Enter emailed codes by POST and send API tokens by `Authorization` header.
  Keep tokens and challenge codes out of request URLs. Provider-specified
  webhook URLs are sealed credentials used only inside the outbound transport.
  Keep credentials out of logs, audit records, error responses, traces and
  metrics. Log allow-listed event and outcome codes
  without user details, targets, response content, headers or query strings.
- Apply CSRF to every session or browser mutation, including login, recovery,
  invitation acceptance, sign-out and organisation switching. Use a hidden
  form field or a header, an origin check and session binding. Cookie flags
  are `HttpOnly; Secure; SameSite=Lax`. Rotate sessions after authentication
  and privilege changes. Expire sessions after 12 hours of inactivity or seven
  days from initial sign-in, whichever comes first. Require fresh password
  and 2FA verification before organisation deletion, changes to 2FA or API
  token creation. Use `Cache-Control: no-store` on authenticated and credential
  pages and apply a same-origin content policy to HTML and assets.
- Embed assets in the binary. Copy the approved
  [admin.css](../mockups/admin/admin.css) unchanged initially. Askama escapes
  untrusted content. Ordinary navigation and forms work without JS. htmx
  enhances fragments, the live list uses SSE, and the chart has a text and
  table equivalent. Provide keyboard focus, labelled controls and status text
  alongside colour. Test English and French, locale fallback and date/number
  formats. Keep `src/probe/` and `src/engine/` independent of HTTP and storage.
- Keep the static musl build and distroless non-root image. Run formatting,
  Clippy, Rust tests, image checks and browser integration cases on authorised
  GitHub Actions runners. Use fake SMTP and provider endpoints and test clocks
  in CI. Keep integration tests and browser assets in their owning group.

## Review focus

1. Every organisation route, method, HTML fragment and SSE stream authenticates
   and enforces the server permission matrix. Test unauthenticated, authorised,
   same-organisation insufficient role, and cross-organisation requests.
   Compare foreign and missing responses and verify no state changed.
   [2.8 `every_route_enforces_scope_and_permission`,
   `foreign_resource_is_indistinguishable_from_missing`;
   2.4 `stream_stops_after_membership_is_revoked`]
2. Passwords are Argon2id hashes and TOTP/recovery challenges are single use.
   Login delays increase after five failures per account in 15 minutes.
   Also limit by trusted client address and give the same failure message
   for existing and absent accounts. [2.2 `passwords_are_salted_argon2id`,
   `login_throttle_covers_unknown_accounts`, `totp_and_recovery_cannot_replay`]
3. CSRF covers normal forms, htmx, pre-authentication flows and cookie API
   writes. Check cookie flags, origin, rotation, both session expiry limits
   and password plus 2FA before sensitive actions.
   [2.2 `session_rotation_and_cookie_flags`, `session_idle_and_absolute_expiry`;
   2.8 `all_cookie_mutations_require_csrf`, `sensitive_actions_require_reauthentication`]
4. Bearers have one organisation and one scope. Store only digests, show new
   secrets once, refuse credentials in URLs and deny immediately after revoke
   or expiry. [2.3 `bearer_scope_and_binding_are_enforced`,
   `issued_secret_is_only_returned_once`, `query_credentials_are_refused`]
5. Logs and audit codes contain neither secrets nor personal data. Capture
   success and failure traces with fixture sentinels for cookies, addresses,
   names, headers, request bodies and provider destinations.
   [2.8 `logs_and_audit_exclude_sensitive_fields`;
   2.7 `provider_failures_redact_destinations`]
6. Maintenance suppresses probes and alerts through the existing beat rules.
   Monitor CRUD keeps a single task per active monitor. Outbox work never
   blocks checks. [2.8 `maintenance_reaches_every_beat_path`,
   `committed_monitor_changes_converge`, `delivery_and_mail_do_not_block_checks`]

## Order and parallel work

| Group (pull request) | Tasks | Start after | Owned files |
|---|---|---|---|
| A0 | 2.1 | Phase 1 G1 | `Cargo.toml`, `Cargo.lock`, `build.rs`, `src/http/{mod,admin}.rs`, `src/admin/{mod,contract}.rs`, `src/store/mod.rs`, `src/store/migrations/0003_administration.sql`, `templates/admin/{base,auth_base}.html`, `assets/admin/{admin.css,base.js,htmx/,uplot/,i18n/}`, `tests/phase2_foundation.rs` |
| A1 | 2.2 | A0 contracts; William's mockup approval for UI | `src/admin/identity/`, `templates/admin/identity/`, `tests/phase2_identity.rs` |
| A2 | 2.3 | A0 contracts; William's mockup approval for UI | `src/admin/access/`, `templates/admin/access/`, `assets/admin/access.js`, `tests/phase2_access.rs` |
| A3 | 2.4 | A0 contracts; William's mockup approval for UI | `src/admin/monitors/`, `templates/admin/monitors/`, `assets/admin/monitors.js`, `tests/phase2_monitors.rs` |
| A4 | 2.5 | A0 contracts; William's mockup approval for UI | `src/admin/maintenance/`, `templates/admin/maintenance/`, `assets/admin/maintenance.js`, `tests/phase2_maintenance.rs` |
| A5 | 2.6 | A0 contracts | `src/admin/mail/`, `tests/phase2_mail.rs` |
| A6 | 2.7 | A0 contracts; William's mockup approval for UI | `src/admin/channels/`, `templates/admin/channels/`, `assets/admin/channels.js`, `tests/phase2_channels.rs` |
| A7 | 2.8 | A1–A6 and phase 1 G3/G4 for end-to-end integration | `src/main.rs`, `src/settings.rs`, `src/engine/{mod,push,group}.rs`, `src/notify/mod.rs`, `src/admin/runtime/`, `tests/phase2_runtime.rs`, `examples/settings.example.json` |

A1–A6 start together. For A1, A2 and A6 the mail contract is available in
A0, so a fake mailer suffices until A5 lands. A3 uses G1's model and
repository and a fake engine
bridge until phase 1 G2a/G2b and G3 land. A4 uses a fake clock and monitor
lookups until G3. A6 uses a fake outbox adapter until G4. A7 can prepare
fixtures and the startup design during feature work. Phase 1 G5 is a final
image verification baseline, so it does not gate starting any group.

A0 alone edits the shared routes, embedded migration, base templates, common
CSS and catalogue. Feature groups add files in their own paths. A0 fixes
module and router entry points up front. A small build script emits module
registrations from the exact list of six feature entry files that exist,
allowing each group to add its own module without editing the router. Modeled
but absent phase 2 routes stay unmounted during partial integration. A7's
route inventory test requires all six modules for the finished phase. A0
coordinates router and manifest changes with phase 1 owners and reconciles the
router when phase 1 push lands. A7 waits for the phase 1 files it extends.

Phase 1 G4 owns `0002_cert_notice.sql`. A0 writes `0003` as a draft schema
contract early and tests it on a fixture; shipping it in the runtime must wait
for the actual `0002` so no database skips a migration. A0 enables `0003` in its
owned migration wiring once G4 is present. A0 and A7 keep all phase 1
commands usable throughout the overlap.

---

### Task 2.1 — shared administration foundation

**Files.** A0 in the table. `assets/admin/htmx/` and `assets/admin/uplot/` contain
pinned, licensed embedded distributions. Reserve the shared schema for local
accounts, sessions, challenges, recovery codes, memberships, invitations,
organisation preferences, audit events, idempotency records, monitor tags,
maintenance and targets, and queued account mail. Extend the existing token
schema in place, keeping phase 1 push hashes and bindings.

**Interfaces (produces).** Shared HTTP `Actor`/`Permission` and request guards,
`ApiProblem`, page cursor and idempotent mutation helpers, a scoped audit
writer, and `AdminState` with swappable identity, engine, mail and outbox
adapters. Define `IdentityLookup`, `MonitorRuntime`, `MaintenanceLookup`,
`MailQueue` and `ChannelDelivery` in `contract.rs`. Each feature exports a
`routes() -> axum::Router<AdminState>` and OpenAPI operation entries.
API session requests use `X-Organisation` for selection and `/app/o/{slug}`
uses an explicit route segment. A bearer inherits its own binding and a
conflicting requested organisation answers 404. Installation-wide identity
flows use a pre-session or session guard with no organisation lookup.

**Interfaces (consumes).** Phase 1 `router`, `Store::open`, `read`, `write`,
`OrgScope`, numbered migrations and sealed secrets. Mount the admin routers
beside `/healthz`. Once G3 lands, preserve the phase 1 push route, its header
authentication and its response contract.

- [ ] **Step 1: failing tests.** `upgrade_preserves_phase_one_data_and_push_hashes`
  (phase 1 data, hashes and certificate notices survive; second open applies
  nothing), `bootstrap_schema_snapshots_before_upgrade` (snapshot readable),
  `cursor_is_bound_to_org_and_query` (tampering or reuse under another filter
  fails), `idempotent_writes_commit_at_most_once` (a concurrent matching pair
  commits once and a different body conflicts), `catalogues_cover_the_same_keys`
  (both shells render without missing keys), `partial_router_preserves_health_and_push`
  (health and, once G3 lands, push smoke checks survive feature registration).
- [ ] **Steps 2–5.** Fail, implement, pass, commit A0. Publish the shared
  contracts and ownership before allocating feature work.

### Task 2.2 — accounts, sessions and two-factor authentication

**Files.** A1 in the table.

**Interfaces (produces).** Account bootstrap behind `status-page create-admin`
(command wired by A7), account preferences, password verification/reset, email
verification, authenticated session lookup and revocation, short-lived MFA
and email sign-in challenges, TOTP enrollment/disablement and hashed backup
codes. First self-hosted bootstrap atomically makes the account platform
administrator and owner of `default`. Take the password from a hidden prompt or protected input
file. Invitation acceptance supports new accounts and existing accounts with a
verified matching address. Password reset restores password access and preserves
MFA. Successful password reset invalidates existing sessions and old reset
codes. Account recovery and email sign-in codes expire 15 minutes after
issuance and are single-use. Session identity contains account ID, locale and
zone. The session lookup enforces both expiry limits even after session ID
rotation. Role resolution stays live through A2.

After five failed sign-ins for an account in 15 minutes, apply progressively
longer delays. Use the same rule and the same outward failure message on
unknown account keys. Also limit attempts by trusted client address. Resolve
forwarded addresses only through configured trusted proxies.

Expose a password-and-2FA reauthentication guard for sensitive actions.
Verify the existing factor before disabling or replacing it. On first
enrolment, verify the password and a valid code from the factor being enrolled
before saving it.

**Interfaces (consumes).** A0 schema, auth form shell, `IdentityLookup`,
`MailQueue` and CSRF. A2 supplies the invitation transaction through its
contract. [Sign in](../mockups/admin/connexion.html),
[second factor](../mockups/admin/double-authentification.html),
[password recovery](../mockups/admin/mot-de-passe-oublie.html),
[invitation acceptance](../mockups/admin/accepter-invitation.html) and
[account security](../mockups/admin/securite-compte.html).

- [ ] **Step 1: failing tests.** `passwords_are_salted_argon2id` (equal
  passwords yield different hashes, both verify),
  `login_throttle_covers_unknown_accounts` (five failures in 15 minutes trigger
  increasing delays with the same response and equal hash-work path for
  absent and existing accounts, and the trusted address limiter applies),
  `session_rotation_and_cookie_flags` (old cookies fail and only secure flags
  appear), `session_idle_and_absolute_expiry` (12 hours without activity or
  seven days from authentication, even on an active or rotated session),
  `totp_and_recovery_cannot_replay` (repeat and concurrent reuse fail;
  pending MFA cannot open the organisation),
  `email_codes_expire_and_are_single_use` (recovery and sign-in codes expire
  after 15 minutes and fail on repeat use), `reset_is_generic_and_revokes_sessions`
  (uniform response, expiry, no autologin, MFA still required),
  `enrolment_requires_password_and_valid_totp` (seed sealed, recovery list
  returned once), `bootstrap_is_atomic_and_refuses_a_second_first_admin`.
- [ ] **Steps 2–5.** Fail, implement, pass, commit A1.

### Task 2.3 — organisations, memberships and API tokens

**Files.** A2 in the table.

**Interfaces (produces).** Scoped organisation read/update/delete,
member/invitation CRUD, invitation acceptance transaction, active organisation
chooser and scoped audit view. Invitations expire seven days after issuance
and are single-use. Keep audit events for 365 days by default, with a
configurable retention period and scheduled expiry per organisation.
Require the A1 reauthentication guard for deletion and token creation.
Owner-only organisation deletion atomically removes owned operational data
and pending deliveries, and leaves global accounts and other memberships
available. An administrator can manage other
members, but granting or removing `owner` also requires an owner. Re-check the
last-owner invariant in the writer transaction. The chooser is a CSRF
protected GET list + POST selection; explicit organisation URLs avoid a switch
in one tab changing the targets of another tab's forms.

API uses `/organisation`, `/members`, `/invitations`, `/tokens` and `/audit`
under `/api/v1`. Token creation returns one secret with prefix `sp_` and
`no-store`. Persist only the SHA-256 digest of a random 256-bit secret;
list and revoke use only metadata. `read` grants operational read access.
`write` grants the same permissions as `editor` for monitors, groups,
maintenances and, in phase 3, incidents. It cannot access members, token
management or organisation settings. `admin` adds organisation
administration within the issuer's current permissions, and `push` is bound to
one push monitor and its ingest route.
`admin` bearers cannot issue bearers or delete the organisation. Reserve `pages`
and `agent` scope values for the phase 3/4 resource bindings. Existing imported
push tokens keep the phase 1 path. New tokens receive an optional expiry and
record last use without an unbounded write per request.

**Interfaces (consumes).** A0 request contract, scope, audit writer and mail
queue; A1 verified identity through the shared interface; phase 1 `api_token`,
monitor repo and push handler. [Members and invitations](../mockups/admin/membres.html),
[API tokens](../mockups/admin/jetons.html),
[organisation settings](../mockups/admin/reglages.html),
[organisation chooser](../mockups/admin/organisations.html) and
[audit history](../mockups/admin/journal.html).

- [ ] **Step 1: failing tests.** `cannot_drop_last_owner_concurrently`
  (exactly one owner remains), `invite_requires_matching_verified_address`
  (wrong account and replay fail, and the code expires after seven days),
  `org_selection_is_membership_scoped` (foreign slug and missing slug both
  404; two tabs keep distinct scope), `bearer_scope_and_binding_are_enforced`
  (including revocation, expiry, issuer role changes, push binding and all
  role ceilings), `write_scope_matches_editor` (same permitted operations on
  monitors, groups, maintenances and incidents, with members, tokens and
  settings denied), `audit_retention_is_configurable` (default 365 days,
  scoped cleanup honours a changed setting),
  `issued_secret_is_only_returned_once` (hash in storage,
  no value in subsequent GET or replay), `query_credentials_are_refused`,
  `deleting_org_preserves_other_memberships` (no owned jobs remain).
- [ ] **Steps 2–5.** Fail, implement, pass, commit A2.

### Task 2.4 — monitor and group administration

**Files.** A3 in the table.

**Interfaces (produces).** Monitor CRUD, `pause`, `resume`, `test`, `clone`,
`heartbeats`, `stats`, bulk pause/resume and the live list under
`/api/v1/monitors`. `GET /api/v1/monitors/events` streams updates for the
authorised organisation and revalidates the session between deliveries.
A store-side read model returns scoped recent beats,
statistical buckets, certificate details and important events. Show response
time over 24 h, 7 d, 30 d and 1 year and uptime over 24 h, 30 d and 1 year.
Use phase 1 bucket rules and mark gaps as no data. Search and filter on
name, status, type and tags. Group editing reuses parent and nesting rules.
Bulk actions check every ID before committing and report progress without
leaking other organisations' events.

Use the G1 type contracts for details and forms. HTTP, keyword and JSONPath
share URL, method, headers, body, basic auth, accepted codes, redirects and TLS
options. Keyword adds text and inversion. JSON query adds expression, operator
and expected value. DNS has name, record type, resolvers, port and conditions.
TCP has host, port and optional TLS. Ping has host, IP family and packet count.
Push shows authenticated ingest instructions. Group manages child membership.
Create/update reconcile the scheduler after commit and use phase 1 validation.
Test-now uses the existing probe validators, timeout and a bounded runtime
adapter, returns a safe summary and writes no beat or outbox event. Enforce
both limits before dispatch across all callers: one test per monitor in
30 seconds and ten tests per organisation in one minute. Push and group have
no network test. Clone copies the safe configuration and requires explicit
re-entry of credentials.

**Interfaces (consumes).** Phase 1 `Monitor`, `Kind`, `Timing`, `validate`,
`create`, `update`, `get`, `list`, `set_active`, `delete`, phase 1 probe result
and bucket rules via A0 `MonitorRuntime`. [Dashboard](../mockups/admin/sondes.html),
[detail](../mockups/admin/sonde.html), [create](../mockups/admin/sonde-creer.html)
and [edit](../mockups/admin/sonde-modifier.html).

- [ ] **Step 1: failing tests.** `all_eight_kinds_use_phase_one_validation`
  (invalid timings and kind settings are field errors),
  `batch_rejects_foreign_ids_atomically`, `clone_never_copies_credentials`,
  `test_now_obeys_timeout_without_persisting`,
  `test_now_enforces_monitor_and_organisation_limits` (second test in 30 s
  or eleventh organisational test in one minute is rejected before probing),
  `detail_uses_phase_one_uptime`
  (aggregates and empty buckets), `stream_stops_after_membership_is_revoked`
  (drop queued events and close within one revalidation period),
  `monitor_forms_work_with_and_without_javascript` (type selection round-trip,
  focus and validation text).
- [ ] **Steps 2–5.** Fail, implement, pass, commit A3.

### Task 2.5 — maintenance calendar and scheduling

**Files.** A4 in the table.

**Interfaces (produces).** Scoped `/api/v1/maintenances` CRUD and `/start`,
`/end`, `now`; a calendar projection and `MaintenanceLookup` for effective
coverage of a monitor and its ancestors. Manual start/end are idempotent.
"Now" creates a bounded window on a monitor or group. Single, recurring
interval, recurring weekdays, recurring days of month, and cron with duration
follow the organisation's configurable IANA zone, which defaults to UTC.
Evaluate intervals as elapsed time from their anchor.
Evaluate calendar occurrences in local wall time, skip nonexistent times and
choose the earlier instance of an ambiguous time. Use half-open UTC windows
and combine overlaps as a union. Bound recurrence expansion. Rebuild the
read model after restart and update it after each committed change.

Provide scoped scheduled/active projections and a typed page-target contract
for phase 3. Expose monitor/group targets in phase 2. Enable page targeting
with phase 3's page repository, which resolves published monitors into the
same maintenance calculation and supplies page display data.

**Interfaces (consumes).** A0 `MaintenanceLookup`, schema and auth,
phase 1 monitored groups and `apply(in_maintenance, ...)` via A7.
[Maintenance calendar and editor](../mockups/admin/maintenances.html).

- [ ] **Step 1: failing tests.** `six_strategies_resolve_in_iana_zone`
  (one fixture each), `maintenance_follows_the_organisation_zone` (UTC
  default, configured zone used for calendar occurrences),
  `recurrence_handles_clock_changes` (gap, fold and
  interval anchor), `overlapping_windows_survive_restart` (one window ending
  keeps the other active), `manual_start_and_end_are_idempotent`,
  `group_maintenance_applies_to_descendants`,
  `wrong_org_cannot_target_or_end_maintenance`, `calendar_marks_scheduled_and_active`.
- [ ] **Steps 2–5.** Fail, implement, pass, commit A4.

### Task 2.6 — transactional SMTP mailer

**Files.** A5 in the table.

**Interfaces (produces).** `MailQueue` for verification, reset and invitation
jobs and a reusable async SMTP transport for notification email. Support
file-based SMTP password and validate enabled settings before opening SQLite.
Use TLS with certificate verification, bound message size and send timeout,
and restrict the envelope to parsed addresses. Enqueue in the same writer
transaction as each challenge or invite. Retry transient errors with back-off,
expire with the challenge, and remove terminal payloads. Queue leases recover
on restart; delivery is at least once and every challenge remains single use.
Return categorised, redacted errors to callers.

**Interfaces (consumes).** A0 queue contract and schema, instance key,
`public_url`, and SMTP settings from A7. Use `public_url` for fixed paths in
mail, with the code delivered separately in the body. `ChannelDelivery` uses
the transport without adding a second queue for monitoring notifications.

- [ ] **Step 1: failing tests.** `mail_queue_is_atomic_with_challenge`
  (rollback leaves neither record), `smtp_worker_resumes_after_restart`
  (claimed jobs recover), `expired_codes_are_not_sent`,
  `smtp_transient_retries_permanent_drops` (fake SMTP replies),
  `smtp_errors_and_job_debug_omit_recipients_and_secrets`,
  `email_links_contain_no_codes`.
- [ ] **Steps 2–5.** Fail, implement, pass, commit A5.

### Task 2.7 — notification administration and providers

**Files.** A6 in the table.

**Interfaces (produces).** Scoped `/api/v1/notifications` CRUD and `/test`,
default-channel selection, channel assignment and providers for email, Slack,
Microsoft Teams, Telegram and ntfy. Keep webhook and Discord in the same UI.
Resolve an organisation's enabled channel for a test and enqueue it through
A0's `ChannelDelivery` adapter. Return `{ "set": true }` for configured secrets.
Updates distinguish keeping, replacing and clearing a secret. The read model
returns delivery outcome codes and timestamps. Apply phase 1 outbox retry rules
and safe message fields to every new provider. A default is attached only at
monitor creation. Remove or disable queued delivery to a deleted channel.

**Interfaces (consumes).** Phase 1 `notification`, `notification_outbox`,
encrypted secrets, retry and default semantics, the A0 adapter and A5 SMTP
transport. [Notification channels](../mockups/admin/notifications.html).

- [ ] **Step 1: failing tests.** `five_providers_map_payloads` (local fixtures
  assert method, body and authentication placement),
  `provider_failures_redact_destinations`, `outbox_backoff_is_shared`
  (success, Retry-After, terminal errors and 24-hour limit),
  `default_only_attaches_to_new_monitors`, `secret_edits_keep_replace_or_clear`,
  `test_delivery_uses_scoped_outbox` (foreign ID gives generic 404 and no job).
- [ ] **Steps 2–5.** Fail, implement, pass, commit A6.

### Task 2.8 — runtime integration and release checks

**Files.** A7 in the table. A0 retains router ownership. A7 supplies production
adapters and hooks in phase 1 startup and runtime files after those files land.

**Interfaces (produces).** Real monitor reconciliation, maintenance lookup,
notification dispatch and mail adapters, startup of workers and `create-admin`,
OpenAPI coverage checks and security verification across the assembled routes.
Expose `mode` and SMTP in `Settings` using backwards-compatible defaults.

**Interfaces (consumes).** A0–A6 and phase 1 `Registry::{start,restart,stop}`,
`Sink::{record,last_beats}`, `apply`, `Beat`, phase 1 statistics and outbox.
Feed the existing `in_maintenance` flag before probing, including timers,
groups and push. Preserve push authentication and limits. Affected tasks
re-read the latest schedule after changes. Keep `Sink` signatures and the
transaction that records the beat, statistics and notification enqueue.
Drive reconciliation from committed state so concurrent edits and failures
converge on one task. Bind new dispatch implementations inside the existing
outbox worker. Include phase 2 operations in OpenAPI. Extend that inventory
as page, collector and platform routes land in their phases.

- [ ] **Step 1: failing tests.** `every_route_enforces_scope_and_permission`
  (table driven across mounted methods, roles, scopes, forms, fragments and
  SSE; compare to the router and OpenAPI inventory),
  `foreign_resource_is_indistinguishable_from_missing` (same status, body and
  no foreign mutations across child IDs, references and cursors),
  `all_cookie_mutations_require_csrf` (missing, invalid, foreign-session and
  foreign-origin requests fail on API, forms and pre-session flows),
  `sensitive_actions_require_reauthentication` (organisation deletion, 2FA
  change and token creation require both a fresh password and a 2FA code
  before side effects),
  `logs_and_audit_exclude_sensitive_fields` (capture normal and failure paths),
  `maintenance_reaches_every_beat_path` (MAINTENANCE beats, no probe or alert),
  `committed_monitor_changes_converge` (concurrent edits, pause and restart),
  `delivery_and_mail_do_not_block_checks` (delayed SMTP and webhook,
  heartbeat intervals continue), `browser_acceptance_en_fr` (light/dark,
  narrow/wide, keyboard, disabled JS for basic forms).
- [ ] **Steps 2–5.** Fail, implement, pass, commit A7. Run the full phase 1
  engine suite, the upgraded database path and the phase 2 CI checks before
  requesting review.

## Calls made in this plan (to check)

- Use an explicit organisation URL and a master–detail probe workflow. Review
  the narrow layout, filters, keyboard traversal and how the detail is reached
  from the [mockup index](../mockups/admin/index.html).
- Confirm the proposed administrator/owner boundary for grants.
- Decide the available time-series point count during engine integration.
- Coordinate exact settings names, table definitions and phase 1 migration
  activation with G1/G4 when their owning pull requests are visible.
