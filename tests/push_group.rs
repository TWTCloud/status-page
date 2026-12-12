use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use axum::response::Response;
use axum::{Extension, Router};
use serde_json::{json, Value};
use status_page::crypto::Key;
use status_page::engine::{Beat, Notify, Registry, Sink, Status};
use status_page::error::{Error, Result};
use status_page::http::{router, AppState};
use status_page::import;
use status_page::monitor::{repo, Kind, Monitor, PortSpec, Timing};
use status_page::probe::ProbeCtx;
use status_page::store::{Store, StoreSink};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tower::ServiceExt;
use uuid::Uuid;

fn key() -> Key {
    Key::from_bytes(&[13; 32])
}

async fn import_config(store: &Store, dir: &Path, config: Value) -> Result<()> {
    let path = dir.join("monitors.json");
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .unwrap()
        .write_all(config.to_string().as_bytes())
        .unwrap();
    import::import(store, &key(), &path).await.map(|_| ())
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    sink: StoreSink,
    registry: Arc<Registry<StoreSink>>,
    app: Router,
    monitor: Monitor,
    token: String,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        let token = format!("sp_{}", Uuid::new_v4());
        import_config(
            &store,
            dir.path(),
            json!({
                "monitors": [{"name": "Heartbeat", "kind": {"type": "push"}, "token": token}]
            }),
        )
        .await
        .unwrap();
        let scope = store.organization("default").await.unwrap();
        let monitor = repo::list(&scope, &store, &key()).await.unwrap().pop().unwrap();
        let sink = StoreSink::new(store.clone());
        let registry = Arc::new(Registry::new(sink.clone(), 8, ProbeCtx::new(key()).unwrap()));
        registry.start(monitor.clone()).await.unwrap();
        let app = router(AppState { store: store.clone() }).layer(Extension(registry.clone()));
        Self {
            _dir: dir,
            store,
            sink,
            registry,
            app,
            monitor,
            token,
        }
    }

    async fn post(&self, id: i64, token: Option<&str>, body: Value) -> Response {
        let mut request =
            Request::post(format!("/api/v1/monitors/{id}/heartbeats")).header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        self.app
            .clone()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap()
    }
}

async fn problem(response: Response, expected: StatusCode) -> Vec<u8> {
    assert_eq!(response.status(), expected);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/problem+json");
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["status"], expected.as_u16());
    body.to_vec()
}

#[tokio::test]
async fn push_with_token_records_up_beat() {
    let fixture = Fixture::new().await;
    let id = fixture.monitor.id;
    let response = fixture
        .post(id, Some(&fixture.token), json!({"msg": "Ready", "ping_ms": 8}))
        .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let events = fixture.sink.last_beats(&[id]).await.unwrap();
    assert_eq!(events[0].status, Status::Up);
    assert_eq!(events[0].msg, "Ready");
    assert_eq!(events[0].ping_ms, Some(8));

    fixture.registry.restart(fixture.monitor.clone()).await.unwrap();
    problem(
        fixture.post(id, Some(&fixture.token), json!({})).await,
        StatusCode::TOO_MANY_REQUESTS,
    )
    .await;
    assert_eq!(fixture.sink.last_beats(&[id]).await.unwrap()[0].uuid, events[0].uuid);
}

#[tokio::test]
async fn wrong_token_401_and_no_beat() {
    let fixture = Fixture::new().await;
    for token in [None, Some("invalid")] {
        problem(
            fixture.post(fixture.monitor.id, token, json!({})).await,
            StatusCode::UNAUTHORIZED,
        )
        .await;
    }
    assert!(fixture.sink.last_beats(&[fixture.monitor.id]).await.unwrap().is_empty());
}

#[tokio::test]
async fn token_of_another_organisation_is_404() {
    let fixture = Fixture::new().await;
    let other_token = format!("sp_{}", Uuid::new_v4());
    import_config(
        &fixture.store,
        fixture._dir.path(),
        json!({
            "organization": "another",
            "monitors": [{"name": "Heartbeat", "kind": {"type": "push"}, "token": other_token}]
        }),
    )
    .await
    .unwrap();
    let other_org = fixture.store.organization("another").await.unwrap();
    let other = repo::list(&other_org, &fixture.store, &key())
        .await
        .unwrap()
        .pop()
        .unwrap();
    fixture.registry.start(other.clone()).await.unwrap();

    let foreign = problem(
        fixture.post(other.id, Some(&fixture.token), json!({})).await,
        StatusCode::NOT_FOUND,
    )
    .await;
    let missing = problem(
        fixture.post(other.id + 1, Some(&fixture.token), json!({})).await,
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(foreign, missing);
    assert!(fixture
        .sink
        .last_beats(&[fixture.monitor.id, other.id])
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        fixture.post(other.id, Some(&other_token), json!({})).await.status(),
        StatusCode::NO_CONTENT
    );
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn token_never_in_logs() {
    let captured = Log::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer({
            let captured = captured.clone();
            move || captured.clone()
        })
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::info!("capture enabled");
    let fixture = Fixture::new().await;
    let id = fixture.monitor.id;

    let invalid = fixture
        .post(id, Some(&fixture.token), json!({"status": fixture.token}))
        .await;
    let body = problem(invalid, StatusCode::BAD_REQUEST).await;
    assert!(!String::from_utf8(body).unwrap().contains(&fixture.token));

    let echoed = fixture
        .post(
            id,
            Some(&fixture.token),
            json!({"msg": format!("Bearer {}", fixture.token)}),
        )
        .await;
    assert_eq!(echoed.status(), StatusCode::NO_CONTENT);
    assert_eq!(fixture.sink.last_beats(&[id]).await.unwrap()[0].msg, "Bearer ***");
    let logs = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("capture enabled"));
    assert!(!logs.contains(&fixture.token));
}

struct Recording(mpsc::UnboundedSender<(Beat, Option<Notify>)>);

#[async_trait]
impl Sink for Recording {
    async fn record(&self, beat: Beat, notify: Option<Notify>) -> Result<()> {
        self.0.send((beat, notify)).unwrap();
        Ok(())
    }

    async fn last_beats(&self, _: &[i64]) -> Result<Vec<Beat>> {
        Ok(Vec::new())
    }
}

fn monitor(id: i64, kind: Kind, parent: Option<i64>) -> Monitor {
    Monitor {
        id,
        org_id: 1,
        name: format!("Monitor {id}"),
        description: None,
        active: true,
        location_id: 1,
        kind,
        timing: Timing {
            interval: 20,
            timeout: 10,
            retry_interval: 30,
            ..Timing::default()
        },
        parent,
        upside_down: false,
        expiry_notification: false,
        notifications: Vec::new(),
    }
}

#[tokio::test(start_paused = true)]
async fn silence_records_down_beat() {
    let (send, mut beats) = mpsc::unbounded_channel();
    let registry = Registry::new(Recording(send), 8, ProbeCtx::new(key()).unwrap());
    let mut m = monitor(1, Kind::Push, None);
    m.timing.max_retries = 2;
    m.upside_down = true;
    registry.start(m).await.unwrap();
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(19)).await;
    assert!(beats.try_recv().is_err());
    let (beat, notify) = tokio::time::timeout(Duration::from_secs(2), beats.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(beat.status, Status::Down);
    assert_eq!(beat.msg, "No heartbeat in the time window");
    assert_eq!(notify, Some(Notify::Down));
    registry.stop_all().await;
}

#[tokio::test(start_paused = true)]
async fn group_down_when_child_down() {
    let (send, mut beats) = mpsc::unbounded_channel();
    let registry = Registry::new(Recording(send), 8, ProbeCtx::new(key()).unwrap());
    let mut group = monitor(1, Kind::Group, None);
    group.timing.max_retries = 2;
    registry.start(group).await.unwrap();
    assert_eq!(beats.recv().await.unwrap().0.status, Status::Up);

    let child = monitor(
        2,
        Kind::Port(PortSpec {
            host: "invalid host".into(),
            port: 80,
            tls: false,
        }),
        Some(1),
    );
    registry.start(child).await.unwrap();
    assert_eq!(beats.recv().await.unwrap().0.monitor_id, 2);
    let (beat, notify) = tokio::time::timeout(Duration::from_secs(1), beats.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((beat.monitor_id, beat.status), (1, Status::Down));
    assert_eq!(beat.retries, 0);
    assert_eq!(notify, Some(Notify::Down));
    registry.stop_all().await;
}

#[tokio::test]
async fn group_cycle_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let scope = store.organization("default").await.unwrap();
    let parent = repo::create(&scope, &store, &key(), monitor(0, Kind::Group, None))
        .await
        .unwrap();
    let mut descendant = parent.clone();
    for depth in 2..=5 {
        let mut child = monitor(0, Kind::Group, Some(descendant.id));
        child.name = format!("Group {depth}");
        descendant = repo::create(&scope, &store, &key(), child).await.unwrap();
    }
    let too_deep = monitor(0, Kind::Group, Some(descendant.id));
    assert!(matches!(
        repo::create(&scope, &store, &key(), too_deep).await,
        Err(Error::Validation(_))
    ));

    let mut parent = parent;
    parent.parent = Some(descendant.id);
    assert!(matches!(
        repo::update(&scope, &store, &key(), parent.clone()).await,
        Err(Error::Validation(_))
    ));
    assert_eq!(repo::get(&scope, &store, &key(), parent.id).await.unwrap().parent, None);

    let cycle = import_config(
        &store,
        dir.path(),
        json!({"monitors": [
            {"name": "First group", "kind": {"type": "group"}, "parent": "Second group"},
            {"name": "Second group", "kind": {"type": "group"}, "parent": "First group"}
        ]}),
    )
    .await;
    assert!(matches!(cycle, Err(Error::Validation(_))));
    assert_eq!(repo::list(&scope, &store, &key()).await.unwrap().len(), 5);
}
