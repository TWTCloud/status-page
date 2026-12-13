use async_trait::async_trait;
use axum::body::{to_bytes, Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap, HeaderValue, Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use status_page::clock;
use status_page::collector_contract::{
    fixtures, AckOutcome, AgentAuthorization, HeartbeatIngestion, ReceiveClock, OFFLINE_AFTER_S, PUBLIC_UNKNOWN_AFTER_S,
};
use status_page::crypto::Key;
use status_page::engine::{Beat, Sink, Status};
use status_page::error::Result;
use status_page::http::{admin::AdminState, router_with_phase3, snapshot_gateway, AppState};
use status_page::phase3::Phase3;
use status_page::public_snapshot::{Publication, SnapshotStorage};
use status_page::store::{collectors::CollectorStore, Store, StoreSink};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::ops::Range;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;
use url::Url;
use uuid::Uuid;

const NOW: i64 = fixtures::NOW;
const OFFLINE: i64 = NOW + OFFLINE_AFTER_S;
const UNKNOWN: i64 = OFFLINE + PUBLIC_UNKNOWN_AFTER_S;
const HOST: &str = "status.example.com";
const DIGEST: [u8; 32] = [3; 32];

#[derive(Default)]
struct MemorySnapshots {
    manifest: Mutex<Option<Bytes>>,
    generations: Mutex<BTreeMap<Uuid, Bytes>>,
}

#[async_trait]
impl SnapshotStorage for MemorySnapshots {
    async fn manifest(&self, _: &Publication) -> Result<Option<Bytes>> {
        Ok(self.manifest.lock().unwrap().clone())
    }

    async fn generation_range(&self, _: &Publication, generation: Uuid, range: Range<usize>) -> Result<Option<Bytes>> {
        Ok(self
            .generations
            .lock()
            .unwrap()
            .get(&generation)
            .map(|body| body.slice(range)))
    }

    async fn stage_generation(&self, _: &Publication, generation: Uuid, body: Bytes) -> Result<()> {
        self.generations.lock().unwrap().insert(generation, body);
        Ok(())
    }

    async fn commit_manifest(&self, _: &Publication, body: Bytes) -> Result<()> {
        *self.manifest.lock().unwrap() = Some(body);
        Ok(())
    }
}

struct Fixture {
    _directory: tempfile::TempDir,
    store: Store,
    collector: CollectorStore,
    phase3: Phase3,
    live: Router,
    frozen: Router,
    now: Arc<AtomicI64>,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("data")).await.unwrap();
        store
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO account (id, email, password_hash, created_at) VALUES (1, 'owner@example.org', '', 1);
                     INSERT INTO membership VALUES (1, 1, 'owner', 1);
                     INSERT INTO location (id, org_id, name, kind) VALUES (10, 1, 'Private collector name', 'agent');
                     INSERT INTO monitor (
                         id, org_id, name, active, location_id, kind, spec, interval, retry_interval, max_retries,
                         timeout, resend_interval, upside_down, expiry_notification, parent
                     ) VALUES
                         (201, 1, 'Private group name', 1, 1, 'group', x'00', 60, 60, 0, 10, 0, 0, 0, NULL),
                         (202, 1, 'Private remote check', 1, 10, 'http', x'00', 3600, 3600, 0, 10, 0, 0, 0, 201),
                         (203, 1, 'Private local check', 1, 1, 'http', x'00', 60, 60, 0, 10, 0, 0, 0, 201),
                         (204, 1, 'Private pending check', 1, 10, 'http', x'00', 20, 20, 0, 10, 0, 0, 0, NULL);
                     INSERT INTO status_page (id, org_id, public_id, slug, lifecycle, visibility, title, description, locale, footer_links)
                         VALUES (101, 1, 'p-status', 'overview', 'published', 'public', 'Service status', '', 'en', '[]');
                     INSERT INTO page_component (id, org_id, page_id, public_id, monitor_id, name, published) VALUES
                         (401, 1, 101, 'api', 202, 'API', 1),
                         (402, 1, 101, 'checks', 201, 'Checks', 1),
                         (403, 1, 101, 'pending', 204, 'Pending service', 1);",
                )?;
                tx.execute(
                    "INSERT INTO api_token (org_id, name, hash, scope, agent_id, issued_by)
                     VALUES (1, 'Fixture', ?1, 'agent', 10, 1)",
                    [DIGEST.as_slice()],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let key = Key::from_bytes(&[8; 32]);
        let now = Arc::new(AtomicI64::new(NOW));
        let clock = {
            let now = now.clone();
            Arc::new(move || now.load(Ordering::Relaxed))
        };
        let collector = CollectorStore::with_clock(store.clone(), key.clone(), {
            let clock = clock.clone();
            move || clock()
        });
        let phase3 = Phase3::new(
            store.clone(),
            &key,
            Url::parse("https://status.example.com/").unwrap(),
            vec![],
            Some(Arc::new(MemorySnapshots::default())),
            clock,
        )
        .unwrap();
        let live = router_with_phase3(
            AppState { store: store.clone() },
            AdminState::new(store.clone()),
            &phase3,
        );
        let frozen = snapshot_gateway(&phase3).unwrap();
        Self {
            _directory: directory,
            store,
            collector,
            phase3,
            live,
            frozen,
            now,
        }
    }

    fn set_time(&self, now: i64) {
        self.now.store(now, Ordering::Relaxed);
    }

    async fn remote_beat(&self, now: i64, observed_at: i64, status: &str, replay: bool) {
        self.set_time(now);
        let generation: i64 = self
            .store
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT assignment_generation FROM monitor WHERE org_id = 1 AND id = 202",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        let mut batch = fixtures::batch();
        batch["sent_at"] = now.into();
        batch["queue"]["oldest_observed_at"] = observed_at.into();
        if replay {
            batch["replay_id"] = json!(Uuid::new_v4());
        }
        let beat = &mut batch["beats"][0];
        beat["uuid"] = json!(Uuid::new_v4());
        beat["monitor_id"] = 202.into();
        beat["generation"] = generation.into();
        beat["observed_at"] = observed_at.into();
        beat["status"] = status.into();
        beat["diagnostic"] = status.into();
        beat["ping_ms"] = if status == "up" { json!(32) } else { Value::Null };
        let batch = ReceiveClock(now)
            .validate(serde_json::from_value(batch).unwrap(), 1024)
            .unwrap();
        let grant = self.collector.authorize(DIGEST, now).await.unwrap();
        let ack = self.collector.ingest(&grant, batch).await.unwrap();
        assert_eq!(ack.results[0].outcome, AckOutcome::Accepted);
    }

    async fn local_beat(&self, at: i64, status: Status) {
        StoreSink::new(self.store.clone())
            .record(
                Beat {
                    uuid: Uuid::new_v4(),
                    org_id: 1,
                    monitor_id: 203,
                    time: at,
                    status,
                    msg: "Private diagnostic".into(),
                    ping_ms: None,
                    important: true,
                    duration_s: 0,
                    retries: 0,
                },
                None,
            )
            .await
            .unwrap();
    }

    async fn live_json(&self, path: &str) -> Value {
        get(&self.live, path, None).await.json()
    }
}

struct Response {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

impl Response {
    fn json(&self) -> Value {
        assert_eq!(self.status, StatusCode::OK);
        serde_json::from_slice(&self.body).unwrap()
    }
}

async fn get(app: &Router, path: &str, etag: Option<&HeaderValue>) -> Response {
    let mut request = Request::builder()
        .uri(format!("/p/overview/{path}"))
        .header(header::HOST, HOST);
    if let Some(etag) = etag {
        request = request.header(header::IF_NONE_MATCH, etag);
    }
    let mut request = request.body(Body::empty()).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 1], 1234))));
    let (parts, body) = app.clone().oneshot(request).await.unwrap().into_parts();
    Response {
        status: parts.status,
        headers: parts.headers,
        body: to_bytes(body, usize::MAX).await.unwrap(),
    }
}

fn component<'a>(document: &'a Value, id: &str) -> &'a Value {
    document["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == id)
        .unwrap()
}

fn assert_state(value: &Value, status: &str, delayed: bool) {
    assert_eq!(value["status"], status);
    assert_eq!(value["data_delayed"], delayed);
}

#[tokio::test]
async fn public_freshness_agrees_across_routes_and_frozen_generations() {
    let fixture = Fixture::new().await;
    assert_state(&fixture.live_json("components/api.json").await, "unknown", false);
    fixture.remote_beat(NOW - 10, NOW - 10, "up", false).await;
    fixture.remote_beat(NOW, NOW, "down", false).await;
    // Internal collector and monitor details must never appear here.
    fixture
        .store
        .write(|tx| {
            tx.execute(
            "UPDATE collector_contact SET binary_version = 'private-version', pending = 918273 WHERE collector_id = 10",
            [],
        )?;
            tx.execute(
                "UPDATE heartbeat SET msg = 'Private diagnostic' WHERE org_id = 1 AND monitor_id = 202",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let mut baseline_history = None;
    let mut summary_etag = None;
    let mut badge_etag = None;
    for (time, state, delayed, label) in [
        (OFFLINE - 1, "major_outage", false, "Major outage"),
        (OFFLINE, "major_outage", true, "Major outage · Data delayed"),
        (OFFLINE + 1, "major_outage", true, "Major outage · Data delayed"),
        (UNKNOWN - 1, "major_outage", true, "Major outage · Data delayed"),
        (UNKNOWN, "unknown", true, "Status unknown · Data delayed"),
        (UNKNOWN + 1, "unknown", true, "Status unknown · Data delayed"),
    ] {
        fixture.set_time(time);
        let changed = matches!(time, OFFLINE | UNKNOWN);
        let summary = get(
            &fixture.live,
            "summary.json",
            changed.then_some(summary_etag.as_ref()).flatten(),
        )
        .await;
        assert_eq!(summary.headers["cdn-cache-control"], "max-age=60");
        summary_etag = Some(summary.headers[header::ETAG].clone());
        let summary = summary.json();
        assert_state(component(&summary, "api"), state, delayed);
        assert_state(component(&summary, "pending"), "unknown", delayed);

        let embed = fixture.live_json("components/api.json").await;
        assert_state(&embed, state, delayed);
        assert_eq!(embed["uptime_percent"], 50.0);
        let badge = get(
            &fixture.live,
            "components/api/badge/status.svg",
            changed.then_some(badge_etag.as_ref()).flatten(),
        )
        .await;
        assert_eq!(badge.status, StatusCode::OK);
        assert_eq!(badge.headers["cdn-cache-control"], "max-age=60");
        badge_etag = Some(badge.headers[header::ETAG].clone());
        let badge = std::str::from_utf8(&badge.body).unwrap();
        assert!(badge.contains(&format!(">{label}</text>")), "{badge}");
        let uptime = get(&fixture.live, "components/api/badge/uptime.svg", None).await;
        assert!(std::str::from_utf8(&uptime.body).unwrap().contains(">50.00%</text>"));

        let history = get(&fixture.live, "history.json", None).await;
        assert_eq!(history.headers["cdn-cache-control"], "max-age=300");
        let history = history.json();
        let series = component(&history, "api");
        assert_eq!(series["uptime_percent"], 50.0);
        let today = &series["days"][89];
        assert_eq!(today["status"], "partial_outage");
        assert_eq!(today["downtime_minutes"], 0);
        assert_eq!(&history, baseline_history.get_or_insert_with(|| history.clone()));

        fixture.phase3.publish_snapshots_once().await.unwrap();
        let manifest = get(&fixture.frozen, "snapshot/manifest.json", None).await;
        let stamp = clock::stamp(time);
        assert_eq!(manifest.headers["x-snapshot-generated-at"], stamp);
        assert_eq!(manifest.headers[header::CACHE_CONTROL], "no-store");
        let manifest = manifest.json();
        assert_eq!(manifest["generated_at"], stamp);
        let generation = manifest["generation"].as_str().unwrap();
        for (path, expected) in [
            ("summary.json", summary),
            ("history.json", history),
            ("components/api.json", embed),
        ] {
            let copy = get(&fixture.frozen, &format!("snapshot/{generation}/{path}"), None).await;
            assert_eq!(copy.json(), expected);
            let public = &copy.body;
            for internal in [
                "Private collector name",
                "Private remote check",
                "private-version",
                "918273",
                "Private diagnostic",
                "monitor_id",
                "collector_id",
                "assignment_generation",
                "org_id",
            ] {
                assert!(
                    !public.windows(internal.len()).any(|part| part == internal.as_bytes()),
                    "{internal}"
                );
            }
        }
        assert!(!badge.contains("Private"));
    }

    fixture.remote_beat(UNKNOWN + 2, UNKNOWN + 2, "up", false).await;
    let history = fixture.live_json("history.json").await;
    let series = component(&history, "api");
    let uptime = series["uptime_percent"].as_f64().unwrap();
    assert!((uptime - 200.0 / 3.0).abs() < 0.001);
    assert_eq!(series["days"][89]["downtime_minutes"], 0);
}

#[tokio::test]
async fn public_group_uses_child_freshness() {
    let fixture = Fixture::new().await;
    fixture.remote_beat(NOW, NOW, "up", false).await;
    for (time, status, delayed) in [
        (OFFLINE - 1, "operational", false),
        (OFFLINE, "operational", true),
        (UNKNOWN - 1, "operational", true),
        (UNKNOWN, "unknown", true),
    ] {
        fixture.set_time(time);
        fixture.local_beat(time, Status::Up).await;
        let summary = fixture.live_json("summary.json").await;
        assert_state(component(&summary, "checks"), status, delayed);
        assert_state(&fixture.live_json("components/checks.json").await, status, delayed);
    }
    fixture.set_time(UNKNOWN + 1);
    fixture.local_beat(UNKNOWN + 1, Status::Down).await;
    let summary = fixture.live_json("summary.json").await;
    assert_state(component(&summary, "api"), "unknown", true);
    assert_state(component(&summary, "checks"), "partial_outage", true);
    assert_state(
        &fixture.live_json("components/checks.json").await,
        "partial_outage",
        true,
    );
}

#[tokio::test]
async fn public_overrides_keep_priority_after_remote_data_expires() {
    let fixture = Fixture::new().await;
    fixture.remote_beat(NOW, NOW, "up", false).await;
    fixture.set_time(UNKNOWN);
    fixture
        .store
        .write(|tx| {
            tx.execute(
                "INSERT INTO incident (id, org_id, page_id, public_id, name, status, impact, automatic,
                                   created_at, updated_at, published_at)
              VALUES (501, 1, 101, 'i-api', 'Service incident', 'investigating', 'minor', 0, ?1, ?1, ?1)",
                [OFFLINE],
            )?;
            tx.execute(
                "INSERT INTO incident_component VALUES (1, 101, 501, 401, 'partial_outage')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let summary = fixture.live_json("summary.json").await;
    assert_state(component(&summary, "api"), "partial_outage", true);
    assert_state(&fixture.live_json("components/api.json").await, "partial_outage", true);
    fixture
        .store
        .write(|tx| {
            tx.execute(
                "UPDATE page_component SET operator_override = 'under_maintenance' WHERE org_id = 1 AND id = 401",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let summary = fixture.live_json("summary.json").await;
    assert_state(component(&summary, "api"), "under_maintenance", true);
    assert_state(
        &fixture.live_json("components/api.json").await,
        "under_maintenance",
        true,
    );
}

#[tokio::test]
async fn public_view_resumes_with_a_live_sample_for_the_current_assignment() {
    let fixture = Fixture::new().await;
    fixture.remote_beat(NOW, NOW, "up", false).await;
    fixture.remote_beat(OFFLINE + 10, OFFLINE + 5, "down", true).await;
    let retained = fixture.live_json("components/api.json").await;
    assert_state(&retained, "operational", true);
    assert!(retained["response_time_ms"].is_null());
    assert_eq!(retained["uptime_percent"], 50.0);
    fixture.remote_beat(UNKNOWN, UNKNOWN - 1, "down", true).await;
    assert_state(&fixture.live_json("components/api.json").await, "unknown", true);

    fixture.remote_beat(UNKNOWN + 1, UNKNOWN + 1, "up", false).await;
    let recovered = fixture.live_json("components/api.json").await;
    assert_state(&recovered, "operational", false);
    assert_eq!(recovered["response_time_ms"], 32);
    fixture
        .store
        .write(|tx| {
            tx.execute("UPDATE monitor SET spec = x'01' WHERE org_id = 1 AND id = 202", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_state(&fixture.live_json("components/api.json").await, "unknown", false);
    fixture.remote_beat(UNKNOWN + 2, UNKNOWN + 2, "up", false).await;
    assert_state(&fixture.live_json("components/api.json").await, "operational", false);
}
