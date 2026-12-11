# Phase 1: monitoring engine, implementation plan

> **For agentic workers:** one pull request per task group named below, tasks
> in order. Steps use checkbox (`- [ ]`) syntax. Read `docs/design/all-in-one.md`
> (the specification) and the "Global constraints" section first: every task
> includes them.

**Goal:** `status-page server` monitors services exactly like Uptime Kuma
(own timer per monitor, heartbeats, retries, pending, upside down, resend,
certificate expiry, statistics) and notifies through webhook and Discord,
with monitors loaded from a JSON file until the phase 2 interface exists.
The data model is multi-organisation from this phase (design, section 4,
approach A): every owned row belongs to one organisation.

**Architecture:** one tokio process. A registry owns one task per active
monitor; each task probes, applies the beat rules, writes the heartbeat and
the statistics through a single SQLite writer, and queues notifications in an
outbox drained by its own task. axum serves `/healthz` and the first route of the API, the push endpoint.

**Tech stack:** tokio, axum, reqwest (rustls, aws-lc-rs), hickory-resolver,
surge-ping, serde_json_path, rusqlite (bundled) + rusqlite_migration,
x509-parser, aws-lc-rs (AES-256-GCM), tracing. Dev: rcgen, wiremock-free
local axum servers.

**Spec:** `docs/design/all-in-one.md`.

## Global constraints

- Version `0.2.0`; the 0.1 collector, its PostgreSQL code, the JSON files
  and their commands are removed in task 1.1 (no migration from 0.1).
- Static musl build and distroless non-root image keep working; every
  dependency with `default-features = false` where available; TLS only
  through rustls with aws-lc-rs.
- Never log, store in `heartbeat.msg`, return or export: response bodies,
  header values, credentials, notification URLs. `reqwest::Error` must go
  through `.without_url()` before being displayed anywhere.
- `heartbeat.msg` ≤ 200 characters.
- Limits: `interval` and `retry_interval` 20–86 400 s; `max_retries` 0–10;
  `timeout` 1–(0.8 × interval) s, default 48 capped to that bound;
  `resend_interval` 0–1000; `max_concurrent_checks` 1–512, default 64;
  `keep_data_days` 0–3650, default 180.
- Times are stored as Unix seconds (UTC) in `INTEGER` columns.
- `src/probe/` and `src/engine/` never import `src/store/` or `src/http/`:
  the collection agent of phase 4 reuses them as they are. The engine talks
  to the outside only through the `Sink` trait (task 1.4).
- **Organisations:** every table holding organisation data has
  `org_id INTEGER NOT NULL REFERENCES organization(id)` and an index
  starting with `org_id`. Code outside `src/store/` reads or writes such
  rows only through repository functions that take an `&OrgScope`; no other
  module builds SQL. A row of another organisation is reported as
  `NotFound`, exactly like a missing row.
- One responsibility per commit, message explaining why; `cargo fmt`,
  `cargo clippy -D warnings`, `cargo test`, the musl build and the image test
  green before a merge.

## Review focus

1. Saving a monitor twice in a row must never leave two tasks checking it
   (double heartbeats). [1.4: `restart_replaces_the_task`]
2. After a pause of the host (VM suspended, clock jump), each monitor checks
   once, then follows its interval: no burst. [1.4: `clock_jump_checks_once`]
3. A failed database write (locked, disk full) neither stops the monitor's
   task nor loses the in-memory status used for the next transition; the
   error shows in `/healthz`. [1.4: `write_failure_keeps_the_task_alive`]
4. A target that answers slowly is cut at the monitor's timeout, DNS
   resolution and body reading included. [1.3a: `slow_body_hits_the_timeout`]
5. A failing notification never leaks its URL (reqwest errors include it).
   [1.6: `delivery_error_never_contains_the_url`]
6. Nothing crosses organisations: a monitor, a parent group, a notification
   channel or a push token of organisation A is never usable from
   organisation B. [1.2: `repo_is_scoped_to_one_organisation`,
   `references_stay_inside_the_organisation`; 1.5:
   `token_of_another_organisation_is_404`]

## Order and parallel work

| Group (pull request) | Tasks | After |
|---|---|---|
| G1 | 1.1, 1.2 | — |
| G2a | 1.3a | G1 |
| G2b | 1.3b, 1.3c, 1.3d | G1 |
| G3 | 1.4, 1.5 | G2a, G2b |
| G4 | 1.6 | G3 |
| G5 | 1.7 | G4 |

G2a and G2b run in parallel (separate files under `src/probe/`).

---

### Task 1.1: daemon, settings and database

**Files:**
- Delete: `src/{run,spool,state,publish,serve,schedule,source,tls,db,probe,config}.rs`,
  `sql/`, `tests/postgres.rs`, `systemd/`, the 0.1 examples.
- Create: `src/main.rs` (commands), `src/settings.rs`, `src/store/mod.rs`,
  `src/store/migrations/0001_init.sql`, `src/http/mod.rs`,
  `examples/settings.example.json`.

**Interfaces (produces):**

```rust
pub struct Settings { pub listen: SocketAddr, pub data_dir: PathBuf, pub public_url: Url,
                      pub secret_key_file: PathBuf, pub trusted_proxies: Vec<IpNet>, pub log_level: String }
pub fn load_settings(path: &Path) -> Result<Settings>;          // deny_unknown_fields
pub struct Store { /* writer thread + read pool */ }
impl Store {
    pub async fn open(data_dir: &Path) -> Result<Store>;         // WAL, foreign keys, migrations, snapshot before migrating
    pub async fn write<T: Send + 'static>(&self, f: impl FnOnce(&mut rusqlite::Transaction) -> Result<T> + Send + 'static) -> Result<T>;
    pub async fn read<T: Send + 'static>(&self, f: impl FnOnce(&rusqlite::Connection) -> Result<T> + Send + 'static) -> Result<T>;
}
pub fn router(state: AppState) -> axum::Router;                 // GET /healthz for now
```

Migration `0001_init.sql` creates `organization` (`id`, `slug` unique,
`name`, `created_at`, `suspended_at`; the migration inserts the
organisation `default`), `setting`, `monitor`, `monitor_notification`, `location` (`id`, `org_id` nullable: `NULL` means owned by the platform,
`name`, `kind` `local`|`agent`; the migration creates the platform row
`local`; agents come in phase 4),
`heartbeat` (`uuid` unique, so that a beat delivered twice by an agent is stored once; index `(monitor_id, time)`), `stat_minutely`, `stat_hourly`,
`stat_daily` (primary key `(monitor_id, timestamp)`; columns `up`, `down`,
`maintenance`, `ping_avg`, `ping_min`, `ping_max`), `notification`,
`notification_outbox`, `api_token` (`hash`, `name`, `scope`, `monitor_id`,
`agent_id`, `expires_at`, `last_used_at`; phase 1 only issues `push`
tokens, the other scopes come with phase 2). Every table above except
`organization`, `setting` and `location` carries `org_id` (see "Global
constraints"); `heartbeat` and the statistics tables carry it too, so that
retention and future per-plan limits work per organisation. Commands: `server`, `check-settings`, `migrate`,
`backup <path>` (SQLite online backup).

- [ ] **Step 1: failing tests:** `settings_refuse_unknown_fields`;
  `migrations_apply_on_empty_db_and_twice_is_a_no_op`;
  `snapshot_written_before_a_migration`; `healthz_reports_database_ok`;
  `sigterm_stops_within_ten_seconds`; `backup_produces_a_readable_copy`.
- [ ] **Step 2:** `cargo test` fails on them.
- [ ] **Step 3:** implement; tracing to stderr, JSON format.
- [ ] **Step 4:** all tests pass; `cargo build --release --target x86_64-unknown-linux-musl` succeeds.
- [ ] **Step 5:** commit.

### Task 1.2: monitors, secrets and import

**Files:** Create `src/monitor/mod.rs` (model and validation),
`src/monitor/repo.rs`, `src/crypto.rs`, `src/import.rs`,
`examples/monitors.example.json`.

**Interfaces (produces):**

```rust
pub enum Kind { Http(HttpSpec), Keyword(HttpSpec, KeywordSpec), JsonQuery(HttpSpec, JsonSpec),
                Dns(DnsSpec), Port(PortSpec), Ping(PingSpec), Push, Group }
pub struct OrgScope { pub org_id: i64 }                       // built only by src/store and src/http
pub struct Monitor { pub id: i64, pub org_id: i64, pub name: String, pub description: Option<String>, pub active: bool,
                     pub location_id: i64,                    // `local` until phase 4
                     pub kind: Kind, pub timing: Timing, pub parent: Option<i64>,
                     pub upside_down: bool, pub expiry_notification: bool, pub notifications: Vec<i64> }
pub struct Timing { pub interval: u32, pub retry_interval: u32, pub max_retries: u8,
                    pub timeout: u32, pub resend_interval: u32 }
pub fn validate(m: &Monitor) -> Result<(), Vec<FieldError>>;   // FieldError { field, code }
pub struct Secret(String);                                    // Debug and Display print "***"
pub fn seal(key: &Key, plain: &str) -> Vec<u8>;  pub fn open(key: &Key, sealed: &[u8]) -> Result<Secret>;
// repo (every function takes `scope: &OrgScope` first): create, update, get, list,
// set_active, delete (cascade heartbeats and stats); get/update/delete of another
// organisation's id return Error::NotFound
```

Type-specific fields follow the design's table; secrets (basic-auth
password, secret headers) are `Secret` and stored sealed. The token of a
push monitor is given in the import file, stored only as a SHA-256 hash in
`api_token` with the scope `push` bound to that monitor.
`import <file>` reads `{"organization": "<slug>", "notifications": […],
"monitors": […]}` (the organisation is created when missing; default
`default`), refuses a
file readable by others, matches existing rows by `name`, unique per organisation (update) or
creates them, and prints counts only. `export` prints the same shape with
every secret replaced by `{"set": true}`.

- [ ] **Step 1: failing tests:** `timing_bounds` (interval 19, timeout
  above 80 %, max_retries 11 → field errors); `accepted_status_codes_syntax`
  (`"200-299"`, `"418"` ok; `"99"`, `"300-200"` refused);
  `json_path_must_parse`; `secrets_are_sealed_at_rest` (raw column bytes do
  not contain the plain value); `secret_debug_is_masked`;
  `import_twice_updates_instead_of_duplicating`;
  `export_never_contains_secrets`; `import_refuses_a_world_readable_file`;
  `repo_is_scoped_to_one_organisation` (two organisations: `list` with A's
  scope never returns B's monitors; `get`, `update`, `delete` of B's id with
  A's scope → `NotFound`, and B's row is unchanged);
  `references_stay_inside_the_organisation` (a parent group or a
  notification channel of B named in A's monitor → field error);
  `same_name_allowed_in_two_organisations`.
- [ ] **Step 2–4:** fail, implement, pass.
- [ ] **Step 5:** commit; open pull request G1.

### Task 1.3a: HTTP, keyword and JSON query probes

**Files:** Create `src/probe/mod.rs`, `src/probe/http.rs`,
`src/probe/tls.rs`.

**Interfaces (produces):**

```rust
pub enum Verdict { Up, Down }
pub struct ProbeResult { pub verdict: Verdict, pub msg: String, pub ping_ms: Option<u32>, pub tls: Option<TlsInfo> }
pub struct TlsInfo { pub not_after: i64, pub fingerprint_sha256: String, pub issuer: String, pub subject: String }
pub struct ProbeCtx { pub client: reqwest::Client, pub no_redirect_client: reqwest::Client, pub key: Key }
pub async fn http(spec: &HttpSpec, extra: HttpCheck<'_>, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult;
pub enum HttpCheck<'a> { Status, Keyword(&'a KeywordSpec), Json(&'a JsonSpec) }
```

Behaviour: one overall deadline (`tokio::time::timeout`) around
resolution, connection, headers and body. Redirects followed up to
`max_redirects`; `Authorization` dropped when the origin changes. Status
must be in `accepted_status_codes`. Body read up to 2 MiB only for keyword
and JSON checks. `ping_ms` = time to the last byte read. TLS details come from
a separate rustls handshake to the final host at most once every 6 hours per
monitor (cached in memory), with `ignore_tls` honoured. Messages: `HTTP
{code}`, `timeout`, `TLS error`, `connection refused`, `host not found`,
`keyword not found`, `keyword found` (inverted), `JSON query: {actual} {op}
{expected}` (actual truncated to 40 characters), `too many redirects`.

- [ ] **Step 1: failing tests** (local axum servers):
  `accepted_codes`, `redirects_followed_up_to_limit`,
  `authorization_dropped_on_cross_origin_redirect`,
  `keyword_found_missing_inverted`, `json_query_each_operator`
  (`$.components[?@.id=='x'].status` `==` `operational`),
  `message_never_contains_the_body`, `slow_body_hits_the_timeout`
  (timeout 2 s, server sends one byte per second),
  `tls_info_read_from_rcgen_certificate`.
- [ ] **Step 2–5:** fail, implement, pass, commit; open pull request G2a.

### Task 1.3b: DNS probe

**Files:** Create `src/probe/dns.rs`.

`hickory-resolver` with the monitor's servers (comma-separated list, port),
no system configuration, no cache. `Up` when the answer is `NOERROR` with
at least one record of the requested type and every condition holds
(`operator` `==` or `contains` on the text form of a record). `msg` lists the
records (≤ 200 characters) when up, the error (`NXDOMAIN`, `SERVFAIL`,
`no answer`, `timeout`) when down.

- [ ] **Step 1–5:** tests with a local UDP/TCP fake server: `a_record_up`,
  `nxdomain_down`, `condition_mismatch_down`, `truncated_answer_uses_tcp`;
  implement; pass; commit.

### Task 1.3c: TCP port probe

**Files:** Create `src/probe/port.rs`.

Connection within the timeout; optional TLS handshake (`tls: true`, SNI =
hostname) whose `TlsInfo` feeds certificate expiry. `ping_ms` = connect time.

- [ ] **Step 1–5:** `open_port_up`, `closed_port_down_connection_refused`,
  `tls_handshake_reports_not_after`; implement; pass; commit.

### Task 1.3d: ping probe

**Files:** Create `src/probe/ping.rs`.

`surge-ping` with unprivileged ICMP sockets (`SOCK_DGRAM`); `packet_count`
echo requests, `Up` when at least one reply; `ping_ms` = average round trip.
When the host refuses the socket (`EPERM`, `EACCES`): `Down` with
`ICMP not permitted on this host` and a warning logged once at start-up.

- [ ] **Step 1–5:** `loopback_is_up_or_not_permitted` (never another
  message for `127.0.0.1`); the image test asserts `Up` for `127.0.0.1`
  inside the container; implement; pass; commit; open pull request G2b.

### Task 1.4: beat engine, statistics and scheduler

**Files:** Create `src/engine/mod.rs` (registry), `src/engine/beat.rs`
(rules), `src/engine/stats.rs`, `src/engine/retention.rs`.

**Interfaces (produces):**

```rust
pub enum Status { Down = 0, Up = 1, Pending = 2, Maintenance = 3 }   // Kuma's numbering
pub struct MonitorState { pub status: Option<Status>, pub retries: u8, pub down_count: u32,
                          pub last_important_at: Option<i64> }
pub struct Beat { pub uuid: Uuid, pub org_id: i64, pub monitor_id: i64, pub time: i64, pub status: Status, pub msg: String,
                  pub ping_ms: Option<u32>, pub important: bool, pub duration_s: i64, pub retries: u8 }
pub enum Notify { Down, Up, Reminder { count: u32 } }
/// Pure: design rules 1–6. `next_in` is the delay before the next check.
pub fn apply(state: &mut MonitorState, monitor: &Monitor, result: Option<ProbeResult>,
             in_maintenance: bool, now: i64) -> (Beat, Option<Notify>, Duration /* next_in */);
#[async_trait::async_trait]
pub trait Sink: Send + Sync + 'static {
    /// Stores the beat (and statistics) and queues the notification, if any.
    async fn record(&self, beat: Beat, notify: Option<Notify>) -> Result<()>;
    /// Last heartbeat per monitor, to rebuild `MonitorState` after a restart.
    async fn last_beats(&self, monitor_ids: &[i64]) -> Result<Vec<Beat>>;
}
pub struct Registry<S: Sink>;  // new(sink, cap), start(monitor), restart(monitor), stop(id), stop_all()
```

`apply` is pure and carries every rule; the task loop only probes, calls
`apply`, hands the beat to the `Sink` (the server's `StoreSink` writes the
beat and the statistics in one transaction), queues the
notification, sleeps `next_in`. `in_maintenance` is always `false` until
phase 2. The status of a restarted process is rebuilt from the last
heartbeat of each monitor (`status`, `retries`). Retention runs hourly:
heartbeats older than `keep_data_days`, minutely buckets older than 24 h,
hourly older than 30 days, daily older than 365 days, deleted in batches of
1000.

Before writing `stats.rs`, read Uptime Kuma's `server/uptime-calculator.js`
(MIT) and copy how PENDING and MAINTENANCE enter the buckets; the test
`stats_follow_kuma_for_pending` states the rule found.

- [ ] **Step 1: failing tests** on `apply`, `max_retries = 2` unless stated:
  `first_beat_is_important_and_notifies_only_if_down`;
  `failures_pending_until_retries_spent` (DOWN, DOWN → PENDING, PENDING; third
  → DOWN, important, `Notify::Down`); `pending_never_important`;
  `success_decrements_retries`; `upside_down_swaps`;
  `reminder_every_resend_interval` (`resend_interval = 3`, `max_retries = 0`:
  reminders on the 4th and 7th consecutive DOWN beats);
  `pending_and_down_wait_retry_interval`;
  `maintenance_resets_retries_and_notifies_nothing`.
  On the engine: `restart_replaces_the_task`, `clock_jump_checks_once`,
  `write_failure_keeps_the_task_alive`, `state_rebuilt_from_last_heartbeat`,
  `concurrency_capped` (100 monitors, cap 8 → never more than 8 probes at
  once), `stats_buckets_minute_hour_day`, `stats_follow_kuma_for_pending`,
  `retention_deletes_in_batches`.
- [ ] **Step 2–5:** fail, implement, pass, commit.

### Task 1.5: push and group monitors

**Files:** Create `src/engine/push.rs`, `src/engine/group.rs`; modify
`src/http/mod.rs`.

- Push: `POST /api/v1/monitors/{id}/heartbeats` with
  `Authorization: Bearer <token>` (scope `push` for this monitor) and the
  JSON body `{"status": "up"|"down", "msg": "<≤ 200>", "ping_ms": <u32>}`
  (every field optional, `status` defaults to `up`). Errors are
  `application/problem+json`. The token is looked up by its hash; `401` for a
  wrong or missing token, `404` for an unknown or inactive monitor or one
  that belongs to another organisation than the token, `429`
  beyond one push per second per monitor. Each accepted push becomes a beat
  through `apply`. The monitor's task, instead of probing, records a DOWN
  beat (`No heartbeat in the time window`) when no push arrived during
  `interval`.
- Group: evaluated after any child beat and on its own timer: DOWN if a
  child is DOWN, PENDING if a child is PENDING, MAINTENANCE if all children
  are, UP otherwise; then `apply` as for any monitor (no probe, no retries).
  No cycles, no nesting deeper than 5.

- [ ] **Step 1–5:** `push_with_token_records_up_beat`,
  `wrong_token_401_and_no_beat`, `silence_records_down_beat`,
  `token_never_in_logs`, `token_of_another_organisation_is_404`,
  `group_down_when_child_down`,
  `group_cycle_refused`; implement; pass; commit; open pull request G3.

### Task 1.6: notifications and certificate expiry

**Files:** Create `src/notify/mod.rs` (outbox, delivery task, texts),
`src/notify/webhook.rs`, `src/notify/discord.rs`, `src/engine/cert.rs`.

Texts (exact; `{when}` is `YYYY-MM-DD HH:MM UTC`, `{duration}` like
`5m 03s`, `1h 05m`, `2d 03h`):

- Down: `🔴 [{monitor}] is down: {msg} ({when})`
- Up: `✅ [{monitor}] is up again after {duration} ({when})`
- Reminder: `🔴 [{monitor}] is still down after {count} checks: {msg}`
- Certificate: `⚠️ [{monitor}] TLS certificate expires in {days} days ({date})`

Webhook body: `{"version": 1, "event": "down|up|reminder|certificate",
"monitor": {"id", "name"}, "status", "msg", "time", "text", "days"?}`.
Discord: `{"content": text}`. `2xx` sent; `429` retried after
`Retry-After`; other `4xx` dropped; `5xx` and network errors retried after
1, 2, 4 … 60 min, dropped after 24 h. A channel marked `default` is attached to the monitors its
organisation creates afterwards; channels and outbox rows carry `org_id`. Certificate: per monitor and certificate
fingerprint, one notification per threshold of `tls_expiry_notify_days`
(setting, default `[7, 14, 21]`), remembered in a new table
`cert_notice (monitor_id, fingerprint, days)` (migration `0002_cert_notice.sql`).

- [ ] **Step 1–5:** `texts_match_exactly` (one per event),
  `outbox_survives_restart`, `backoff_then_drop_after_24h`,
  `delivery_error_never_contains_the_url`,
  `slow_channel_does_not_delay_checks`,
  `certificate_once_per_threshold_reset_on_new_fingerprint`; implement; pass;
  commit; open pull request G4.

### Task 1.7: image, compose and documentation

**Files:** Modify `Dockerfile`, `.github/scripts/test-image.sh`,
`.github/workflows/*.yml`, `README.md`; create `examples/compose.yaml`
(service `status-page` + Litestream to S3-compatible storage),
`docs/migrating-from-uptime-kuma.md` (field mapping, JSONata → JSONPath
examples).

The image runs `server` by default, keeps `/var/lib/status-page` as its only
writable path, and its test imports two monitors (an HTTP one against a
local server, a ping to `127.0.0.1`), waits for two heartbeats each and
checks `/healthz`.

- [ ] **Step 1–5:** update the image test first (fails), then the image and
  documents; CI green; commit; open pull request G5.
