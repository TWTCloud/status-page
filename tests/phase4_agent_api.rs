use async_trait::async_trait;
use axum::body::{to_bytes, Body, Bytes};
use axum::http::{header, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use futures_util::{poll, stream};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use status_page::collector_contract::{
    fakes, fixtures, AckOutcome, AgentAuthorization, AgentConfiguration, AgentGrant, AgentPrincipal, BatchAck, BeatAck,
    BeatEnvelope, Capabilities, ConfigRead, ConfigRevision, ExecutionSnapshot, HeartbeatIngestion, MaintenanceRule,
    MaintenanceSchedule, ProtocolError, ProtocolResult, ReceivedBatch, UpdateFailure, HEARTBEATS_PATH, KINDS_HEADER,
    MAX_BATCH_BEATS, MAX_BATCH_BYTES, MONITORS_PATH, OPTIONS_HEADER, POLL_TIMEOUT, PROTOCOL_HEADER, REPLAY_HORIZON_S,
    TARGETS_HEADER, UPDATE_FAILED_HEADER, UPDATE_HEADER, VERSION_HEADER,
};
use status_page::http::admin::{credential_digest, AdminState, SESSION_COOKIE};
use status_page::http::agents;
use status_page::store::{OrgScope, Store};
use status_page::target_policy::TargetRules;
use status_page::update_docker::FailureReason;
use std::collections::HashMap;
use std::convert::Infallible;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::Notify;
use tower::ServiceExt;
use uuid::Uuid;

const NOW: i64 = fixtures::NOW;
const PRIMARY: i64 = 10;
const OTHER: i64 = 11;
const SHARED: i64 = 12;

fn config(collector: i64, revision: i64) -> ConfigRead {
    let mut snapshot: ExecutionSnapshot = serde_json::from_value(fixtures::snapshot()).unwrap();
    snapshot.collector_id = collector;
    snapshot.revision = ConfigRevision(revision);
    if collector == OTHER {
        snapshot.assignments[0].settings.monitor_id = 2;
        snapshot.assignments[0].settings.org_id = 2;
    }
    ConfigRead {
        snapshot,
        etag: format!("\"policy-{revision}\""),
    }
}

struct Ports {
    agents: HashMap<i64, fakes::Agent>,
    expires: AtomicI64,
    pause_subscribe: AtomicBool,
    subscribe: Notify,
    replace_at_contact: Mutex<Option<ConfigRead>>,
    assignment_generation: AtomicI64,
    fail_ingest: AtomicBool,
    order: Mutex<Option<String>>,
    reported: Mutex<Vec<UpdateFailure>>,
    rules: Mutex<Option<TargetRules>>,
    writes: Mutex<Writes>,
}

#[derive(Default)]
struct Writes {
    receipts: HashMap<Uuid, BeatEnvelope>,
    contact: Option<i64>,
    calls: usize,
}

#[async_trait]
impl AgentAuthorization for Ports {
    async fn authorize(&self, digest: [u8; 32], now: i64) -> ProtocolResult<AgentGrant> {
        if now < self.expires.load(Relaxed) {
            for agent in self.agents.values() {
                if let Ok(grant) = agent.authorize(digest, now).await {
                    return Ok(grant);
                }
            }
        }
        Err(ProtocolError::Unauthorized)
    }
}

impl Ports {
    fn agent(&self, grant: &AgentGrant) -> &fakes::Agent {
        &self.agents[&grant.principal.collector_id]
    }
}

#[async_trait]
impl AgentConfiguration for Ports {
    async fn read(&self, grant: &AgentGrant, caps: &Capabilities, now: i64) -> ProtocolResult<ConfigRead> {
        let mut read = self.agent(grant).read(grant, caps, now).await?;
        if !caps.supports_kind("http") {
            read.snapshot.assignments.clear();
        }
        Ok(read)
    }

    async fn wait_for_change(&self, grant: &AgentGrant, after: ConfigRevision) -> ProtocolResult<()> {
        if self.pause_subscribe.load(Relaxed) {
            self.subscribe.notified().await;
        }
        self.agent(grant).wait_for_change(grant, after).await
    }

    async fn record_contact(&self, grant: &AgentGrant, revision: ConfigRevision, now: i64) -> ProtocolResult<bool> {
        if let Some(replacement) = self.replace_at_contact.lock().unwrap().take() {
            self.agent(grant).replace(replacement);
        }
        self.agent(grant).record_contact(grant, revision, now).await
    }

    async fn update_failed(&self, _: &AgentGrant, failure: &UpdateFailure, _: i64) -> ProtocolResult<()> {
        self.reported.lock().unwrap().push(failure.clone());
        self.order.lock().unwrap().take_if(|order| *order == failure.version);
        Ok(())
    }

    async fn requested_update(&self, _: &AgentGrant) -> ProtocolResult<Option<String>> {
        Ok(self.order.lock().unwrap().clone())
    }

    async fn target_rules(&self, _: &AgentGrant) -> ProtocolResult<Option<TargetRules>> {
        Ok(self.rules.lock().unwrap().clone())
    }
}

#[async_trait]
impl HeartbeatIngestion for Ports {
    async fn ingest(&self, grant: &AgentGrant, batch: ReceivedBatch) -> ProtocolResult<BatchAck> {
        fakes::Ingestion(|grant: &AgentGrant, batch: ReceivedBatch| {
            let (now, batch) = batch.into_parts();
            let mut writes = self.writes.lock().unwrap();
            writes.calls += 1;
            if self.fail_ingest.load(Relaxed) {
                return Err(ProtocolError::Unavailable);
            }
            let monitor = match grant.principal.authority {
                status_page::collector_contract::AgentAuthority::Organisation(scope) => scope.org_id,
                _ => panic!("expected private collectors"),
            };
            let results = batch
                .beats
                .into_iter()
                .map(|beat| {
                    let uuid = beat.uuid();
                    let outcome = if beat.monitor_id != monitor
                        || beat.generation.get() != self.assignment_generation.load(Relaxed)
                        || !beat.admissible_at(now)
                    {
                        AckOutcome::Refused
                    } else if let Some(previous) = writes.receipts.get(&uuid) {
                        if previous == &beat {
                            AckOutcome::Duplicate
                        } else {
                            AckOutcome::Refused
                        }
                    } else {
                        writes.receipts.insert(uuid, beat);
                        AckOutcome::Accepted
                    };
                    BeatAck { uuid, outcome }
                })
                .collect();
            writes.contact = Some(now);
            Ok(BatchAck { results, replay: None })
        })
        .ingest(grant, batch)
        .await
    }
}

struct Fixture {
    app: Router,
    ports: Arc<Ports>,
    clock: Arc<AtomicI64>,
    primary: String,
    other: String,
    shared: String,
    _dir: TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let clock = Arc::new(AtomicI64::new(NOW));
        let admin = AdminState::new(store).with_clock({
            let clock = clock.clone();
            move || clock.load(Relaxed)
        });
        let primary = Uuid::new_v4().simple().to_string();
        let other = Uuid::new_v4().simple().to_string();
        let shared = Uuid::new_v4().simple().to_string();
        let private = |collector, org_id| AgentPrincipal::private(collector, OrgScope { org_id });
        let ports = Arc::new(Ports {
            agents: [
                (private(PRIMARY, 1), &primary),
                (private(OTHER, 2), &other),
                (AgentPrincipal::shared(SHARED), &shared),
            ]
            .into_iter()
            .map(|(principal, credential)| {
                let collector = principal.collector_id;
                let grant = AgentGrant::new(principal, credential_digest(credential));
                (collector, fakes::Agent::new(grant, config(collector, 1)))
            })
            .collect(),
            expires: AtomicI64::new(i64::MAX),
            pause_subscribe: AtomicBool::new(false),
            subscribe: Notify::new(),
            replace_at_contact: Mutex::default(),
            assignment_generation: AtomicI64::new(1),
            fail_ingest: AtomicBool::new(false),
            order: Mutex::default(),
            reported: Mutex::default(),
            rules: Mutex::default(),
            writes: Mutex::default(),
        });
        let app = agents::router(admin, ports.clone(), ports.clone(), ports.clone()).unwrap();
        Self {
            app,
            ports,
            clock,
            primary,
            other,
            shared,
            _dir: dir,
        }
    }

    fn send(&self, request: Request<Body>) -> impl Future<Output = Response> + use<> {
        let service = self.app.clone().oneshot(request);
        async { service.await.unwrap() }
    }

    fn get(&self, etag: Option<&str>) -> impl Future<Output = Response> + use<> {
        self.send(poll_request(&self.primary, etag))
    }

    fn upload(&self, batch: Value) -> impl Future<Output = Response> + use<> {
        self.send(upload_request(&self.primary, Body::from(batch.to_string())))
    }

    fn contact(&self) -> Option<i64> {
        self.ports.agents[&PRIMARY].last_contact_at()
    }

    fn replace(&self, config: ConfigRead) {
        self.ports.agents[&PRIMARY].replace(config);
    }
}

fn poll_request(credential: &str, etag: Option<&str>) -> Request<Body> {
    let mut request = Request::get(MONITORS_PATH)
        .header(header::AUTHORIZATION, format!("Bearer {credential}"))
        .header(PROTOCOL_HEADER, "2, 1")
        .header(VERSION_HEADER, "1.2.3")
        .header(KINDS_HEADER, "http, future-kind")
        .header(OPTIONS_HEADER, "proxy");
    if let Some(etag) = etag {
        request = request.header(header::IF_NONE_MATCH, etag);
    }
    request.body(Body::empty()).unwrap()
}

fn upload_request(credential: &str, body: Body) -> Request<Body> {
    Request::post(HEARTBEATS_PATH)
        .header(header::AUTHORIZATION, format!("Bearer {credential}"))
        .header(PROTOCOL_HEADER, "1")
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(body)
        .unwrap()
}

fn etag(response: &Response) -> String {
    response.headers()[header::ETAG].to_str().unwrap().to_owned()
}

async fn decode<T: DeserializeOwned>(response: Response) -> T {
    let bytes = to_bytes(response.into_body(), MAX_BATCH_BYTES).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn problem(response: Response, status: StatusCode, code: &str) {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/problem+json");
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    if status == StatusCode::UNAUTHORIZED {
        assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
    }
    let body: Value = decode(response).await;
    assert_eq!(body["type"], "about:blank");
    assert_eq!(body["status"], status.as_u16());
    assert_eq!(body["code"], code);
}

fn empty_batch() -> Value {
    json!({"sent_at":NOW, "queue":{"pending":0, "bytes":0, "dropped_total":0}, "beats":[]})
}

#[tokio::test]
async fn snapshot_and_etag_cover_representation_and_policy() {
    let f = Fixture::new().await;
    tokio::time::pause();
    let first = f.get(None).await;
    assert_eq!(first.status(), StatusCode::OK);
    let first_etag = etag(&first);
    assert!(first_etag.starts_with('"') && first_etag.ends_with('"'));
    assert_eq!(first.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(first.headers()[PROTOCOL_HEADER], "1");
    assert_eq!(first.headers()["ratelimit-policy"], "\"admin\";q=120;w=60");
    let snapshot: Value = decode(first).await;
    assert_eq!(
        snapshot,
        serde_json::to_value(config(PRIMARY, 1).snapshot.wire()).unwrap()
    );
    assert_eq!(f.contact(), Some(NOW));

    let mut changed = config(PRIMARY, 1);
    changed.snapshot.assignments[0]
        .settings
        .maintenance
        .push(MaintenanceRule {
            time_zone: "UTC".into(),
            schedule: MaintenanceSchedule::Manual,
            started_at: Some(NOW),
            ended_at: None,
        });
    f.replace(changed.clone());
    let response = f.get(Some(&first_etag)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let maintenance_etag = etag(&response);
    assert_ne!(maintenance_etag, first_etag);
    let body: ExecutionSnapshot = decode(response).await;
    assert_eq!(body.assignments[0].settings.maintenance[0].started_at, Some(NOW));

    changed.etag = "\"effective-policy-updated\"".into();
    f.replace(changed);
    let policy = f.get(Some(&maintenance_etag)).await;
    assert_eq!(policy.status(), StatusCode::OK);
    let policy_etag = etag(&policy);
    assert_ne!(policy_etag, maintenance_etag);
    f.clock.store(NOW + 1, Relaxed);
    let mut queued = empty_batch();
    queued["queue"]["dropped_total"] = 1.into();
    assert_eq!(f.upload(queued).await.status(), StatusCode::OK);
    assert_eq!(etag(&f.get(None).await), policy_etag);

    let mut request = poll_request(&f.primary, Some(&policy_etag));
    request
        .headers_mut()
        .insert(KINDS_HEADER, "future-kind".parse().unwrap());
    let response = f.send(request).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_ne!(etag(&response), policy_etag);
    let body: ExecutionSnapshot = decode(response).await;
    assert!(body.assignments.is_empty());
}

#[tokio::test]
async fn an_update_order_reaches_only_a_collector_that_can_apply_it() {
    let f = Fixture::new().await;
    *f.ports.order.lock().unwrap() = Some("1.5.0".into());
    let older = f.get(None).await;
    assert!(!older.headers().contains_key(UPDATE_HEADER), "no self-update option");

    let capable = |failed: Option<&'static str>| {
        let mut request = poll_request(&f.primary, None);
        let options = axum::http::HeaderValue::from_static("proxy,self-update");
        request.headers_mut().insert(OPTIONS_HEADER, options);
        if let Some(failed) = failed {
            let failed = axum::http::HeaderValue::from_static(failed);
            request.headers_mut().insert(UPDATE_FAILED_HEADER, failed);
        }
        f.send(request)
    };
    assert_eq!(capable(None).await.headers()[UPDATE_HEADER], "1.5.0");
    let answered = capable(Some("1.5.0 exited")).await;
    assert!(
        !answered.headers().contains_key(UPDATE_HEADER),
        "the report is taken before the reply"
    );
    assert_eq!(
        *f.ports.reported.lock().unwrap(),
        [UpdateFailure {
            version: "1.5.0".into(),
            reason: Some(FailureReason::Exited),
        }]
    );
}

#[tokio::test]
async fn only_a_shared_collector_receives_the_target_rules() {
    let f = Fixture::new().await;
    let shared = |etag: Option<&str>| f.send(poll_request(&f.shared, etag));
    let open = shared(None).await;
    assert_eq!(open.status(), StatusCode::OK);
    assert!(!open.headers().contains_key(TARGETS_HEADER));

    let rules = r#"{"checks_per_minute":6,"denied_networks":["8.8.8.0/24"]}"#;
    *f.ports.rules.lock().unwrap() = TargetRules::parse(rules);
    assert_eq!(shared(None).await.headers()[TARGETS_HEADER], rules);
    let tag = etag(&open);
    tokio::time::pause();
    let unchanged = shared(Some(&tag)).await;
    assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(
        unchanged.headers()[TARGETS_HEADER],
        rules,
        "without a new configuration"
    );

    let private = f.get(None).await;
    assert_eq!(private.status(), StatusCode::OK);
    assert!(!private.headers().contains_key(TARGETS_HEADER));
}

#[tokio::test]
async fn matching_etag_holds_for_thirty_seconds_and_records_contact() {
    let f = Fixture::new().await;
    let tag = etag(&f.get(None).await);
    tokio::time::pause();
    let mut waiting = pin!(f.get(Some(&tag)));
    assert!(poll!(&mut waiting).is_pending());
    tokio::time::advance(POLL_TIMEOUT - Duration::from_secs(1)).await;
    assert!(poll!(&mut waiting).is_pending());
    assert_eq!(f.contact(), Some(NOW));
    f.clock.store(NOW + 30, Relaxed);
    tokio::time::advance(Duration::from_secs(1)).await;
    let reply = waiting.await;
    assert_eq!(reply.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(etag(&reply), tag);
    assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(reply.headers()[PROTOCOL_HEADER], "1");
    assert!(to_bytes(reply.into_body(), 1).await.unwrap().is_empty());
    assert_eq!(f.contact(), Some(NOW + 30));
}

#[tokio::test]
async fn relevant_commit_wakes_poll_including_before_subscription() {
    for before_subscription in [false, true] {
        let f = Fixture::new().await;
        let tag = etag(&f.get(None).await);
        tokio::time::pause();
        let started = tokio::time::Instant::now();
        f.ports.pause_subscribe.store(before_subscription, Relaxed);
        let mut waiting = pin!(f.get(Some(&tag)));
        assert!(poll!(&mut waiting).is_pending());
        let mut moved = config(PRIMARY, 2);
        moved.snapshot.assignments.clear();
        f.replace(moved);
        if before_subscription {
            f.ports.subscribe.notify_one();
        }
        let reply = waiting.await;
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert_eq!(reply.status(), StatusCode::OK);
        assert_ne!(etag(&reply), tag);
        let snapshot: ExecutionSnapshot = decode(reply).await;
        assert!(snapshot.assignments.is_empty());
        assert_eq!(snapshot.revision, ConfigRevision(2));
        tokio::time::resume();
    }
}

#[tokio::test]
async fn released_poll_rechecks_grant() {
    let f = Fixture::new().await;
    let tag = etag(&f.get(None).await);
    tokio::time::pause();
    let mut waiting = pin!(f.get(Some(&tag)));
    assert!(poll!(&mut waiting).is_pending());
    f.ports.expires.store(NOW + 1, Relaxed);
    f.clock.store(NOW + 1, Relaxed);
    f.replace(config(PRIMARY, 2)); // Releases the poll without revoking the fixture's stored grant.
    problem(waiting.await, StatusCode::UNAUTHORIZED, "unauthorized").await;
    assert_eq!(f.contact(), Some(NOW));

    f.ports.expires.store(NOW + 2, Relaxed);
    f.replace(config(PRIMARY, 1));
    let mut waiting = pin!(f.get(Some(&tag)));
    assert!(poll!(&mut waiting).is_pending());
    f.clock.store(NOW + 2, Relaxed);
    tokio::time::advance(POLL_TIMEOUT).await;
    problem(waiting.await, StatusCode::UNAUTHORIZED, "unauthorized").await;
    assert_eq!(f.contact(), Some(NOW));
}

#[tokio::test]
async fn assignment_change_at_contact_retries_before_returning_snapshot() {
    let f = Fixture::new().await;
    let mut moved = config(PRIMARY, 2);
    moved.snapshot.assignments.clear();
    *f.ports.replace_at_contact.lock().unwrap() = Some(moved);
    let response = f.get(None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let snapshot: ExecutionSnapshot = decode(response).await;
    assert_eq!(snapshot.revision, ConfigRevision(2));
    assert!(snapshot.assignments.is_empty());
    assert_eq!(f.contact(), Some(NOW));
}

#[tokio::test]
async fn invalid_config_projection_never_leaves_the_router() {
    let f = Fixture::new().await;
    let mut foreign_scope = config(PRIMARY, 1);
    foreign_scope.snapshot.assignments[0].settings.org_id = 2;
    for snapshot in [config(OTHER, 1), foreign_scope] {
        f.replace(snapshot);
        problem(f.get(None).await, StatusCode::INTERNAL_SERVER_ERROR, "internal_error").await;
        assert_eq!(f.contact(), None);
    }
}

#[tokio::test]
async fn agent_scope_is_collector_bound() {
    let f = Fixture::new().await;
    let first = f.get(None).await;
    let foreign = f.send(poll_request(&f.other, Some(&etag(&first)))).await;
    assert_eq!(foreign.status(), StatusCode::OK);
    assert_ne!(etag(&first), etag(&foreign));
    let scoped: ExecutionSnapshot = decode(foreign).await;
    assert_eq!(scoped.collector_id, OTHER);
    assert_eq!(scoped.assignments[0].settings.org_id, 2);

    let mut batch = fixtures::batch();
    batch["beats"][0]["monitor_id"] = 2.into();
    let mut missing = batch["beats"][0].clone();
    missing["monitor_id"] = 999.into();
    batch["beats"].as_array_mut().unwrap().push(missing);
    let response = f.upload(batch).await;
    assert_eq!(response.status(), StatusCode::OK);
    let ack: BatchAck = decode(response).await;
    assert_eq!(ack.results[0], ack.results[1]);
    assert_eq!(ack.results[0].outcome, AckOutcome::Refused);
    assert!(f.ports.writes.lock().unwrap().receipts.is_empty());

    let mut injected = fixtures::batch();
    injected["beats"][0]["org_id"] = 2.into();
    problem(
        f.upload(injected).await,
        StatusCode::BAD_REQUEST,
        "invalid_heartbeat_batch",
    )
    .await;

    let unbound = Uuid::new_v4().simple().to_string();
    let mut cookie_only = poll_request(&f.primary, None);
    cookie_only.headers_mut().remove(header::AUTHORIZATION);
    cookie_only.headers_mut().insert(
        header::COOKIE,
        format!("{SESSION_COOKIE}={}", Uuid::new_v4().simple()).parse().unwrap(),
    );
    let mut mixed = poll_request(&f.primary, None);
    mixed
        .headers_mut()
        .insert(header::COOKIE, "preference=en".parse().unwrap());
    for req in [poll_request(&unbound, None), cookie_only, mixed] {
        problem(f.send(req).await, StatusCode::UNAUTHORIZED, "unauthorized").await;
    }
    problem(
        f.send(upload_request(&unbound, Body::from(fixtures::batch().to_string())))
            .await,
        StatusCode::UNAUTHORIZED,
        "unauthorized",
    )
    .await;
    let mut query = poll_request(&f.primary, None);
    *query.uri_mut() = format!("{MONITORS_PATH}?access_token").parse().unwrap();
    problem(f.send(query).await, StatusCode::BAD_REQUEST, "unexpected_agent_query").await;
}

#[tokio::test]
async fn batch_clock_bounds_and_ordered_terminal_outcomes() {
    let f = Fixture::new().await;
    for sent_at in [NOW - 61, NOW + 61, i64::MIN, i64::MAX] {
        let mut batch = fixtures::batch();
        batch["sent_at"] = sent_at.into();
        problem(
            f.upload(batch).await,
            StatusCode::UNPROCESSABLE_ENTITY,
            "agent_clock_skew",
        )
        .await;
    }
    assert_eq!(f.ports.writes.lock().unwrap().calls, 0);

    let mut batch = fixtures::batch();
    batch["sent_at"] = (NOW - 60).into();
    let mut history = batch["beats"][0].clone();
    history["observed_at"] = (NOW - REPLAY_HORIZON_S as i64).into();
    let mut future = history.clone();
    let future_id = Uuid::new_v4();
    future["uuid"] = json!(future_id);
    future["observed_at"] = (NOW + 61).into();
    let mut too_old = history.clone();
    let old_id = Uuid::new_v4();
    too_old["uuid"] = json!(old_id);
    too_old["observed_at"] = (NOW - REPLAY_HORIZON_S as i64 - 1).into();
    batch["beats"] = json!([history, future, history, too_old]);
    let response = f.upload(batch).await;
    assert_eq!(response.status(), StatusCode::OK);
    let ack: BatchAck = decode(response).await;
    assert_eq!(ack.results.len(), 4);
    assert_eq!(ack.results[0].uuid, ack.results[2].uuid);
    assert_eq!(
        ack.results[1],
        BeatAck {
            uuid: future_id,
            outcome: AckOutcome::Refused
        }
    );
    assert_eq!(
        ack.results[3],
        BeatAck {
            uuid: old_id,
            outcome: AckOutcome::Refused
        }
    );
    assert_eq!(ack.results[0].outcome, AckOutcome::Accepted);
    assert_eq!(ack.results[2].outcome, AckOutcome::Duplicate);

    f.clock.store(NOW + 1, Relaxed);
    let response = f.upload(empty_batch()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(decode::<BatchAck>(response).await.results.is_empty());
    assert_eq!(f.ports.writes.lock().unwrap().contact, Some(NOW + 1));
}

#[tokio::test]
async fn committed_batch_retry_has_one_effect() {
    let f = Fixture::new().await;
    let mut batch = fixtures::batch();
    f.ports.fail_ingest.store(true, Relaxed);
    problem(
        f.upload(batch.clone()).await,
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
    )
    .await;
    assert!(f.ports.writes.lock().unwrap().receipts.is_empty());
    assert_eq!(f.ports.writes.lock().unwrap().contact, None);

    f.ports.fail_ingest.store(false, Relaxed);
    let committed = f.upload(batch.clone()).await;
    assert_eq!(committed.status(), StatusCode::OK);
    drop(committed); // A committed response lost before the agent reads the acknowledgement.
    f.clock.store(NOW + 75, Relaxed);
    batch["sent_at"] = (NOW + 75).into();
    let reply = f.upload(batch).await;
    assert_eq!(reply.status(), StatusCode::OK);
    let ack: BatchAck = decode(reply).await;
    assert_eq!(ack.results[0].outcome, AckOutcome::Duplicate);
    let writes = f.ports.writes.lock().unwrap();
    assert_eq!(writes.receipts.len(), 1);
    assert_eq!(writes.contact, Some(NOW + 75));
}

#[tokio::test]
async fn stale_assignment_cannot_commit() {
    let f = Fixture::new().await;
    let resume = Arc::new(Notify::new());
    let body = Body::from_stream(stream::once({
        let resume = resume.clone();
        async move {
            resume.notified().await;
            Ok::<_, Infallible>(fixtures::batch().to_string())
        }
    }));
    let mut upload = pin!(f.send(upload_request(&f.primary, body)));
    assert!(poll!(&mut upload).is_pending());
    f.ports.assignment_generation.store(2, Relaxed);
    resume.notify_one();
    let response = upload.await;
    assert_eq!(response.status(), StatusCode::OK);
    let ack: BatchAck = decode(response).await;
    assert_eq!(ack.results[0].outcome, AckOutcome::Refused);
    assert!(f.ports.writes.lock().unwrap().receipts.is_empty());
}

#[tokio::test]
async fn upload_uses_receive_clock_but_rechecks_expired_grant() {
    let f = Fixture::new().await;
    for expires in [i64::MAX, NOW + 150] {
        f.clock.store(NOW, Relaxed);
        f.ports.expires.store(expires, Relaxed);
        let resume = Arc::new(Notify::new());
        let body = Body::from_stream(stream::once({
            let resume = resume.clone();
            async move {
                resume.notified().await;
                Ok::<_, Infallible>(empty_batch().to_string())
            }
        }));
        let mut upload = pin!(f.send(upload_request(&f.primary, body)));
        assert!(poll!(&mut upload).is_pending());
        f.clock.store(NOW + 150, Relaxed);
        resume.notify_one();
        let response = upload.await;
        if expires == i64::MAX {
            assert_eq!(response.status(), StatusCode::OK);
        } else {
            problem(response, StatusCode::UNAUTHORIZED, "unauthorized").await;
        }
    }
    let writes = f.ports.writes.lock().unwrap();
    assert_eq!(writes.calls, 1);
    assert_eq!(writes.contact, Some(NOW));
}

#[tokio::test]
async fn protocol_and_request_limits_precede_ingestion() {
    let f = Fixture::new().await;
    let mut offer = poll_request(&f.primary, None);
    offer.headers_mut().insert(PROTOCOL_HEADER, "2".parse().unwrap());
    problem(
        f.send(offer).await,
        StatusCode::BAD_REQUEST,
        "unsupported_agent_protocol",
    )
    .await;
    let mut offer = poll_request(&f.primary, None);
    offer.headers_mut().append(KINDS_HEADER, "dns".parse().unwrap());
    problem(f.send(offer).await, StatusCode::BAD_REQUEST, "invalid_agent_headers").await;

    let mut request = upload_request(&f.primary, Body::empty());
    request.headers_mut().insert(PROTOCOL_HEADER, "1, 2".parse().unwrap());
    problem(f.send(request).await, StatusCode::BAD_REQUEST, "invalid_agent_headers").await;
    let mut request = upload_request(&f.primary, Body::empty());
    request.headers_mut().remove(header::CONTENT_TYPE);
    problem(
        f.send(request).await,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "expected_json",
    )
    .await;
    let mut batch = fixtures::batch();
    batch["beats"] = json!(vec![batch["beats"][0].clone(); MAX_BATCH_BEATS + 1]);
    problem(
        f.upload(batch.clone()).await,
        StatusCode::BAD_REQUEST,
        "invalid_heartbeat_batch",
    )
    .await;

    let raw = empty_batch().to_string();
    let padding = Bytes::from(vec![b' '; MAX_BATCH_BYTES - raw.len()]);
    let stream = stream::iter([Bytes::from(raw), padding, Bytes::from_static(b" ")].map(Ok::<_, Infallible>));
    problem(
        f.send(upload_request(&f.primary, Body::from_stream(stream))).await,
        StatusCode::PAYLOAD_TOO_LARGE,
        "heartbeat_body_too_large",
    )
    .await;
    assert_eq!(f.ports.writes.lock().unwrap().calls, 0);
    assert_eq!(f.contact(), None);

    batch["beats"].as_array_mut().unwrap().pop();
    let mut raw = batch.to_string();
    raw.push_str(&" ".repeat(MAX_BATCH_BYTES - raw.len()));
    let response = f.send(upload_request(&f.primary, Body::from(raw))).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(decode::<BatchAck>(response).await.results.len(), MAX_BATCH_BEATS);
}

#[tokio::test]
async fn quota_uses_existing_rate_limit_headers() {
    let f = Fixture::new().await;
    for remaining in (0..120).rev() {
        let reply = f.get(None).await;
        assert_eq!(reply.status(), StatusCode::OK);
        assert_eq!(reply.headers()["ratelimit"], format!("\"admin\";a={remaining};w=60"));
    }
    let reply = f.upload(empty_batch()).await;
    assert_eq!(reply.headers()[header::RETRY_AFTER], "60");
    assert_eq!(reply.headers()["ratelimit"], "\"admin\";a=0;w=60");
    problem(reply, StatusCode::TOO_MANY_REQUESTS, "rate_limited").await;
    assert_eq!(f.ports.writes.lock().unwrap().calls, 0);
}

#[tokio::test]
async fn concurrency_is_bounded_per_collector_and_operation() {
    let f = Fixture::new().await;
    let tag = etag(&f.get(None).await);
    tokio::time::pause();
    {
        let mut waiting = pin!(f.get(Some(&tag)));
        assert!(poll!(&mut waiting).is_pending());
        problem(f.get(None).await, StatusCode::SERVICE_UNAVAILABLE, "unavailable").await;
        let mut upload = pin!(f.send(upload_request(
            &f.primary,
            Body::from_stream(stream::pending::<Result<Bytes, Infallible>>()),
        )));
        assert!(poll!(&mut upload).is_pending());
        problem(
            f.upload(empty_batch()).await,
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
        )
        .await;
        let other = f.send(poll_request(&f.other, None)).await;
        assert_eq!(other.status(), StatusCode::OK);
        let other = f
            .send(upload_request(&f.other, Body::from(empty_batch().to_string())))
            .await;
        assert_eq!(other.status(), StatusCode::OK);
    }
    assert_eq!(f.upload(empty_batch()).await.status(), StatusCode::OK);
    assert_eq!(f.get(None).await.status(), StatusCode::OK);
}

#[test]
fn operation_examples_use_the_published_wire_contract() {
    let operations = agents::openapi();
    let get = &operations.iter().find(|op| op.path == MONITORS_PATH).unwrap().operation;
    let post = &operations
        .iter()
        .find(|op| op.path == HEARTBEATS_PATH)
        .unwrap()
        .operation;
    for name in [
        PROTOCOL_HEADER,
        VERSION_HEADER,
        KINDS_HEADER,
        OPTIONS_HEADER,
        "If-None-Match",
    ] {
        let parameter = get["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|header| header["name"] == name)
            .unwrap();
        assert!(parameter["example"].is_string());
    }
    assert_eq!(
        get["responses"]["304"]["headers"][PROTOCOL_HEADER]["schema"]["const"],
        "1"
    );
    assert_eq!(
        get["responses"]["304"]["headers"]["Cache-Control"]["schema"]["const"],
        "no-store"
    );
    assert_eq!(
        get["responses"]["200"]["content"]["application/json"]["example"],
        fixtures::snapshot()
    );
    assert_eq!(post["parameters"][0]["name"], PROTOCOL_HEADER);
    assert_eq!(post["requestBody"]["x-max-body-bytes"], MAX_BATCH_BYTES);
    assert_eq!(
        post["requestBody"]["content"]["application/json"]["example"],
        fixtures::batch()
    );
    assert_eq!(
        post["responses"]["200"]["content"]["application/json"]["example"],
        fixtures::ack()
    );
    assert_eq!(
        post["responses"]["422"]["content"]["application/problem+json"]["example"]["code"],
        "agent_clock_skew"
    );
}
