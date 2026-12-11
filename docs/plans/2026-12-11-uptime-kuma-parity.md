# Uptime Kuma parity: implementation plan

> **For agentic workers:** implement one lot per branch and pull request, task
> by task, in the order given. Steps use checkbox (`- [ ]`) syntax. Read the
> whole "Behaviour" and "Global constraints" sections before any task: every
> task implicitly includes them.

**Goal:** status-page monitors services itself, with the probe types, the
alerting rules and the maintenance windows of Uptime Kuma, so that one Rust
binary replaces "Uptime Kuma + a status page".

**Architecture:** the collector keeps its pass model (`collect-once` from a
timer, or `collect --interval`). A pass now runs only the probes that are
*due*: each service has its own schedule in `state.json`. Uptime Kuma's
per-monitor state machine (retries, pending, upside down, maintenance) moves
into `src/state.rs`. Alerts go through a local outbox and are delivered at the
end of a pass. `serve` gains three optional routes: push heartbeats, badges and
metrics. Nothing else becomes a long-running process.

**Tech stack (additions):** `hickory-proto` (DNS wire format), `serde_json_path`
(RFC 9535 JSONPath), `x509-parser` (certificate expiry), `jiff` with a bundled
time zone database (maintenance windows), `croner` (cron windows), `lettre`
(SMTP, lot B3 only), `rcgen` (dev-dependency, test certificates).

**Spec:** this document. The "Behaviour" section is the specification; the
lots implement it.

---

## Behaviour

### Uptime Kuma concepts and their place here

| Uptime Kuma | status-page | Lot |
|---|---|---|
| Monitor (`interval`, `retryInterval`, `maxretries`, `upsideDown`, `resendInterval`, timeout) | Common probe settings, per service | 0 |
| Heartbeat states UP, DOWN, PENDING, MAINTENANCE | `State::{Up, Down, Pending, Maintenance, Unknown}` | 0 |
| "Important" heartbeats (status changes) | Outage rows (already) and alert events | 0, B |
| HTTP(s), keyword, JSON query monitors | `http` probe with `keyword` / `json_query` | A1 |
| TLS certificate expiry notification | `expiry_notification` + `tls_expiry_notify_days` | A1, A3 |
| DNS monitor | `dns` probe | A2 |
| TCP port monitor | `tcp` probe | A3 |
| Ping monitor | `ping` probe (unprivileged ICMP) | A4 |
| Push monitor | `push` probe + `serve` route | A5 |
| Group monitor; status page groups | `group` probe; tenant `groups` | A6 |
| Notifications (default enabled, per monitor) | `notifications` + outbox | B1–B3 |
| Maintenance windows (manual, single, recurring, cron) | `maintenances` | C1 |
| Uptime 24 h / 30 d, response time, last beats bar | Public JSON v2 | D2 |
| Badges, Prometheus metrics | `serve` routes | D3 |

Deliberate differences, kept on purpose:

- No per-check history in the database: only transitions and daily summaries
  (one database for all tenants, small and cheap). The "last beats" bar uses
  the last 50 checks kept in the local state.
- A push token travels in the `Authorization` header, never in the URL (Kuma
  puts it in the path, where proxies and logs keep it).
- Secrets are never in the configuration file: each one is read from a file
  named by a `*_file` field.

### Common probe settings

Every probe except `kuma` accepts these fields (the `kuma` source accepts only
`interval_seconds`, because Kuma already applied its own retries):

| Field | Type | Default | Bounds |
|---|---|---|---|
| `id`, `name` | string | required | as today |
| `description` | string | none | 1–300 chars, shown on the page |
| `interval_seconds` | integer | 60 | 20–86400 |
| `retry_interval_seconds` | integer | `interval_seconds` | 20–86400 |
| `max_retries` | integer | 0 | 0–10 |
| `timeout_seconds` | integer | min(48, 80 % of interval) | 1–60, and < interval |
| `upside_down` | bool | false | |
| `resend_every` | integer | 0 (never) | 0–1000 |
| `notifications` | array of ids | absent = channels with `default: true` | ids must exist |
| `expiry_notification` | bool | false | `http` and `tcp` with `tls` only |

### State machine (one service, one check)

The probe returns an `Outcome` whose verdict is `Up`, `Down` or `Unknown`.
`Unknown` means "could not tell" (Kuma reading too old, credential file
missing, ICMP not permitted on this host): it never consumes a retry and never
opens or closes an outage.

- **B1.** If `upside_down`, `Up` and `Down` are swapped before anything else
  (`Unknown` stays `Unknown`).
- **B2.** If the service is inside an active maintenance window, its state is
  `Maintenance`, `retries` becomes 0, no alert is emitted and its open outage
  (if any) stays open without counting down time.
- **B3.** `Down` while `max_retries > 0` and `retries < max_retries`:
  `retries += 1`, state `Pending`. No outage, no alert.
- **B4.** Any other `Down`: state `Down`. If no outage is open, one opens at
  this check's time and a `Down` alert is emitted. `consecutive_down += 1`.
  When `resend_every = r > 0`, a `StillDown` alert is emitted when
  `consecutive_down` is `1 + r`, `1 + 2r`, … (with `r = 3`: the 4th, 7th, …
  down check).
- **B5.** `Up`: state `Up`, `consecutive_down = 0`, and `retries` decreases by
  one if above zero (Uptime Kuma's behaviour). An open outage closes at this
  check's time and an `Up` alert carries its duration.
- **B6.** `Unknown`: state `Unknown`; nothing else changes.
- **B7.** Next check: `now + retry_interval_seconds` when the new state is
  `Pending` or `Down`, otherwise `now + interval_seconds`. A new service is due
  at once. A collector that restarts after a long stop runs each overdue probe
  once, not once per missed slot.
- **B8.** Daily counters: `checks` counts every check; `up_checks` counts `Up`;
  `pending_checks`, `maintenance_checks` and `unknown_checks` count their
  state. Availability = (`up_checks` + `pending_checks`) / (`checks` −
  `unknown_checks` − `maintenance_checks`); `null` when the divisor is 0.
- **B9.** A reading is stale, so published as `unknown`, when it is older than
  `max(stale_after_seconds, 2 × interval_seconds + timeout_seconds)`.

### Certificate expiry

- Read at most once every 6 hours per probe (`cert_checked_at` in the state),
  from the leaf certificate's `notAfter`.
- Thresholds: top-level `tls_expiry_notify_days`, default `[7, 14, 21]`,
  each 1–365.
- One `CertExpiring` alert per threshold crossed, per certificate: a new
  `notAfter` (renewal) resets what was sent.

### Alert texts (exact)

Durations are written `42s`, `5m 03s`, `1h 05m`, `2d 03h`. Times are UTC,
`YYYY-MM-DD HH:MM`.

- Down: `[DOWN] {service} ({tenant}): {message}. Since {at} UTC.`
- Up: `[UP] {service} ({tenant}) is back after {duration}.`
- Still down: `[STILL DOWN] {service} ({tenant}): down for {duration}, {count} failed checks.`
- Certificate: `[CERTIFICATE] {service} ({tenant}): the certificate expires in {days} days ({date}).`

`{message}` is the probe's short message (≤ 200 characters): `HTTP 503`,
`timeout`, `TLS error`, `connection refused`, `keyword not found`,
`NXDOMAIN`, `no reply`, … It never contains a response body, a header value,
a credential or a URL query string.

---

## Global constraints

- Rust edition 2021; raise `rust-version` (1.89) only if a new dependency
  requires it, and say which one in the commit message.
- No async runtime: probes run on the existing pool of 8 worker threads
  (`WORKERS`).
- The static musl build and the distroless non-root image keep working: no
  dependency that needs a C library other than libc; `default-features = false`
  wherever a crate offers it.
- Never log, publish or put in `health.json`: credentials, notification URLs,
  response bodies, header values. The public JSON never contains a probe
  target (URL, host, IP) or a probe message.
- Secrets come only from files named by `*_file` fields, read with
  `files::read_private` at each pass (rotation without restart).
- The configuration stays `"version": 1`: every new field is optional with the
  default given here, and every existing configuration validates unchanged.
  `#[serde(deny_unknown_fields)]` on every struct; never `#[serde(flatten)]`
  (serde does not support it together with `deny_unknown_fields`).
- Breaking formats are versioned: `state.json` version 2 (automatic migration
  from 1, lot 0), public JSON version 2 (lot D2), database schema marker
  `status-delivery-v3` with a migration script (lot D1).
- Target policy: `permitted_url` as today (HTTPS, plain HTTP only to the
  loopback), unless the top-level `targets` object allows plain HTTP to any
  host: `{"allow_http": false}`. Every redirect hop is checked against the
  same policy.
- One responsibility per commit, message explaining why; the CI jobs `rust`,
  `musl`, `page` and the image tests are green before a merge.

## Review focus

The five failure modes most likely to bite a user that no single feature test
covers. Each one has its test in the task named in brackets.

1. A pass that runs only some probes must not drop the state of the services
   it skipped (today `advance` keeps only the observed services). [0.2]
2. A probe checked every hour must not be published as `unknown` after five
   minutes (staleness follows the interval, B9). [0.2]
3. After a stop of several hours, the restart runs each probe once and does
   not send a burst of alerts. [0.2, B1]
4. A failing notification channel must neither block the pass nor leak its
   URL in `health.json` or the logs. [B1]
5. A redirect towards a target the policy refuses (plain HTTP to a host
   other than the loopback) is `Down` with `redirect not permitted`, and credentials are never sent to
   another origin. [A1]

---

## Lots, order and parallel work

| Lot | Tasks | Depends on | Main files |
|---|---|---|---|
| 0 Foundation | 0.1–0.3 | — | `src/probes/`, `src/config.rs`, `src/state.rs`, `src/run.rs` |
| A Probes | A1–A6 | 0 | `src/probes/*.rs`, `src/serve.rs` (A5) |
| B Alerts | B1–B4 | 0 | `src/notify/` |
| C Maintenance | C1 | 0 | `src/maintenance.rs` |
| D Exposure | D1–D4 | A, B, C | `sql/`, `src/publish.rs`, `src/serve.rs`, `web/`, `README.md` |

Lot 0 is one pull request, done first by a single worker. Afterwards A, B and
C can run in parallel (at most three workers: A1–A3, A4–A6, B, C, in any
grouping). They all add a variant to `Probe` or a field to `Config`: those
conflicts are small and resolved by rebasing on `main` before the pull
request. Lot D starts when A, B and C are merged.

---

## Lot 0: foundation

### Task 0.1: probe module and common settings

**Files:**
- Create: `src/probes/mod.rs`, `src/probes/http.rs`, `src/probes/kuma.rs`
  (code moved from `src/probe.rs`, which is deleted)
- Modify: `src/config.rs`, `src/lib.rs`, `src/run.rs`, `examples/*.json`

**Interfaces (produces):**

```rust
// src/probes/mod.rs
pub enum Verdict { Up, Down, Unknown }
pub struct Outcome {
    pub verdict: Verdict,
    pub message: String,            // ≤ 200 chars, see "Alert texts"
    pub response_ms: Option<u32>,
    pub cert_expires_at: Option<i64>,
}
pub struct Ctx<'a> { pub config: &'a Config, pub agent: &'a ureq::Agent, pub now: i64 }
/// One entry per service the probe feeds (a `kuma` probe feeds several).
pub fn run(probe: &Probe, ctx: &Ctx) -> Vec<(String, Outcome)>;

// src/config.rs
pub struct Timing {
    pub interval: u32, pub retry_interval: u32, pub max_retries: u8,
    pub timeout: u32, pub upside_down: bool, pub resend_every: u32,
}
impl Probe {
    pub fn timing(&self) -> Timing;              // defaults resolved
    pub fn service_ids(&self) -> Vec<&str>;
    pub fn notifications(&self) -> Option<&[String]>;
}
```

The common fields are declared in each probe struct through one
`macro_rules! probe_struct` in `src/config.rs`, so that
`deny_unknown_fields` keeps working.

- [ ] **Step 1: failing tests** in `src/config.rs`:
  `v1_example_gets_default_timing` (`interval == 60`, `retry_interval == 60`,
  `max_retries == 0`, `timeout == 48`, `!upside_down`);
  `timing_bounds_are_enforced` (interval 19 → `invalid probe timing`,
  timeout ≥ interval → `invalid probe timing`, max_retries 11 → same);
  `unknown_common_field_is_refused` (`"retries": 2` → error).
- [ ] **Step 2:** `cargo test --locked config::` fails on the new tests.
- [ ] **Step 3:** implement the macro, `Timing`, the module move and
  `probes::run`; `http` keeps today's behaviour for now.
- [ ] **Step 4:** `cargo test --locked` passes, including the moved tests.
- [ ] **Step 5:** commit.

### Task 0.2: per-service schedule and state version 2

**Files:** Modify `src/state.rs`, `src/run.rs`, `src/probes/mod.rs`,
`src/publish.rs`.

**Interfaces (produces):**

```rust
// src/state.rs — fields added to ServiceState (all #[serde(default)])
pub next_check_at: i64,
pub retries: u8,
pub consecutive_down: u32,
pub last_response_ms: Option<u32>,
pub cert_expires_at: Option<i64>,
pub cert_checked_at: Option<i64>,
pub cert_notified_days: Vec<u32>,
pub pending_checks: u32,
pub maintenance_checks: u32,
pub response_ms_total: u64,
pub response_samples: u32,
pub recent: VecDeque<Beat>,        // at most 50, oldest first
pub struct Beat { pub at: i64, pub state: State, pub response_ms: Option<u32> }
pub const STATE_VERSION: u32 = 2;   // version 1 files load with the defaults
pub fn due<'a>(state: &LocalState, tenant: &'a Tenant, now: i64) -> BTreeSet<&'a str>;
// src/probes/mod.rs
pub type Observations = BTreeMap<String, Vec<(String, Outcome)>>; // tenant slug -> (service id, outcome)
pub fn collect(config: &Config, state: &LocalState, now: i64) -> Observations; // due probes only
```

`advance` keeps the services of the tenant's configuration (not only the
observed ones). `publish::current` computes staleness per service (B9).

- [ ] **Step 1: failing tests:** `services_not_due_keep_their_state`;
  `new_service_is_due_immediately`;
  `overdue_probe_runs_once_after_a_long_stop` (state 6 h old → one check,
  `next_check_at == now + interval`); `state_v1_file_is_migrated`;
  `hourly_probe_is_not_stale_after_five_minutes` (interval 3600, checked
  10 min ago → published state is the stored one, not `unknown`).
- [ ] **Step 2:** they fail.
- [ ] **Step 3:** implement; `Deps::probe` takes the state.
- [ ] **Step 4:** `cargo test --locked` passes.
- [ ] **Step 5:** commit.

### Task 0.3: Uptime Kuma state machine

**Files:** Modify `src/state.rs`, `src/run.rs`, `src/publish.rs`.

**Interfaces (produces):**

```rust
pub enum State { Up, Down, Pending, Maintenance, Unknown } // serde lowercase
pub enum Event {
    Down { tenant: String, service: String, at: i64, message: String },
    Up { tenant: String, service: String, at: i64, down_seconds: i64 },
    StillDown { tenant: String, service: String, at: i64, count: u32, down_seconds: i64 },
    CertExpiring { tenant: String, service: String, expires_at: i64, days_left: u32 },
}
pub struct Advance { pub ops: Vec<Op>, pub events: Vec<Event> }
pub fn advance(state: &mut LocalState, tenant: &Tenant, outcomes: &[(String, Outcome)],
               in_maintenance: &BTreeSet<String>, now: i64, max_gap: i64) -> Advance;
```

Until lot D, the database and the public JSON keep their current formats:
`Op::Daily` sends `up_checks = up + pending` and
`unknown_checks = unknown + maintenance`; `publish::current` writes `pending`
as `up` and `maintenance` as `unknown`. `run.rs` collects the events and drops
them (lot B delivers them). `in_maintenance` is empty until lot C.

- [ ] **Step 1: failing tests**, one per rule, with `max_retries = 2` unless
  stated: `b1_upside_down_swaps_up_and_down`;
  `b3_failures_are_pending_until_retries_are_spent` (fail, fail → `Pending`,
  `Pending`, no op, no event; third fail → `Down`, `OutageOpen` and
  `Event::Down` at the third check's time);
  `b3_success_while_pending_opens_nothing`;
  `b4_resend_every_three` (`max_retries = 0`, `resend_every = 3`: events on
  down checks 1 (`Down`), 4 and 7 (`StillDown`), none on 2, 3, 5, 6);
  `b5_success_decrements_retries` (fail, fail, ok → `retries == 1`; fail →
  `Pending`; fail → `Down`); `b5_recovery_closes_outage_with_duration`;
  `b6_unknown_changes_only_counters`;
  `b7_pending_and_down_use_retry_interval`.
- [ ] **Step 2:** they fail.
- [ ] **Step 3:** implement B1–B8 in `advance`.
- [ ] **Step 4:** `cargo test --locked` passes, existing state tests included.
- [ ] **Step 5:** commit, push, open the lot 0 pull request.

---

## Lot A: probes

Each probe lives in its own file under `src/probes/`, adds one `Probe`
variant and one arm in `probes::run`, and validates its own fields in
`Config::validate`.

### Task A1: HTTP parity and certificate expiry

**Files:** Modify `src/probes/http.rs`, `src/config.rs`; create
`src/probes/cert.rs`; modify `src/state.rs` (certificate alerts).

**Fields** (all optional): `method` (`GET`, `HEAD`, `POST`, `PUT`, `PATCH`,
`DELETE`, `OPTIONS`; default `GET`); `headers` (object of non-secret
headers); `headers_file` (JSON object of secret headers, merged, wins);
`body` (≤ 64 KiB) and `content_type`; `basic_auth_file` (one line
`user:password`); `accepted_status_codes` (default `["200-299"]`, entries
`NNN` or `NNN-NNN` within 100–599); `max_redirects` (0–10, default 10);
`ignore_tls` (default false); `keyword` (≤ 1000 chars, case-sensitive) and
`invert_keyword`; `json_query` = `{ "path": "<RFC 9535>", "operator":
"==|!=|<|<=|>|>=|contains|one_of", "expected": <string | number | array for
one_of> }`. `keyword` and `json_query` exclude each other.

Behaviour: redirects are followed by hand (the agent keeps
`max_redirects(0)`), each `Location` is checked with the target policy, and
`Authorization` and basic auth are dropped when the origin changes. The body
is read (up to 2 MiB) only for `keyword` or `json_query`. `response_ms` is the
time until the last byte read. Today's rule "< 400 is up" becomes
"status in `accepted_status_codes`"; the README states this change.

**Interfaces (produces):**

```rust
// src/probes/cert.rs
pub fn leaf_expiry(host: &str, port: u16, timeout: Duration, verify: bool) -> Result<i64>;
// src/state.rs
pub fn cert_events(entry: &mut ServiceState, tenant: &str, service: &str,
                   thresholds: &[u32], now: i64) -> Vec<Event>;
```

- [ ] **Step 1: failing tests** (local servers, reuse `serve_once`):
  `accepted_codes_decide_up` (`["200-299","418"]`: 418 up, 302 without
  redirect allowed → down `HTTP 302`); `redirects_are_followed_up_to_the_limit`;
  `redirect_to_refused_target_is_down` (→ `http://127.0.0.2/`, message
  `redirect not permitted`); `credentials_are_not_sent_to_another_origin`;
  `keyword_found_missing_and_inverted`; `json_query_operators`
  (each operator once, `one_of` with `["operational","under_maintenance"]`);
  `message_never_contains_the_body` (body `secret-token`, keyword missing →
  message is `keyword not found`); `leaf_expiry_reads_not_after` (certificate
  made by `rcgen`); `cert_events_once_per_threshold_and_reset_on_renewal`.
- [ ] **Step 2:** they fail.
- [ ] **Step 3:** implement.
- [ ] **Step 4:** `cargo test --locked` passes.
- [ ] **Step 5:** commit.

### Task A2: DNS probe

**Files:** Create `src/probes/dns.rs`; modify `src/config.rs`.

**Fields:** `hostname` (required); `record_type` (`A` default, `AAAA`, `CAA`,
`CNAME`, `MX`, `NS`, `PTR`, `SOA`, `SRV`, `TXT`); `resolvers` (IP addresses,
optional `:port`, default `["1.1.1.1"]`, at most 4, tried in order);
`expect` = `{ "operator": "==|contains", "value": "<text>" }`, matched against
the text form of each answer of the requested type.

Behaviour: UDP query built with `hickory-proto`, retried over TCP when the
answer is truncated. `Up` when the response code is `NOERROR`, at least one
answer has the requested type and `expect` (if any) matches one answer.
Messages: `NXDOMAIN`, `SERVFAIL`, `no answer`, `unexpected answer`,
`timeout`.

- [ ] **Step 1: failing tests** with a local fake resolver on UDP and TCP:
  `a_record_up`, `nxdomain_down`, `empty_answer_down`,
  `truncated_answer_retries_over_tcp`, `expect_mismatch_down`,
  `second_resolver_used_when_first_times_out`.
- [ ] **Step 2–4:** fail, implement, pass.
- [ ] **Step 5:** commit.

### Task A3: TCP port probe

**Files:** Create `src/probes/tcp.rs`; modify `src/config.rs`.

**Fields:** `host`, `port` (1–65535), `tls` (default false; SNI is `host`),
`ignore_tls`, `expiry_notification` (only with `tls`).

`Up` when the connection (and the TLS handshake when `tls`) completes within
the timeout; `response_ms` is the connect time. Messages: `connection
refused`, `timeout`, `TLS error`, `host not found`.

- [ ] **Step 1: failing tests:** `open_port_up`, `closed_port_down`,
  `tls_handshake_up_with_rcgen_certificate`,
  `tls_expiry_feeds_cert_expires_at`.
- [ ] **Step 2–5:** fail, implement, pass, commit.

### Task A4: ping probe

**Files:** Create `src/probes/ping.rs`; modify `src/config.rs`.

**Fields:** `host`; `count` (1–10, default 1); `per_packet_timeout_seconds`
(1–10, default 2).

Behaviour: unprivileged ICMP datagram socket through `libc`
(`socket(AF_INET|AF_INET6, SOCK_DGRAM, IPPROTO_ICMP|IPPROTO_ICMPV6)`), which
needs no capability on Linux when `net.ipv4.ping_group_range` includes the
process group (Docker sets it for containers) and works on macOS. `Up` when at
least one reply arrives; `response_ms` is the average round trip. A refused
socket (`EACCES`, `EPERM`) is `Unknown` with the message `ICMP not permitted`,
never `Down`; `check-config` prints the same warning.

- [ ] **Step 1: failing tests:** `loopback_is_up_or_not_permitted` (never
  `Down` for `127.0.0.1`); `unreachable_documentation_address_is_down`
  (`192.0.2.1`, `count = 1`); the image test script
  (`.github/scripts/test-image.sh`) asserts `Up` for `127.0.0.1` inside the
  container.
- [ ] **Step 2–5:** fail, implement, pass, commit.

### Task A5: push probe

**Files:** Create `src/probes/push.rs`; modify `src/serve.rs`,
`src/config.rs`.

**Fields:** `token_file` (required, ≥ 32 characters);
`interval_seconds` is the longest allowed silence.

Route in `serve`: `GET` or `POST /api/v1/push/{tenant}/{service}`, header
`Authorization: Bearer <token>`, optional JSON body `{"status": "up"|"down",
"message": "<≤ 200 chars>", "response_ms": <u32>}`. The token is compared in
constant time. The route writes `state_dir/push/{tenant}.{service}.json`
atomically and answers `204`; wrong or missing token → `401` without
detail; unknown service → `404`; more than one write per service per second
→ `429`. The collector reads the file: `Up` when the last push is newer than
`interval_seconds + timeout_seconds` and its status is `up`; `Down` with
`no push received` or the pushed message otherwise.

- [ ] **Step 1: failing tests:** `valid_push_is_recorded`,
  `wrong_token_is_401_and_writes_nothing`, `silence_turns_down`,
  `pushed_down_status_is_down_with_its_message`,
  `token_never_appears_in_logs_or_health`.
- [ ] **Step 2–5:** fail, implement, pass, commit.

### Task A6: groups

**Files:** Create `src/probes/group.rs`; modify `src/config.rs`,
`src/run.rs`.

**Fields:** probe `{"type": "group", "id", "name", "children": [ids]}`
(services of the same tenant, no nesting, no cycle). Tenant
`groups: [{"name": "<1–100 chars>", "services": [ids]}]` orders the page;
a service appears in at most one group.

A group is evaluated after its children in the same pass, from their states:
`Down` if any child is `Down`; else `Pending` if any is `Pending`; else
`Maintenance` if all are `Maintenance`; else `Unknown` if all are
`Unknown`; else `Up`. Its own retries are not applied.

- [ ] **Step 1: failing tests:** `group_down_when_one_child_down`,
  `group_pending_before_down`, `group_cycle_or_foreign_child_is_refused`,
  `page_groups_validate_membership`.
- [ ] **Step 2–5:** fail, implement, pass, commit; open the lot A pull
  request(s).

---

## Lot B: alerts

### Task B1: outbox and delivery engine

**Files:** Create `src/notify/mod.rs`, `src/notify/outbox.rs`; modify
`src/config.rs`, `src/run.rs`.

**Configuration:** `notifications: [{"id", "type", "default": false, …}]`
(at most 16; provider fields in B2–B3); `notify_per_run` (1–64, default 16).

Behaviour: after the database step, each event becomes one outbox file per
channel in `state_dir/outbox` (private, bounded to 1000 files). Delivery
tries at most `notify_per_run` files per pass; a failure is retried after
1, 2, 4, … 60 minutes; a file older than 24 h is dropped. `health.json` gains
`notificationsSent`, `notificationsFailed`, `notificationsDropped` and an
error *code* (`notification_failed`), never the provider's text.

**Interfaces (produces):**

```rust
pub trait Channel { fn send(&self, message: &Message, ctx: &Ctx) -> Result<(), SendError>; }
pub struct Message { pub event: Event, pub text: String, pub tenant_name: String, pub service_name: String }
pub enum SendError { Retry { after_seconds: Option<u32> }, Drop }
pub fn render(event: &Event, tenant_name: &str, service_name: &str) -> String; // "Alert texts"
```

- [ ] **Step 1: failing tests:** `render_matches_alert_texts` (one per
  event, exact strings); `default_channels_apply_when_probe_lists_none`;
  `failed_delivery_retries_with_backoff_then_drops_after_24h`;
  `a_failing_channel_does_not_fail_the_pass`;
  `restart_after_long_stop_sends_no_burst` (6 h stop, service still down →
  no new `Down` event); `health_never_contains_the_channel_url`.
- [ ] **Step 2–5:** fail, implement, pass, commit.

### Task B2: webhook and Discord

**Files:** Create `src/notify/webhook.rs`, `src/notify/discord.rs`.

- `webhook`: `url_file`, optional `headers_file`; `POST` JSON
  `{"version": 1, "event": "down|up|still_down|cert_expiring", "tenant",
  "service", "at", "text", "downSeconds"?, "daysLeft"?}`.
- `discord`: `url_file`; `POST {"content": text}`.
- `2xx` = sent; `429` → `Retry` with `Retry-After`; other `4xx` → `Drop`;
  `5xx` and network errors → `Retry`.

- [ ] **Step 1: failing tests** with a local server: body shapes, `429`
  honoured, `404` dropped, URL file re-read at each pass.
- [ ] **Step 2–5:** fail, implement, pass, commit.

### Task B3: Slack, Telegram, ntfy, email

**Files:** Create `src/notify/{slack,telegram,ntfy,email}.rs`.

- `slack`: `url_file` (incoming webhook), `{"text": text}`.
- `telegram`: `token_file`, `chat_id`; `POST https://api.telegram.org/bot{token}/sendMessage`
  with JSON body; the token never appears in an error.
- `ntfy`: `url` (topic URL, not secret), optional `token_file` (bearer);
  plain-text body, title = first line.
- `email`: `smtp_host`, `smtp_port`, `starttls` or `tls`, `username`,
  `password_file`, `from`, `to` (≤ 10); `lettre` blocking transport with
  rustls (aws-lc-rs).

- [ ] **Step 1–5:** one test per provider on its request shape (local fake
  servers, an SMTP fake for email), then implement, pass, commit.

### Task B4: collector heartbeat (dead man's switch)

**Files:** Modify `src/run.rs`, `src/config.rs`.

Top-level `heartbeat: {"url_file": "…"}`: after each successful pass, one
`GET` to that URL (an external "healthchecks" service alerts when it stops).
Failures only increment `heartbeatFailures` in `health.json`.

- [ ] **Step 1–5:** test `heartbeat_sent_only_after_a_successful_pass`;
  implement; pass; commit; open the lot B pull request.

---

## Lot C: maintenance windows

### Task C1: maintenance windows

**Files:** Create `src/maintenance.rs`; modify `src/config.rs`,
`src/run.rs`.

**Configuration:** `maintenances: [{"id", "title" (1–160), "description"
(≤ 1000), "tenant", "services": [ids] (empty = whole tenant), "strategy",
"timezone" (IANA, default "UTC"), …}]`, at most 64. Strategies:

| `strategy` | Fields |
|---|---|
| `manual` | `active` (bool) |
| `single` | `start`, `end` (RFC 3339) |
| `recurring-interval` | `every_days` (1–3650), `start_date`, `start_time`, `end_time` |
| `recurring-weekday` | `weekdays` (1 = Monday … 7), `start_time`, `end_time` |
| `recurring-day-of-month` | `days_of_month` (1–31; a missing day is skipped), `start_time`, `end_time` |
| `cron` | `cron` (5 fields), `duration_minutes` (1–10080) |

`start_time` and `end_time` are `HH:MM` in the window's time zone; an
`end_time` earlier than `start_time` ends the next day.

**Interfaces (produces):**

```rust
pub struct Window { pub id: String, pub title: String, pub start: i64, pub end: i64 }
pub fn active_services(config: &Config, tenant: &Tenant, now: i64) -> BTreeSet<String>;
pub fn windows(config: &Config, tenant: &str, from: i64, to: i64) -> Vec<Window>;
```

`run.rs` passes `active_services` to `state::advance` (rule B2).

- [ ] **Step 1: failing tests:** `single_window_bounds`;
  `weekday_window_across_dst_in_europe_paris` (last Sunday of March and of
  October); `day_31_skipped_in_february`; `interval_every_three_days`;
  `cron_daily_two_am_for_sixty_minutes`; `overnight_window_ends_next_day`;
  `maintenance_suppresses_alerts_and_outage_counting` (rule B2).
- [ ] **Step 2–5:** fail, implement, pass, commit, open the lot C pull
  request.

---

## Lot D: exposure

### Task D1: database schema v3

**Files:** Modify `sql/schema.sql`; create `sql/migrations/v2-to-v3.sql`;
modify `src/db.rs`, `src/state.rs` (`Op::Daily`), `src/publish.rs`,
`tests/postgres.rs`.

`status_daily` gains `pending_checks integer NOT NULL DEFAULT 0`,
`maintenance_checks integer NOT NULL DEFAULT 0` and
`response_ms_avg integer` (null when no sample), with
`CHECK (up_checks + pending_checks + unknown_checks + maintenance_checks <= checks)`.
Marker `status-delivery-v3`; the migration runs in one transaction and
refuses any marker but v2. `Op::Daily` sends the four counters separately;
the history uses rule B8. The README gives the upgrade order: stop the
collector, run the migration, start the new version.

- [ ] **Step 1–5:** tests `migration_from_v2_keeps_rows` (real PostgreSQL,
  ignored by default like today), `history_uptime_follows_b8`; implement;
  pass; commit.

### Task D2: public JSON v2 and page

**Files:** Modify `src/publish.rs`, `web/status.js`, `web/style.css`,
`web/index.html`, `web/test/status.test.js`.

Current document: `"version": 2`; per service `state` (five values),
`description`, `responseMs`, `uptime24h` (from `recent` and today's counters),
`recent` (last 50: `[{"at", "state", "responseMs"}]`), `certificateDaysLeft`
only when the tenant sets `"show_certificate_expiry": true`; per tenant
`groups` and `maintenances` (active and the next 7 days: `id`, `title`,
`description`, `start`, `end`). History document: `"version": 2`, availability
per rule B8, `responseMsAvg` per day. The page shows the five states (pending
in orange, maintenance in blue), groups, the beats bar, response time and
maintenance banners.

- [ ] **Step 1–5:** Rust tests on both documents (no target, no message,
  stale rule B9); `node --test` cases for each state and an empty group;
  implement; pass; commit.

### Task D3: badges and metrics

**Files:** Modify `src/serve.rs`, `src/config.rs`.

- Badges: `GET /api/v1/badge/{tenant}/{service}/status.svg`,
  `…/uptime-30d.svg`, `…/response.svg`, built from the published JSON files,
  `Cache-Control: public, max-age=60`.
- Metrics: `serve.metrics = {"token_file": "…"}` enables
  `GET /metrics` (Prometheus text, bearer token required):
  `status_page_service_state{tenant,service}` (0 down, 1 up, 2 pending,
  3 maintenance, 4 unknown), `status_page_response_ms`,
  `status_page_certificate_days_left`, `status_page_last_pass_timestamp`.

- [ ] **Step 1–5:** tests `badge_svg_for_each_state`,
  `metrics_require_the_token`, `metrics_never_expose_targets`; implement;
  pass; commit.

### Task D4: documentation and migration guide

**Files:** Modify `README.md`; create `docs/migrating-from-uptime-kuma.md`.

A mapping table from each Kuma monitor field to its status-page field, the
deliberate differences listed in "Behaviour", the upgrade order of D1, and
an example configuration with one probe of each type. The roadmap drops the
items this plan delivers.

- [ ] **Step 1–3:** write; check every example with
  `status-page check-config`; commit and open the lot D pull request.

---

## Out of scope for this plan

- Other Uptime Kuma monitor types (Docker, databases, MQTT, gRPC, SMTP, SNMP,
  RADIUS, game servers, Steam, real browser, Kafka, Tailscale ping,
  Globalping, WebSocket, SIP): each one can be added later as a new `Probe`
  variant following task A3.
- Proxies, NTLM, OAuth 2 and mutual TLS authentication; domain (WHOIS)
  expiry.
- The other notification providers of Uptime Kuma.
- Users, 2FA, the administration UI and the API that edits probes,
  incidents and maintenances: a separate design (phase 2). This plan keeps the
  configuration model ready for it.
- An importer from an Uptime Kuma database.
