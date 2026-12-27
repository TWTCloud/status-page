# Phase 5: additional monitors, implementation plan

> **For agentic workers:** one pull request per task group below. Read the
> specification, the phase 1 plan and the global constraints before starting.
> Work in the files assigned to your group. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Add the phase 5 monitors from design §8.2 and per-monitor HTTP
and SOCKS proxies. Configure them from the administration interface, API
and import file. Run the same probes on the built-in and private collectors.

**Architecture:** Add one `Kind` variant and one module per new type.
Probes return phase 1 results through the existing dispatcher. The scheduler,
beat rules, notification outbox and agent heartbeat transport are reused.
The proxy is an optional transport setting for the HTTP family.

**Tech stack:** Tokio and rustls with aws-lc-rs, with the protocol crates
listed below. Task 5.1 sets Rust 1.95 as the minimum supported version.
The server and agent remain roles of the same static binary.

**Spec:** [Design, §§5, 7, 8 and 13](../design/all-in-one.md) and
[Phase 1 plan](2026-12-11-phase-1-engine.md). Implementation starts from
the phase 1 engine, phase 2 forms and API, and phase 4 collector contracts.

## Global constraints

- Consume `Kind`, `ProbeResult`, `Verdict`, `TlsInfo`, `ProbeCtx`,
  `validate(&Monitor)`, `Secret`, `seal` and `open` as specified in phase 1.
  Each new probe has `check(spec, timeout: Duration, ctx: &ProbeCtx) ->
  ProbeResult` as an async entry point. Result messages come from a fixed
  vocabulary such as `connection refused`, `authentication failed`,
  `TLS error`, `unexpected reply`, `condition mismatch` and `timeout`.
  `ping_ms` is elapsed time through the check's success criterion, with
  `None` when no timing is available. Report `TlsInfo` for the verified
  target leaf certificate where supported. Leave `tls` empty without a
  verified certificate. Use the existing expiry notification path.
- Get expiry information from the same probe TLS session. SMTP, SIP and
  WebSocket own their rustls streams. PostgreSQL, gRPC, MQTT and RabbitMQ
  can record the leaf through an attempt-local verifier that first delegates
  to the ordinary WebPKI verifier. Give each check its own recorder. For
  MySQL, SQL Server, MongoDB, Redis and Kafka, require a documented peer
  certificate hook or a verified same-protocol adapter before exposing
  `expiry_notification`. Keep expiry unavailable for an opaque transport
  until qualified and list the coverage in the release notes.
- Start one monotonic deadline at probe entry. It covers secret opening,
  DNS, all dial attempts, proxy negotiation, TLS, authentication, retries,
  reads, comparisons and cleanup. Bound frames, rows and local parsing
  work. Driver timers use the remaining budget. A timeout must stop probe
  I/O, including library workers. Reserve cleanup time before starting an
  operation that spawns work, and qualify cancellation with a stalled peer.
  The engine still owns retry scheduling. A timed-out database request can
  be executing on the server, so also use server-side read limits where
  available. A timed-out Kafka write can already have been acknowledged by
  the broker. Keep it confined to a dedicated monitoring topic.
- Store usernames, passwords, communities, USM passphrases, shared secrets,
  tokens and authentication metadata through phase 1's sealed secret path.
  Form and API writes support keep, replace and clear. Reads and export
  return only existing presence markers. An export reimport preserves
  existing secrets and requires real input when creating a monitor that needs
  them. Resolve secrets only for the assigned collector through the phase 4
  configuration path. Suppress driver logging that can expose configuration,
  SQL, URLs, protocol reply text or packet bytes. Map errors by class
  without formatting their payload or source chain. Beats, notifications,
  audit logs, test-now responses and agent result batches follow the same
  rule. Keep `heartbeat.msg` within 200 characters. Public JSON stays on
  its allow-list. Keep probe modules independent of the store and routers.
- Initially allow all additions and proxies on self-hosted and private
  locations. Check capability and assigned organisation on save, import,
  test now, assignment and dispatch. The shared collector refuses every
  phase 5 type and every proxied monitor before DNS or a dial, even if a
  plan allows its kind. Design §7 permanently excludes SNMP, databases
  and SMTP from shared collectors. A later shared type requires its own
  actual-peer checks for every connection, broker or redirect and the
  cross-organisation rate limit. A proxy cannot attest the peer it chose.
- Use explicit TLS modes. Require verified TLS for password-bearing TCP
  database and broker monitors. Plain database/broker modes are for
  deliberate unauthenticated configurations. SMTP and WebSocket retain
  their protocol-specific modes below. Confine legacy SNMP, UDP RADIUS
  and authenticated cleartext proxy compatibility to trusted locations as
  above, and explain on the form when a wire protocol exposes credentials
  or provides no transport encryption.
- Keep `default-features = false` where supported. No dynamic client
  libraries, hardware-specific dependencies or extra runtime services in
  the image. Fixtures may use service containers in public CI. A protocol
  feature stays unavailable until its exact dependency graph passes the
  locked musl build, licensing and cancellation checks.

## Review focus

1. An identifier or secret pasted into any phase 5 field, echoed by a peer
   or embedded in a driver error never appears in logs, the API, export,
   audit data, beats, notifications or public JSON. Storage bytes are
   sealed and a foreign organisation cannot resolve or execute the monitor.
   [5.1: `phase5_secrets_are_sealed_and_write_only`,
   `driver_diagnostics_are_redacted`, `foreign_config_is_404`]
2. A database monitor can perform only the generated read operation. On
   SQL servers use bound parameters for the read and verify a dedicated
   read-only principal by exercising a denied write in the CI fixture.
   A read-only session or transaction is an additional guard where the
   engine supports it.
   [5.3–5.7: `read_shape_rejects_writes`, `probe_principal_cannot_write`]
3. Every probe has exactly one deadline from lookup through reply, including
   a stalled authentication, retry, partial response and shutdown. Test that
   subsequent checks can still run and no worker continues to dial or send.
   [5.1 `phase5_deadline_includes_resolution` and 5.2–5.15 stalled-peer tests]
4. No response contents, comparison values, topic names or raw errors reach
   persisted messages. Typed comparison results and fixed classifications
   are the only diagnostics. [5.1: `test_now_and_beat_use_safe_messages`]
5. Proxy failure never falls back to a direct connection. Origin and proxy
   credentials stay on their respective hops, and shared collectors reject
   proxied configurations even if the proxy itself resolves publicly.
   [5.15b `proxy_failure_never_dials_origin`, `no_cross_hop_credentials`
   and 5.1 `shared_rejection_precedes_resolution`]

## Dependencies and binary size

Versions and SPDX declarations below were checked against the public Cargo
registry on 2026-12-11. The feature selections and API symbols were checked
against the versioned documentation or published crate source. The upstream
repositories were active and unarchived, with activity since May 2026.
`Dual` means `MIT OR Apache-2.0`. Estimates are incremental MiB in a stripped
`x86_64-unknown-linux-musl` release binary, above the phase 4 baseline with
Tokio, rustls/aws-lc-rs and the HTTP stack already present. They are planning
ranges. Measure each build because Cargo features can share dependencies.

| Type | Crate and version | Licence | Est. MiB | Optional Cargo feature | Verified API or build choice |
|---|---|---|---:|---|---|
| SNMP v1/v2c/v3 | `snmp2 0.5.3` | Dual | 0.25–0.80 | `probe-snmp` | SNMP BER/ASN.1 through `snmp2`; USM discovery, SHA-256/SHA-1 and AES-128-CFB over the existing aws-lc-rs provider. |
| MySQL/MariaDB | `mysql_async 0.37.1` | Dual | 0.9–2.2 | `probe-mysql` | One-shot Tokio connection with `minimal-rust`, `rustls-tls`, `aws-lc-rs` and `tls12`. |
| PostgreSQL | `tokio-postgres 0.7.19`, `tokio-postgres-rustls 0.14.0` | Dual, MIT | 0.5–1.2 | `probe-postgres` | Owned TCP stream with a scoped connection future and an aws-lc-rs TLS adapter. |
| SQL Server | `tiberius 0.13.0`, `tokio-util 0.7.20` | Dual, MIT | 0.8–1.8 | `probe-sqlserver` | Owned stream, `tds80`, `rustls-webpki-roots` and `compat`. Tiberius declares the older `MIT/Apache-2.0` spelling. |
| MongoDB | `mongodb 3.10.2` | Apache-2.0 | 2.5–5.5 | `probe-mongodb` | Direct driver with `compat-3-3-0`, `bson-3`, `rustls-tls-aws-lc` and `redact-errors`. An attempt-owned Unix socket relay verifies the target TLS and owns its connections. |
| Redis | `redis 1.8.4` | BSD-3-Clause | 0.35–1.0 | `probe-redis` | Owned stream with a scoped multiplexed driver, `tokio-rustls-comp` and `tls-rustls-webpki-roots`. |
| SMTP | `tokio 1.54.1`, `tokio-rustls 0.26.6` | MIT, Dual | 0.02–0.10 | No | Bounded SMTP dialogue over Tokio TCP and verified rustls. |
| gRPC keyword | `tonic 0.14.10`, `prost-reflect 0.16.5`, `protox 0.10.0`, `hyper 1.13.1`, `hyper-util 0.1.22`, `http-body 1.1.0` | MIT, Dual, Dual, MIT, MIT, MIT | 1.2–3.0 | `probe-grpc-keyword` | Dynamic unary codec and owned HTTP/2 transport. Control trailers before Tonic processes them because 0.14.10 can panic on malformed `grpc-status-details-bin`. |
| MQTT | `rumqttc 0.25.1` | Apache-2.0 | 0.25–0.75 | `probe-mqtt` | Packet codec with defaults and TLS features disabled. The probe owns TCP and verified rustls. |
| RabbitMQ | Owned AMQP 0-9-1 dialogue | — | 0.45–1.25 | `probe-rabbitmq` | Shared Tokio/rustls stack. The reserved `amqprs` dependency was removed. |
| Kafka producer | `krafka 0.33.1` | Dual | 1.5–4.0 | `probe-kafka-producer` | Acknowledged producer with `close_with` and `rustls-aws-lc-rs` in a worker process of the same executable. The owner kills and reaps it within the deadline. |
| RADIUS | `radius-tokio 0.1.0`, `md-5 0.11.0` | BSD-2-Clause, Dual | 0.08–0.30 | No | Packet codec and authenticator verification. RustCrypto MD5 for the legacy PAP transform. |
| SIP OPTIONS | `rsipstack 0.8.13`, `tokio-rustls 0.26.6` | MIT, Dual | 0.10–0.40 | No | SIP codec with `platform-tokio`, with owned UDP, TCP and TLS I/O. |
| WebSocket upgrade | `tokio-tungstenite 0.30.0`, `tokio-rustls 0.26.6` | MIT, Dual | 0.15–0.45 | No | Verified upgrade with `client_async` over an owned TCP or rustls stream. |
| Per-monitor HTTP/SOCKS | `reqwest 0.13.5` | Dual | 0.05–0.25 | No | `rustls-no-provider`, `socks` and `stream` with the application's AWS-LC configuration. `TlsInfo` and the target verifier report the HTTPS origin leaf through the same proxy connection. |

Dependency gates for implementation:

- Verify the static rustls TDS build for SQL Server. Use the approved
  Linux x86-64 Developer container with `ACCEPT_EULA=Y` in CI tests only.
  Exclude the fixture from every published image. `ApplicationIntent=ReadOnly`
  is a routing hint. Use a restricted database role to enforce read-only access.
- The `mongodb 3.10.2` published manifest declares Rust 1.88 and that release
  contains security fixes. Its packaged README already says 1.94.1, which
  matches the `3.11.0` manifest. Qualify the locked BSON and TLS graph with
  `probe-mongodb` and prove that connections close by the deadline before
  making the kind available. The driver documents inconsistent state if an
  operation future is dropped. See task 5.6.
- `probe-kafka-producer` uses `krafka 0.33.1` with rustls and AWS-LC.
  It requires Rust 1.95 and includes several codecs with default features
  off. The reference `rdkafka 0.40.0` (MIT) can statically build librdkafka
  and uses OpenSSL for TLS. `rskafka 0.6.0` (Dual) activates `ring` in its
  published TLS feature. Measure `krafka` and keep it out of published
  images until the shutdown-by-deadline test passes. Use the musl C toolchain
  and CMake in CI if the resolved aws-lc build needs them.
- Check the linked code and transitive licences, especially the young
  RADIUS codec, the SIP parser when built without its full stack, and
  the complete Kafka feature graph. Rust crate metadata alone does not
  prove that the linked binary is static or that upstream I/O stops on
  cancellation.

## Order and parallel work

| Group (pull request) | Tasks | After | Owned files |
|---|---|---|---|
| G1 | 5.1 Common extension points | Phases 1, 2 and 4 contracts | Shared dispatcher, models, registry, API/forms, import/export, manifests, CI entry point and initial probe module shells. |
| G2a | 5.2 SNMP | G1 | `src/probe/snmp.rs`, `tests/phase5_snmp.rs` |
| G2b | 5.3 MySQL/MariaDB | G1 | `src/probe/mysql.rs`, `tests/phase5_mysql.rs` |
| G2c | 5.4 PostgreSQL | G1 | `src/probe/postgres.rs`, `tests/phase5_postgres.rs` |
| G2d | 5.5 SQL Server | G1 | `src/probe/sqlserver.rs`, `tests/phase5_sqlserver.rs` |
| G2e | 5.6 MongoDB | G1 | `src/probe/mongodb.rs`, `tests/phase5_mongodb.rs` |
| G2f | 5.7 Redis | G1 | `src/probe/redis.rs`, `tests/phase5_redis.rs` |
| G2g | 5.8 SMTP | G1 | `src/probe/smtp.rs`, `tests/phase5_smtp.rs` |
| G2h | 5.9 gRPC keyword | G1 | `src/probe/grpc_keyword.rs`, `tests/phase5_grpc_keyword.rs` |
| G2i | 5.10 MQTT | G1 | `src/probe/mqtt.rs`, `tests/phase5_mqtt.rs` |
| G2j | 5.11 RabbitMQ | G1 | `src/probe/rabbitmq.rs`, `tests/phase5_rabbitmq.rs` |
| G2k | 5.12 Kafka producer | G1 | `src/probe/kafka_producer.rs`, `tests/phase5_kafka_producer.rs` |
| G2l | 5.13 RADIUS | G1 | `src/probe/radius.rs`, `tests/phase5_radius.rs` |
| G2m | 5.14 SIP OPTIONS | G1 | `src/probe/sip_options.rs`, `tests/phase5_sip_options.rs` |
| G2n | 5.15a WebSocket upgrade | G1 | `src/probe/websocket_upgrade.rs`, `tests/phase5_websocket_upgrade.rs` |
| G2o | 5.15b Per-monitor proxies | G1 | `src/probe/proxy.rs`, `tests/phase5_proxy.rs` |
| G3 | 5.16 CI and image qualification | G2 qualification results | Shared CI entry point, image, feature documentation, acceptance tests. |

G2 branches start from the same merged G1, one owner per row. Wire shared
files once in G1. Assign each G2 row its own fixture directory
`tests/fixtures/phase5/<module>/` and CI entry script there when a service
container is needed. G1 reserves the manifest and lockfile entries to keep
G2 diffs disjoint. The G1 owner handles any dependency correction in a
separate shared-files commit, then the affected branch rebases. G3 owns
integration changes after the per-type work.

---

### Task 5.1: common extension points

**Files:** Modify `src/monitor/mod.rs`, `src/probe/mod.rs`,
`src/engine/mod.rs`, phase 2 API/schema, monitor form and message catalogue,
phase 4 capability checks, `src/import.rs`, `Cargo.toml` and `Cargo.lock`.
Create the `src/probe/` shells listed above, `tests/phase5_common.rs` and
`.github/workflows/phase5-probes.yml` with an entry point for per-type
fixture scripts. Add the common TLS certificate extraction adapter in
`src/probe/tls.rs` if phase 1's helper needs to accept an already verified DER leaf.

Set `rust-version = "1.95"` in `Cargo.toml` as part of this task. The image
builder already uses Rust 1.99.1 and the main CI uses stable.

**Interfaces (extends):** Add `Snmp(SnmpSpec)`, `Mysql(MysqlSpec)`,
`Postgres(PostgresSpec)`, `SqlServer(SqlServerSpec)`, `Mongodb(MongodbSpec)`,
`Redis(RedisSpec)`, `Smtp(SmtpSpec)`, `GrpcKeyword(GrpcKeywordSpec)`,
`Mqtt(MqttSpec)`, `RabbitMq(RabbitMqSpec)`,
`KafkaProducer(KafkaProducerSpec)`, `Radius(RadiusSpec)`,
`SipOptions(SipOptionsSpec)` and `WebSocketUpgrade(WebSocketUpgradeSpec)`.
Bind their serialized names to design §8.2. Add optional `proxy` metadata
to the common monitor configuration with default absence. Route only
`http`, `keyword` and `json-query` through the proxy-aware dispatch branch.
Store the proxy alongside `Kind` so it can configure those checks.

Keep decoding and validating stored kinds with or without their Cargo
feature. Dispatch and advertise only capabilities with a compiled and
implemented probe. The shells start unavailable and expose local hooks
for availability, detailed validation and `check`. Mark a saved but
unavailable monitor as unsupported on that collector, never as a target
outage or a fallback check. The form/API provide the typed fields per
task below and distinguish invalid, unsupported and secret-present states.
The shared SQL read shape is `relation`, `column` and optional single
`where_equal` column and scalar. Limit identifiers to simple ASCII names,
quote each component per dialect, and bind the scalar. Match row presence
in the probe, never return the row. For all drivers require accounts with
only the specific rights exercised by the probe. Reject unsupported raw
query imports with a field error that points to the parameterised read shape.

- [x] **Step 1: failing tests:** `phase5_secrets_are_sealed_and_write_only`,
  `foreign_config_is_404`, `shared_rejection_precedes_resolution`,
  `phase5_deadline_includes_resolution`, `driver_diagnostics_are_redacted`,
  `test_now_and_beat_use_safe_messages`, `old_monitor_has_no_proxy`,
  `disabled_kind_roundtrips_but_cannot_run`, `collector_without_feature_is_unavailable`.
- [x] **Step 2:** confirm failures and type-check the feature combinations used by CI.
- [x] **Step 3:** wire model, form descriptors, sealed fields, validation,
  dispatcher and capability checks. Leave probe bodies to the assigned owners.
- [x] **Step 4:** pass common tests and check existing phase 1 kinds on the
  normal paths. Build the minimal image and verify the locked binary build
  with Rust 1.95.
- [x] **Step 5:** commit and open pull request G1.

### Task 5.2: SNMP

**Files:** `src/probe/snmp.rs`, `tests/phase5_snmp.rs`.

Require host, UDP port (161), version, numeric OID and typed condition
(`equals`, `contains` on text, or numeric comparison). v1/v2c take a
sealed community. v3 takes a sealed security name and passphrases. For
`authNoPriv` and `authPriv`, offer SHA-256 and AES-128-CFB first
and validate combinations. Support SHA-1 for explicitly selected legacy
peers. Use one GET and require the matching OID with a value that satisfies
the condition. v3 engine discovery and a bounded resynchronisation share
the deadline. Require the configured security level for the actual reply.

- [x] **Steps 1–5:** fail tests for v1/v2c fake UDP replies, absent OID,
  condition mismatch, invalid v3 authentication/privacy, untrusted discovery
  response and discovery timeout. Use independent stored v3 auth/privacy
  vectors for valid authenticated and encrypted replies. If interoperability
  needs an external reference, run Net-SNMP (`snmpd` with one read-only
  user and one scalar, UDP 161) in the SNMP CI fixture, built from a
  digest-pinned Debian stable-slim base and version-pinned package. Test
  `authNoPriv`, `authPriv` and a wrong passphrase. Implement, pass, commit G2a.

### Task 5.3: MySQL and MariaDB

**Files:** `src/probe/mysql.rs`, `tests/phase5_mysql.rs`, MySQL fixture.

Use host, port (3306), database, TLS configuration, sealed credentials
and the optional SQL read shape. Open a one-shot TCP `Conn` with local
socket preference disabled. `Up` after connecting, authenticating and
successfully executing `SELECT 1` or one parameterised read with `LIMIT 1`
in a read-only transaction. Check for a row in the optional read. Avoid
multi-statements, local file loading, reset-on-drop pools and automatic
TLS fallback. Roll back within the budget or close the connection.

- [x] **Steps 1–5:** fail `read_shape_rejects_writes`, slow greeting/TLS
  tests against a fake TCP peer, then CI tests against `mysql:8.4` and
  `mariadb:11.4` in separate matrix jobs. Bootstrap with the respective
  `MYSQL_ROOT_PASSWORD` or `MARIADB_ROOT_PASSWORD`, force TLS with a
  fixture CA, grant `SELECT` on one seeded relation and exercise valid
  reads, wrong auth, an empty result and a denied write. Implement, pass,
  commit G2b.

### Task 5.4: PostgreSQL

**Files:** `src/probe/postgres.rs`, `tests/phase5_postgres.rs`, PostgreSQL fixture.

Use host, port (5432), database, TLS configuration, sealed credentials
and the optional SQL read shape. Use typed connection options and
`MakeRustlsConnect` with verified server identity. Drive the connection
under the deadline with a task owned by this check. Use a read-only
transaction and `statement_timeout` bounded by remaining time, and
execute `SELECT 1` or a bound read with `LIMIT 1`. Roll back or close on
expiry. No detached driver task.

- [x] **Steps 1–5:** fail tests on invalid shape and a local fake that
  stalls after accepting a socket. In CI use `postgres:17-alpine`,
  `POSTGRES_PASSWORD`, a signed fixture leaf, `hostssl` with SCRAM and
  a fixture login granted only `CONNECT`, schema usage and one `SELECT`.
  Check no TLS downgrade, success, wrong auth, denied write, statement
  timeout and driver-task exit. Implement, pass, commit G2c.

### Task 5.5: SQL Server

**Files:** `src/probe/sqlserver.rs`, `tests/phase5_sqlserver.rs`, SQL Server fixture.

Use host, explicit TCP port (1433), database, verified TLS with optional
additional CA, SQL login secrets and optional SQL read shape. Supply an
owned Tokio socket via `tokio_util::compat`. Require encryption and
certificate validation. `Up` after login and `SELECT 1` or one bound
`SELECT TOP (1)` read. Consume only the expected result set. Use a
dedicated login granted `SELECT` on the configured relation. Enforce
read-only access through database grants and the generated statement.

- [x] **Steps 1–5:** fail tests on invalid shape and fake TDS pre-login
  stalling. In public CI tests on x86-64, use the approved SQL Server
  Developer fixture `mssql/server:2022-latest` from the vendor registry,
  pinned by digest. Set `ACCEPT_EULA=Y` and `MSSQL_PID=Developer`, and use
  a generated `MSSQL_SA_PASSWORD` for bootstrap only. Use `sqlcmd`
  with a bounded `SELECT 1` readiness loop. Mount a runner-generated
  certificate, configure forced encryption and grant the probe login
  limited reads. Verify incorrect CA, wrong auth, bounded stall and a
  denied write. Implement, pass, commit G2d.

### Task 5.6: MongoDB

**Files:** `src/probe/mongodb.rs`, `tests/phase5_mongodb.rs`, MongoDB fixture.

Implement this probe behind `probe-mongodb`. Use one explicit host/port
(27017), database, authentication database, TLS and sealed SCRAM credentials.
Use direct connection, a one-connection pool, bounded server selection
and connect, polling monitoring mode and read retries disabled. `Up` after
an authenticated `ping`, with optional
`find_one` on a named collection, one scalar equality filter and a minimal
projection. Reject BSON operators in field names and accept scalar values
only. Pass `max_time` for the find, within the remaining budget. No user
commands, aggregation or URI options. Expect a database or collection
read role provisioned on the server.

- [x] **Steps 1–2:** fail malformed read shape, connection stall and
  `mongodb_connections_close_by_deadline` tests. Simulate a peer stalling
  after authentication and a response stalling after the command reaches
  the peer. Assert that the operation task stops and its sockets close by
  the attempt deadline.
- [x] **Steps 3–4:** qualify a disposable client per attempt. Drive the
  operation in a scoped task with driver timeouts and reserve time for
  `Client::shutdown().immediate(true)` on a cloned handle. Pass the
  deadline test for both stall scenarios. If the supported API cannot
  pass this check, keep the kind unavailable and
  report the blocker. Verify interoperable behaviour in CI with `mongo:8.0`,
  a fixture CA, SCRAM and one seeded collection. Run with auth and required
  TLS, bootstrap a temporary admin, grant the probe `read` on the fixture
  database, and cover bad auth/CA, matching and missing documents and a
  denied write.
- [x] **Step 5:** commit and open G2e after the cancellation gate passes.

### Task 5.7: Redis

**Files:** `src/probe/redis.rs`, `tests/phase5_redis.rs`, Redis fixture.

Use host/port (6379), TLS, database number and optional sealed ACL username
and password. Build typed connection options, connect and require `PONG`.
The optional read is `EXISTS` on one key. Never accept free-form commands,
pipelines or Lua. Own the I/O driver or prove its handle closes the live
socket on timeout. The fixture ACL grants only required handshake commands,
`PING` and one scoped `EXISTS` permission.

- [x] **Steps 1–5:** fail tests with fake RESP peers for `PONG`, missing
  key, malformed reply and stalled authentication. Verify real ACL behaviour
  with `redis:7.4-alpine` in CI using TLS-only port 6379, a generated ACL
  file, and one seeded key. Assert a denied write and no retry after timeout.
  Implement, pass, commit G2f.

### Task 5.8: SMTP

**Files:** `src/probe/smtp.rs`, `tests/phase5_smtp.rs`.

Use host and port, with `plain`, `starttls` or `implicit_tls` selected
explicitly. Read a complete `220` banner and successful multiline
`250` EHLO. For STARTTLS require the advertised capability and a `220`
reply to `STARTTLS`, then perform verified TLS and repeat EHLO. Report
the TLS leaf and close. Limit reply lines and bytes. Never authenticate,
send mail or pass greeting text to diagnostics.

- [x] **Steps 1–5:** fake TCP servers for multiline replies, no STARTTLS,
  negative upgrade, valid TLS leaf, bad certificate and a peer that trickles
  a line across the deadline. Implement, pass, commit G2g.

### Task 5.9: gRPC keyword

**Files:** `src/probe/grpc_keyword.rs`, `tests/phase5_grpc_keyword.rs`.

Use address, service and method, explicit TLS, bounded protobuf schema,
JSON request, keyword and inverse match. Seal authorization metadata and
any sensitive request input. Accept a bounded uploaded descriptor set or
compile supplied proto files during validation with an in-memory resolver
on a bounded worker, limiting source size, files, import graph and nesting.
Resolve imports only from the upload and built-in well-known types.
Prepare descriptors before the timed check. Use a dynamic unary codec,
propagate the remaining deadline as a gRPC timeout and enforce a 2 MiB
decode limit. On `OK`, match the keyword in the JSON representation of
the decoded message. Treat trailers, status details and output as private.

- [x] **Steps 1–5:** use a local HTTP/2 gRPC fixture with unary frames and
  trailers. Fail tests on keyword mismatch, inverted match, non-OK trailers,
  invalid schema or streaming method, oversized message, trust failure and
  missing final trailers across the deadline. Implement, pass, commit G2h.

### Task 5.10: MQTT

**Files:** `src/probe/mqtt.rs`, `tests/phase5_mqtt.rs`.

Use MQTT 3.1.1 over TCP/TLS, optional sealed credentials, and optional exact
topic and expected UTF-8 payload. For a connection check, `Up` requires
successful CONNACK. For a topic check, use a unique clean-session client,
subscribe at QoS 0, require successful SUBACK and match one bounded message
on that topic. Retained matching messages count. Disable reconnect and
publish. Poll the event loop only while the attempt is alive.

- [x] **Steps 1–5:** fake brokers for refused CONNACK, successful connection,
  denied subscription, retained match, wrong topic/payload, oversized packet
  and silence after SUBACK. Implement, pass, commit G2i.

### Task 5.11: RabbitMQ

**Files:** `src/probe/rabbitmq.rs`, `tests/phase5_rabbitmq.rs`.

Use host, port, virtual host, TLS and sealed credentials. Require successful
AMQP 0-9-1 authentication, virtual host open and channel open. Close
within the budget and prove the connection's read/write workers are
cancelled when a peer stalls during open or close. No queue declaration,
consumption or publish. A probe account needs permission to open the
fixture virtual host.

- [x] **Steps 1–5:** fake the AMQP handshake and channel-open replies.
  Cover refused authentication or virtual host, stalled open/close and
  a negative AMQPS certificate case. Use `rabbitmq:4-alpine` in CI if the
  fake cannot independently demonstrate worker cleanup or interoperability.
  Load one virtual host and an unprivileged user, configure AMQPS on 5671
  with the fixture CA and wait for `rabbitmq-diagnostics -q ping` before
  checking success and refusal. Implement, pass, commit G2j.

### Task 5.12: Kafka producer

**Files:** `src/probe/kafka_producer.rs`, `tests/phase5_kafka_producer.rs`, Kafka fixture.

Use `krafka` behind `probe-kafka-producer`. The feature may run in CI
while qualification is in progress. Enable it in a published image only
after `kafka_producer_stops_by_deadline` passes on the release revision.

Use explicit bootstrap addresses, a pre-created monitoring topic and
partition, TLS and optional sealed SCRAM credentials. Publish one small
synthetic record of bounded size. `Up` requires `Acks::All` and an
acknowledged offset, with no compression or client telemetry. Keep
idempotence on for internal retries and bound the queue to one probe record.
Set `allow_auto_create_topics(false)`. Coordinate request, delivery and
block timeouts with an earlier cutoff that leaves time for
`Producer::close_with` to close the worker. Dropping a producer can keep
sending. Prove that timeout does not leave reconnects or sends running.
Require an ACL scoped to the dedicated topic and idempotent write when
the broker requires it. Document a short topic retention period.

- [x] **Steps 1–5:** for `kafka_producer_stops_by_deadline`, fake a stalled
  broker at metadata and produce stages and check that reconnects and sends
  stop by the attempt deadline. In public CI run
  `apache/kafka:4.1.2` as one KRaft broker/controller, with an internal
  controller listener and a `SASL_SSL` SCRAM-SHA-256 client listener
  advertised to the runner through its mapped port. Use a generated CA
  and fixture users. Enable `StandardAuthorizer`, reserve a bootstrap
  admin, disable broker topic auto-creation and set replication factors
  and minimum in-sync replicas to 1. Provision a one-partition probe
  topic and its ACLs before running the probe. Assert a real offset by
  reading the fixture topic with separate test credentials. Cover wrong
  auth and missing topic without auto-creation. Implement, pass, commit G2k.

### Task 5.13: RADIUS

**Files:** `src/probe/radius.rs`, `tests/phase5_radius.rs`.

Use host, UDP port (1812), sealed username/password and shared secret.
Send one PAP `Access-Request` with a fresh request authenticator and a
Message-Authenticator. Use the crate's packet codec and verification
helpers, with a bounded RFC 2865 PAP transform using `md-5`. Only a
matching `Access-Accept` with both valid authenticators is `Up`. An
authenticated reject/challenge is `Down`. Ignore unmatched or invalid
packets within the original deadline. Fail closed if Message-Authenticator
is missing or duplicated. Explain that UDP RADIUS belongs on a trusted
network and that peer support for Message-Authenticator is required.

- [x] **Steps 1–5:** fake from independent packet vectors for authenticated
  accept and reject, wrong peer/identifier, missing or invalid authenticator,
  malformed attribute lengths and deadline on silence. Prove that reply
  attributes are never emitted. Implement, pass, commit G2l.

### Task 5.14: SIP OPTIONS

**Files:** `src/probe/sip_options.rs`, `tests/phase5_sip_options.rs`.

Use a target SIP URI, UDP/TCP/TLS transport, explicit host/port and allowed
final status codes (default 200). Send only `OPTIONS` and match branch,
Call-ID and CSeq/method on a final response. Ignore provisional replies.
Bound message framing via header and Content-Length limits before parsing,
use verified TLS for the TLS mode, and keep the status reason and body out
of messages. A redirect or authentication challenge does not cause a
follow-up request. No registration or call initiation.

- [x] **Steps 1–5:** fake UDP/TCP/TLS peers for matched and mismatched
  responses, provisional then final, invalid framing, invalid certificate
  and deadline after an incomplete stream reply. Implement, pass, commit G2m.

### Task 5.15a: WebSocket upgrade

**Files:** `src/probe/websocket_upgrade.rs`, `tests/phase5_websocket_upgrade.rs`.

Use `ws` or `wss` URL, optional write-only request credentials and optional
expected subprotocol. Bound the HTTP/1.1 handshake bytes and use
`client_async` to verify the RFC 6455 upgrade including `Sec-WebSocket-Accept`.
`Up` requires a valid `101` and the selected subprotocol when configured.
Report the verified WSS leaf and drop the connection on completion. Do not
follow redirects or start a WebSocket message exchange.

- [x] **Steps 1–5:** fake peers for valid upgrade, wrong accept header,
  unexpected subprotocol, redirect, TLS mismatch and oversized/stalled
  handshake. Implement, pass, commit G2n.

### Task 5.15b: per-monitor HTTP and SOCKS proxies

**Files:** `src/probe/proxy.rs`, `tests/phase5_proxy.rs`.

Expose none, HTTP, HTTPS, SOCKS4/4a and SOCKS5/5h for `http`, `keyword`
and `json-query`. Normalise the `socks` import alias to SOCKS5 with proxy DNS
(`socks5h`). Configure host, port and sealed auth separately. Allow HTTP
Basic and SOCKS5 username/password. Reject credentials for SOCKS4/4a.
Reject a configured proxy on unsupported kinds. Disable environment/system
proxy discovery for the explicit path. HTTP uses forward requests and
HTTPS targets use CONNECT over the selected HTTP(S) proxy. Local and
proxy DNS schemes are explicit so remote DNS is never an implicit fallback.

Use a monitor-isolated reqwest client. Reuse phase 1 HTTP spec, comparison
and limits with a proxy transport adapter. Follow the existing redirect
policy under the same deadline, removing origin credentials on cross-origin
redirect and keeping proxy authentication on the proxy hop. Read the
target leaf through reqwest response `TlsInfo` with `tls_info(true)` and
feed it to the phase 1 certificate extraction helper. Prove target/proxy
leaf distinction with different certificates. If that path cannot supply
the verified target leaf, qualify certificate inspection over the same
proxy under the same deadline before advertising expiry support. No direct
certificate dial. The existing direct HTTP dispatch remains in phase 1.

- [x] **Steps 1–5:** fake forward/CONNECT and SOCKS servers. Check HTTPS
  to the proxy, credentials on their proper hops, HTTP/keyword/JSON
  through the proxy, local versus proxy DNS, IPv4/IPv6 rules, redirects,
  bad credentials, no direct fallback, target leaf versus proxy leaf,
  organisation isolation and timeout spent across proxy and upstream.
  Implement, pass, commit G2o.

### Task 5.16: CI and image qualification

**Files:** Modify `.github/workflows/phase5-probes.yml`, existing build and
image workflow, `Dockerfile` if feature wiring needs it, and release/migration
documentation. Add integration acceptance tests for mixed build capabilities.

Run all fake-peer tests on public CI without services. Run each required
service fixture as a separate public Linux job using an ephemeral container
with the upstream tag above resolved to an immutable digest before merging.
Keep generated credentials and CA keys on the runner. Expose fixture ports
on runner loopback only, use authenticated health checks with a bounded
readiness loop and remove containers, ports and volumes when the job ends.
Keep credentials out of command traces, logs and artifacts. Use
test-generated secrets and certificates, and run from ordinary pull requests
with read-only repository permissions and no repository secrets. Use live
services only for interoperability and backend access-control assertions.

- [ ] **Step 1:** run `cargo fmt --all --check`, locked clippy and tests on
  minimal, each enabled probe feature and the combined feature set. Test
  mixed server/agent capabilities and run relevant fixtures on the exact
  revision proposed for merge.
- [ ] **Step 2:** build stripped static musl releases with the same toolchain,
  target triple, profile, lockfile and flags. Compare the phase 4 baseline,
  the phase 5 minimal binary, every feature in isolation and the proposed
  published combination. For a built-in type, isolate its delta against
  the pre-type baseline or an equivalent temporary CI comparison build.
  Record binary bytes, compressed image size and RSS for 20 monitors.
  Inspect `file` and `readelf` for static linking (no interpreter or
  `DT_NEEDED`), inspect `cargo tree -e features` and check transitive licences
  and advisories. Smoke-test both roles in the non-root image.
- [ ] **Step 3:** choose release features from the measured image size and
  RSS, with the design's 40 MB and 100 MB targets. If the candidate image
  exceeds 40 MB, publish two variants. The default contains the lightweight
  probes and `full` adds the qualified optional probes. Both variants
  exclude the SQL Server Developer fixture, and either can include Kafka
  only after its shutdown-by-deadline test passes. Document capabilities
  by build, flags, TLS caveats and supported migration fields.
- [x] **Step 4:** rerun each selected release build and the sparse agent build.
  Confirm each kind can be authored, assigned and exercised from its normal
  entry point, with public results constrained by the existing allow-list.
- [ ] **Step 5:** commit and open pull request G3.

## Certificate expiry decision

Record the verified target leaf on PostgreSQL, MongoDB, Redis, SMTP
(STARTTLS and implicit TLS), gRPC keyword, MQTT, RabbitMQ, SIP over TLS
and WSS. HTTP, keyword and JSON query through a proxy record the verified
HTTPS origin leaf. An HTTPS proxy protecting a plaintext origin does not
supply an origin expiry date.

MySQL/MariaDB, SQL Server and Kafka can verify TLS but report no leaf.
SNMP and UDP RADIUS have no TLS certificate. Plaintext and skipped
verification do not produce phase 5 expiry data. See
[monitor operations](../operations/phase5-monitors.md) for mode details.

The full-graph licence gate covers the direct licences above and the
permissive transitive licences in `deny.toml`, including Unicode data,
WebPKI root certificates and the Kafka compression graph.

## Release build decision

Use the standard image tag for the candidate with all ten optional features.
The compressed image and peak RSS are below 40 MB and 100 MB respectively
on both qualification architectures. Keep the sparse image available
through the Dockerfile feature argument. The Kafka worker deadline and the
non-root server and agent checks are part of the image job.

The image run on commit `741314b` measured these bytes with 20 active
monitors against synthetic peers.

| Build | Architecture | Compressed OCI bytes | Peak server RSS in bytes |
|---|---|---:|---:|
| Standard | amd64 | 15459862 | 44298240 |
| Standard | arm64 | 14719811 | 34082816 |
| Sparse | amd64 | 10704252 | 26599424 |
| Sparse | arm64 | 10125705 | 22122496 |

Both architectures exercised the private agent, including Kafka worker
reaping and MongoDB's Unix relay with a read-only root filesystem.

The jiff migration removed chrono and chrono-tz and retired the exceptions
for their maintenance notices (RUSTSEC-2026-0543 and RUSTSEC-2026-0555).

### Binary size history

CI no longer rebuilds the frozen revisions of phase 4 and of the built-in types,
because their size cannot change. Their last measurement, on 27 December 2026,
for a stripped `x86_64-unknown-linux-musl` release:

| Build | Revision | Bytes | Difference |
|---|---|---:|---:|
| Phase 4 | `0cf846f` | 21357496 | |
| Before the built-in types | `885ca98` | 23225400 | |
| RADIUS | `f051bb3` | 23624504 | +399104 |
| HTTP and SOCKS proxies | `6f0572e` | 23673656 | +49152 |
| SMTP | `90e80a1` | 23735096 | +61440 |
| WebSocket upgrade | `bcdee7f` | 23870264 | +135168 |
| SIP OPTIONS | `0a7e564` | 24034104 | +163840 |
| Before removing reqwest's own TLS provider | `01cfadf` | 24054584 | |

On the same day, the build without optional features took 30088760 bytes and the
published one 40582584. CI still measures both, and every optional feature.
