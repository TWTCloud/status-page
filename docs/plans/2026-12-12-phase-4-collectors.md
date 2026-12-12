# Phase 4 — collectors implementation plan

> **For agentic workers:** one pull request per task group. Read the design,
> the contracts and the global constraints before starting. Keep edits in
> the group's owned files. Use the checklist as the red/green test sequence.

**Goal.** Run each active probe in one location: the built-in collector, a
shared region offered by the platform, or a private collector owned by an
organisation. Pair agents, buffer results through outages and show loss of
contact in administration and on public status pages.

**Architecture.** The server and agent are roles of the same binary and
image. They reuse the scheduler, probe dispatcher and beat rules. The
agent runs assigned probes and writes to a durable local queue via a
`Sink` adapter. The server owns assignments, maintenance policy, result
ingestion, statistics, the notification outbox and public projections.

**Tech stack.** Reuse Tokio, Axum, reqwest with rustls, SQLite and the
existing administration stack. The agent opens its own queue directory and
uses outbound HTTPS for the control protocol.

**Spec.** [Design §§5, 7, 8, 10, 12 and 13](../design/all-in-one.md).
Build on the [engine](2026-12-11-phase-1-engine.md),
[administration](2026-12-11-phase-2-administration.md) and
[public status pages](2026-12-11-phase-3-status-pages.md).
[Phase 5](2026-12-11-phase-5-monitors.md) consumes the contracts below.
[Administration mockups](../mockups/admin/index.html) were approved by
William on 12/12/2026.

## Global constraints

- Keep one persisted location per monitor. Resolve and validate it in an
  organisation-scoped repository on every save, clone, import and move.
  Group evaluation and push reception stay server-side at the built-in
  location. Existing monitors retain their location and existing push
  credentials, stats, maintenance, grouping and notifications.
- Only a platform administrator can provision shared collectors. Owners and
  admins manage private collectors in their organisation. Reads follow
  existing organisation permissions. Organisation views expose a shared
  collector's region and only that organisation's monitor counts and
  assignments. Recheck live authorisation in the writer transaction. Return
  404 for foreign resources on management routes.
- Treat an `agent` bearer as a grant for one collector and for the two
  agent endpoints only. Reject sessions, query credentials and other scopes
  there. Use the existing digest and one-time issuance conventions. Pairing,
  rotation and revocation require recent reauthentication and a scoped audit
  event. Use HTTPS with normal certificate and hostname verification, reject
  redirects in the agent HTTP client, and keep tokens out of arguments,
  logs and examples. Protect the config reply with `Cache-Control: no-store`.
- Seal probe credentials through the existing secret path. Open them only
  while producing a validated, assigned execution config or preparing a
  local probe. Keep them out of general monitor reads, admin pages, queue,
  beat envelopes, logs, audit, exports and public projections. Use safe
  result codes and the existing bounded message and TLS metadata paths.
- Keep shared-collector target filtering, per-host quotas and hosted plan
  enforcement in phase 6. Give phase 6 a probe transport extension point.
  The phase 4 implementation supplies the execution context and the
  capability gate. Phase 5 shared-type and proxy eligibility uses that gate.
- Use explicit clocks in tests. Use monotonic time for waits and retry
  backoff, server UTC for contact and policy cutoffs, and UTC observation
  time for historical results. Run integration and image tests on authorised
  GitHub Actions runners.

## Review focus

1. A token can fetch and submit only its collector's current assignments.
   Pairing results are single-view and resets, expiry, suspension and moves
   take effect during a held poll and during an upload.
   [4.1–4.4 `agent_scope_is_collector_bound`, `stale_assignment_cannot_commit`,
   `released_poll_rechecks_grant`]
2. Restart and retries preserve FIFO order and UUIDs. A lost acknowledgement
   has the same durable outcome as a successful retry, including bucket,
   outbox, TLS and summary deduplication.
   [4.2, 4.4, 4.5 `committed_batch_retry_has_one_effect`,
   `spool_reopens_at_head`, `replay_marker_retry_has_one_summary`]
3. A silent collector causes one alert per recipient scope and an explicit
   no-data state. Public components handle the 90 s and 10 min boundaries
   independently of a monitor's interval. Replay cannot make a component
   look current or create an incident from an old outage.
   [4.2, 4.3, 4.7 `offline_thresholds_survive_restart`,
   `late_beats_update_only_history`, `public_group_uses_child_freshness`]
4. Built-in, push and group behaviour survives the upgrade. A phase 5 kind
   can be enabled by capability on private agents and gets the same
   bounded dispatch as on the server.
   [4.3, 4.8 `local_remote_local_converges`, `unsupported_kind_is_unavailable`]

## Collector contracts for phase 5

The names below describe the contract meaning. Keep the existing monitor,
probe and runtime interfaces where possible. C0 owns the wire schema and
typed boundaries, with fixtures so a feature group can test without the
other groups' adapters.

| Contract | What phase 5 consumes |
|---|---|
| Location and eligibility | A location reference resolves to built-in, shared (with region) or private (with owning scope). `location_id` remains the single persisted assignment. A common eligibility operation takes the scoped monitor, chosen location and advertised capabilities. Save, import, test now, assignment and dispatch use the same policy. An unsupported kind or transport is an explicit unavailable/validation outcome before probe I/O. |
| Capability and version | An agent advertises protocol compatibility, binary version, supported stable `Kind` wire names and supported execution options such as per-monitor proxies. The built-in collector derives these from its compiled features. The server intersects capabilities with location policy. In phase 5 private and local locations can run the enabled additions. Shared locations refuse every phase 5 kind and proxied execution. A reported capability does not override location policy. Preserve stored configurations when a build lacks a capability and expose the reason to the operator. |
| Scoped execution snapshot | Full replacement for one collector, with a configuration revision, active assignments, per-monitor assignment generation, timing and beat rule settings, a compatible maintenance schedule, and typed probe configuration. Project write-only fields into this snapshot only for the assigned collector over HTTPS. Include sealed-field resolution for phase 5 credentials and proxy secrets in the same path. The agent's queue and persisted checkpoint hold result data only. |
| Probe dispatch | Both roles use the same `Kind` dispatch through `ProbeCtx` and return `ProbeResult` with optional `TlsInfo`. Reuse the same timeout, retry, maintenance and concurrency rules and the same check boundary for scheduled work and local test now. The remote test-now capability is unavailable in the first version under the recommendation below. Keep the transport context extensible for phase 5 proxies and for phase 6 checks at resolve and actual connect, including each redirect. |
| Result transport | The protocol carries an immutable beat UUID, monitor reference, assignment generation, observation time, status, retries, duration, importance, safe diagnostic, optional latency and allow-listed TLS metadata. It is independent of probe type. The server owns the acknowledgement, idempotency, durable stats, public state and notification decisions. The agent reports observed outcomes and the server applies policy from committed state. Adding a phase 5 `Kind` requires no change to the result envelope or spool format. |

## Order and parallel work

PR #38 (phase 2 runtime and phase 3 integration) is merged. C0 confirms
the file ownership below and the referenced Rust symbols against `main`
before it starts.

| Group (pull request) | Tasks | Start after | Owned files |
|---|---|---|---|
| C0 | 4.1 Contracts | Phase 2/3 integration on `main` | `src/collector_contract.rs`, `src/lib.rs`, `src/admin/{contract,mod}.rs`, `src/http/admin.rs`, `build.rs`, `tests/phase4_contracts.rs` |
| C1 | 4.2 Persistence and ingestion | C0 | `src/store/{mod,monitors,engine,outbox}.rs`, `src/notify/`, `src/store/{collectors/,incidents/observer.rs}`, `src/store/migrations/{0007_collectors,0008_collector_results}.sql`, `tests/phase4_store.rs` |
| C2 | 4.3 Scheduling and freshness | C0 | `src/engine/`, `src/probe/mod.rs`, `src/admin/runtime/monitors.rs`, `tests/phase4_scheduler.rs` |
| C3 | 4.4 Agent HTTP protocol | C0 | `src/http/agents/`, `tests/phase4_agent_api.rs` |
| C4 | 4.5 Agent, queue and client | C0 | `src/agent/`, `tests/phase4_agent.rs` |
| C5 | 4.6 Management and forms | C0 (mockups approved) | `src/admin/{access,collectors,mail,monitors}/`, `templates/admin/{base.html,collectors/,monitors/}`, `assets/admin/{collectors.js,monitors.js}`, `tests/phase4_admin.rs` |
| C6 | 4.7 Public freshness | C0 | `src/store/public_status.rs`, `src/public_json/`, `src/public_extras/`, `web/public-status/`, `tests/phase4_public.rs` |
| C7 | 4.8 Integration and release qualification | C1–C6 | `src/{main,settings,phase3,import}.rs`, `src/http/mod.rs`, `src/admin/runtime/mod.rs`, `README.md`, `tests/phase4_acceptance.rs` |

C1–C6 start together. Keep adapters behind the C0 contracts. Tests for
unmounted agent and HTTP modules can import their entry module with
`#[path]` and use fake execution or repository adapters. The administration
feature uses `build.rs` registration and an unavailable-by-default adapter
until C7 installs the real one. Keep release qualification and final feature wiring
in C7. Coordinate any shared files with phase 5 before its implementation
starts.

---

### Task 4.1 — shared definitions and protocol schema

**Files.** C0 in the table.

**Interfaces (produces).** Location/capability resolution, authority and
assignment generation, serialisable agent configuration, beat envelope and
acknowledgement, replay-completion marker and freshness view. Define
injectable ports for authorisation, config reads and wake-ups, ingestion,
heartbeat delivery and administration. Keep the general API token identity
organisation-scoped and use a separate agent principal so shared ones
carry platform authority without borrowing an organisation's identity.

**Interfaces (consumes).** `OrgScope`, `Kind`, `Beat`, `ProbeCtx`, `Sink`,
`AdminState`, the existing session and token guards and RFC 9457 helpers.

- [ ] **Step 1:** Write contract failure fixtures for foreign locations,
  wrong scope, unknown capabilities, old assignment generations and secret
  payload redaction. Include a shared collector with assignments from two
  organisations and a private collector with a single owner.
- [ ] **Step 2:** Define JSON/OpenAPI schemas, protocol version negotiation,
  safe errors, body and batch bounds, and a receive clock. Resolve capabilities
  by stable wire name so a mixed-version agent can report an unknown kind
  without executing it or failing the whole config.
- [ ] **Step 3:** Add fakes, wire fixtures and admin registration. With C1–C6
  withdrawn from the composition, existing routes and commands still pass.

### Task 4.2 — migrations, scoped storage and atomic ingestion

**Files.** C1 in the table.

**Interfaces (produces).** Scoped collector and assignment repositories,
digest lookups, a change revision for config polling, a durable contact
and episode view, and idempotent result persistence and terminal
acknowledgements. Reuse the engine writer's statistics, TLS deduplication
and notification primitives.

**Interfaces (consumes).** C0 contracts, the existing `location` and
`monitor.location_id` schema, the `api_token.agent_id` binding and the
existing single-writer transactions and migration snapshots.

- [ ] **Step 1:** Test upgrades from a populated 0006 database, rollback on
  a failed migration, foreign location assignment, scoped cascade on
  organisation deletion and an unchanged push-token digest and binding.
  Cover rename, rotation and deletion while a location is assigned.
- [ ] **Step 2:** Add `0007_collectors.sql` for ownership, shared regions,
  lifecycle, credential bindings and assignment generations. Retain the
  existing local row, foreign key and scoped trigger. Extend private agent
  binding on the existing token path. Clear or quarantine unbound
  historical `agent` credentials before enabling authentication. Add a platform-owned credential table
  for shared agents because the current token table requires `org_id`.
  Enforce digest uniqueness across both paths transactionally. Refuse
  deletion while assigned and revoke credentials atomically on deletion.
- [ ] **Step 3:** Add `0008_collector_results.sql` for contact/queue
  observations, offline/replay episode deduplication, and ingestion
  receipts. In one transaction, recheck current grant and assignment,
  derive the organisation from the monitor, record the acceptance and
  store the beat and its effects. Persist per-assignment freshness and
  last-observed state independently of the historian's newest row, so a
  replay, config move or retention cannot silently change the live state. Keep receipts for at least the
  seven-day replay horizon plus clock allowance, independently of history
  retention. Authorise first and use a generic terminal refusal for an
  invalid item without disclosing whether a foreign resource exists.
- [ ] **Step 4:** Prove repeated UUIDs and concurrent requests cannot change
  history, bucket counts, TLS notices or outbox rows twice. Accept an exact
  authorised retry as already recorded and reject a conflicting UUID
  payload. Use ingest time to allow normal notifications only for beats
  younger than 600 s. Save late results in history and statistics, with no
  normal notification, TLS alert or incident-draft side effect. Keep old
  generations out of current status even when a monitor moves back. Use a
  generation/time watermark for current TLS metadata and observations.
  Fence local writes in the same writer path when moving away from local.
- [ ] **Step 5:** Persist offline transitions and replay completion with
  idempotent outbox writes. Use collector-level outbox events with scoped
  recipients. The existing beat outbox requires a monitor, so extend the
  delivery worker to handle collector jobs without a synthetic monitor.
  Fan out an offline episode to affected
  organisations and the platform for a shared collector. For each
  recipient scope, emit one delayed-results summary when a replay with
  late results completes. Use counts and time ranges
  scoped from accepted receipts. Keep queue loss figures with the private
  collector owner or the shared collector operator when they cannot be
  attributed safely to one organisation. Exercise crash
  and retry on both sides of each transaction.

### Task 4.3 — scheduler placement and fleet freshness

**Files.** C2 in the table.

**Interfaces (produces).** Agent probe scheduling through the existing
registry and a queue sink, local-only scheduling on the server, generation
checks, and an observation path for groups with remote children.

**Interfaces (consumes).** C0 location, capabilities and contact contracts,
`Registry`, `Sink`, `Checkpoint` and `MaintenanceLookup`. C7 connects the
ports to the production repositories.

- [ ] **Step 1:** Test one local task per active local probe, no local dial
  for a remotely assigned probe, one remote task after repeated config
  reads, and unchanged push/group execution. Move local → remote → local
  while checks finish, then verify the committed generation fences stale
  writes. One saved assignment is authoritative during a network split.
  A disconnected agent can still be finishing work from its cached config.
- [ ] **Step 2:** Reconcile complete snapshots including pause, move,
  deletion, changed credentials, maintenance and lost capability. Plumb
  effective inherited maintenance rules into the agent scheduler, with a
  server-side observation-time maintenance gate on ingestion. A changed
  assignment stops and replaces its task. An unchanged polling revision
  leaves retries and schedule intact. Keep the same bounded dispatch
  path for local and agent probes.
- [ ] **Step 3:** Derive the offline boundary at `last_contact + 90 s`.
  A never-seen collector stays pending. Mark affected active probes as
  no data, and expose remote child observations to server-side groups.
  Do not synthesize DOWN beats or downtime statistics. A renewed contact
  restores collector liveness. Current monitor data returns with an
  eligible sample of the current assignment. Use the age and generation
  gate on current-status side effects, including incident drafts.
- [ ] **Step 4:** Test a group with local and remote children, never-seen
  and formerly healthy agents, late replay, new fresh data and restart
  across timeout. Verify a known failure in another child survives the
  remote child's loss of data.

### Task 4.4 — authenticated agent API

**Files.** C3 in the table.

**Interfaces (produces).** OpenAPI 3.1 operations for
`GET /api/v1/agents/self/monitors` and
`POST /api/v1/agents/self/heartbeats`. JSON DTOs follow C0, and failures
use the existing problem response and rate-limit conventions. Carry bounded
protocol version and capability headers on the config request. Include
queue telemetry in the batch envelope so it can also be reported with
zero results. Publish the exact headers and request/response fixtures in
OpenAPI, with a starting cap of 250 observations and 512 KiB per batch.

**Interfaces (consumes).** C0 grant, config/read revision, ingestion and
contact ports, and the agreed batch and queue metadata bounds.

- [ ] **Step 1:** Test a new snapshot, a changed ETag, a matching
  `If-None-Match` held for at most 30 s with a 304 on timeout, and immediate
  wake-up on a relevant commit. Exercise an update between the initial
  read and subscribing, and expiry or reassignment during a held poll.
- [ ] **Step 2:** Record successful authenticated contact, including 304
  cycles and valid empty batches. Recheck scope and assignment at response
  or commit time. Compute the opaque ETag per collector from everything that
  changes the response, including maintenance and server-side capability
  policy. Exclude live contact and queue counters from the ETag. Release
  the read transaction while waiting. Bound simultaneous polls and uploads
  per collector and revalidate the token on each request.
- [ ] **Step 3:** Test and implement batch acknowledgements in request order.
  Reject a batch before changing state when `abs(sent_at - received_at)`
  exceeds 60 s. An older observation within the replay horizon remains
  eligible for history. A batch retry uses a new `sent_at` and preserves the
  individual beat UUIDs, generation and observation times. Refuse an individual observation beyond
  the permitted future skew or replay horizon. Infer notification eligibility
  and recipients on the server, including resend counters and maintenance
  applicable at observation time. Distinguish
  accepted, duplicate and terminal item outcomes from retryable whole
  request failures. Never take tenant authority from the payload.

### Task 4.5 — agent CLI, HTTPS client and durable spool

**Files.** C4 in the table. C7 wires the command and settings.

**Interfaces (produces).** An agent runner with outbound config and upload
loops, a `Sink` that appends before acknowledging locally, and a durable
FIFO queue visible through last-reported counts and oldest observation time.

**Interfaces (consumes).** Registry and scheduler port, contract fixtures,
the two agent endpoints and the supplied token file, server URL and queue
directory.

- [ ] **Step 1:** Test disk reopen, a torn final write, lost ACK, retryable
  HTTP/clock errors, a long poll during uploads, cap eviction under a fake
  clock and a second process trying to own the same spool.
- [ ] **Step 2:** Implement a single-writer FIFO with crash-safe append and
  dequeue. Retain records up to seven days and 100 MB (100,000,000 bytes) on disk, whichever
  is reached first. Budget metadata and transient write overhead within
  the cap. Prune oldest first and persist bounded loss counters. Never
  queue credentials, configurations or raw response payloads.
- [ ] **Step 3:** Run an upload and a long-poll loop independently. Send
  bounded batches from the queue head, applying durable ACKs only to
  terminal items, with no overtaking and with bounded retry/backoff
  respecting server limits. Surface clock-skew and authentication
  failures without logging the token or destroying unacknowledged results.
  On definitive credential refusal, stop scheduling and clear the active
  snapshot. Bind each spool to the server and collector identity before
  uploading queued results.
- [ ] **Step 4:** Freeze a durable replay high-water mark on reconnect.
  Complete the replay only after the terminal outcomes up to that mark
  are durable, and retry the same completion marker until acknowledged.
  Have the server attach uploads and completion to a persisted recovery
  episode. If reconnect is interrupted, resume that episode and its marker
  before opening a new replay. Derive which accepted beats were late at
  commit time. A transient reconnect without late results sends no
  delayed-results summary. Test
  interrupted drain and new results arriving during drain. Carry evicted
  counts as a report with no per-probe diagnostic text.

### Task 4.6 — administration, pairing and placement

**Files.** C5 in the table.

**Interfaces (produces).** Organisation routes under the existing
`/app/o/{slug}` prefix and `/api/v1/collectors`. A collectors-only
platform surface under `/platform/collectors` and
`/api/v1/platform/collectors` manages shared regions. Add scoped placement
choices to the existing monitor forms and API.

**Interfaces (consumes).** C0 management adapter, existing session, CSRF,
audit, idempotency and token-issuance conventions, and approved mockups.

- [ ] **Step 1:** Test a platform administrator and two organisations with
  different roles. Cover read-only list/detail, scoped assignment counts,
  wrong-scope token calls, CSRF, reauthentication, failure to remove an
  assigned collector and missed pairing response recovery.
- [ ] **Step 2:** List available locations, shared regions and private
  collectors. Add create, one-time pairing, and explicit rotation and
  revocation. Include a copyable token and separate Docker and binary
  commands with a token-file reference. Ensure reload, back navigation,
  idempotent retries and the detail API cannot replay the pairing secret.
- [ ] **Step 3:** Show waiting, online and offline states, last contact,
  version, last reported queue and attached probes. Label telemetry as
  last reported when disconnected. Select one location on create and
  edit and display capability errors before saving. Keep group and push
  at the local location. Explain remote test-now availability and mirror
  it in the API. Translate new production text in French and English.

### Task 4.7 — public projection and stale data

**Files.** C6 in the table.

**Interfaces (produces).** Freshness mapped through existing public state
and `data_delayed` fields in summary, embeds and snapshot projections.
The public JSON allow-list stays the disclosure boundary.

**Interfaces (consumes).** C0 freshness contract, Phase 3 observation and
group policy, public override precedence and snapshot capture.

- [ ] **Step 1:** Write timed tests up to, at and after both boundaries.
  Cover a component with no prior sample, a recent outage, a manual or
  incident override, and a group with both local and remote contributions.
- [ ] **Step 2:** At the offline boundary retain the last usable observed
  state with `data_delayed`. After ten minutes offline use `unknown` for
  the observed state. For a component with no prior state, start with
  unknown. Preserve explicit operator overrides and known sibling
  failures. Use historical readings for uptime without counting loss of
  contact as a service failure. Resume the live view only when the
  current assignment reports an eligible sample.
- [ ] **Step 3:** Verify summary, history, badges, widgets and snapshots
  use the same observation semantics where applicable. Test snapshots
  generated after each boundary and retain the existing fallback
  generated-at delay indicator. Verify cache convergence within the
  existing refresh and CDN TTLs. Exclude location names, internal
  identifiers, telemetry and diagnostic payloads from public responses.

### Task 4.8 — integration and release qualification

**Files.** C7 in the table.

**Interfaces (consumes).** C0–C6, the composed server router and runtime,
Phase 3 public projections and the versioned SQLite upgrade path.

- [ ] **Step 1:** Run an acceptance fixture with the server, a shared agent,
  two organisations and a private agent. Exercise creation, one-time
  pairing, 30 s long poll, 90 s offline, ten minutes of public delay,
  clock refusal, queue replay, old and fresh notifications, and recovery.
  Run a phase 5 contract fixture for a capability-limited agent and proxy
  eligibility without adding a phase 5 probe.
- [ ] **Step 2:** Compose routers and shutdown tasks. Split CLI config
  before opening server settings, database or HTTP listener. Accept
  `status-page agent --server-url URL --token-file PATH --data-dir DIR`
  and use the same image without port publishing. Document the server-only
  image health check override and persistent agent volume. Keep existing
  server commands working.
- [ ] **Step 3:** Verify existing local-only imports and exports. Keep
  exports portable and secret-free. For remote assignment, require an
  explicit, scoped location mapping on import, and fail validation when
  that mapping is missing. Run mixed local/remote CRUD, reschedule,
  backup/upgrade and deletion acceptance tests on authorised runners.
- [ ] **Step 4:** Run the existing locked musl and image checks on
  supported architectures. Verify agent startup with a read-only root,
  owned queue volume and token file, outbound HTTPS only, bounded
  resource use, and graceful shutdown during upload. Check OpenAPI
  inventory, both locale catalogues and the approved administration flow.

## Decisions

Approved by William on 12/12/2026, as recommended.

| Question | Decision |
|---|---|
| How much platform UI ships in phase 4? | Include a collectors-only platform screen and API protected by the existing platform-admin flag. Use the same pairing flow and require a shared region. Leave the wider platform console to phase 6. |
| What credential lifetime and replacement flow should pairing use? | Issue one file-based agent credential per collector with optional expiry. Default to no expiry for unattended operation. Require recent reauthentication and revoke the previous credential atomically when issuing a replacement. |
| Can an administrator test a remote probe immediately? | Keep test now available for local probes in phases 4 and 5. Show a clear unavailable reason for remote locations. A remote test requires a separate bounded job/result exchange and must never create a heartbeat or an outbox event. |
| When does the public ten-minute window start? | Start when the collector becomes offline, 90 s after the last contact. Keep operator overrides in force and restore the observed state when that assignment reports a current sample. |
| Which work continues across an agent restart without connectivity? | Keep secrets and executable config in memory. An already-running agent continues checks during the cut. After restart, preserve and replay the spool and wait for an authenticated snapshot before starting checks. |
| Where do offline alerts and replay summaries go? | Deliver one per affected organisation through its default notification channel, plus one platform-scoped alert or summary for shared collectors. Use the existing mail queue for verified platform administrator recipients. Surface the event in administration even if no outbound channel is configured, and keep each organisation's counts private. |
