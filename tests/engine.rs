use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::{routing::get, Router};
use status_page::crypto::Key;
use status_page::engine::retention::{prune, Cutoff};
use status_page::engine::stats::Bucket;
use status_page::engine::{apply, Beat, MonitorState, Notify, Registry, Sink, Status};
use status_page::error::{Error, Result};
use status_page::http::{router, AppState};
use status_page::monitor::{repo, HttpSpec, Kind, Monitor, PortSpec, Timing};
use status_page::probe::{ProbeCtx, ProbeResult, Verdict};
use status_page::store::{OrgScope, Store, StoreSink};
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Semaphore};
use tower::ServiceExt;
use uuid::Uuid;

fn monitor(kind: Kind) -> Monitor {
    Monitor {
        id: 1,
        org_id: 1,
        name: "Synthetic monitor".into(),
        description: None,
        active: true,
        location_id: 1,
        kind,
        timing: Timing {
            retry_interval: 30,
            max_retries: 2,
            ..Timing::default()
        },
        parent: None,
        upside_down: false,
        expiry_notification: false,
        notifications: Vec::new(),
    }
}

fn probe(verdict: Verdict) -> Option<ProbeResult> {
    Some(ProbeResult {
        verdict,
        msg: "check completed".into(),
        ping_ms: Some(12),
        tls: None,
    })
}

#[test]
fn first_beat_is_important_and_notifies_only_if_down() {
    let mut m = monitor(Kind::Push);
    m.timing.max_retries = 0;
    for (verdict, expected) in [(Verdict::Up, None), (Verdict::Down, Some(Notify::Down))] {
        let (beat, notify, _) = apply(&mut MonitorState::default(), &m, probe(verdict), false, 1);
        assert!(beat.important);
        assert_eq!(notify, expected);
    }
}

#[test]
fn failures_pending_until_retries_spent() {
    let m = monitor(Kind::Push);
    let mut state = MonitorState::default();
    for (step, status) in [Status::Pending, Status::Pending, Status::Down].into_iter().enumerate() {
        let (beat, notify, _) = apply(&mut state, &m, probe(Verdict::Down), false, step as i64);
        assert_eq!(beat.status, status);
        assert_eq!(beat.retries, (step as u8 + 1).min(2));
        assert_eq!(beat.important, status == Status::Down);
        assert_eq!(notify, (status == Status::Down).then_some(Notify::Down));
    }
}

#[test]
fn pending_never_important() {
    let m = monitor(Kind::Push);
    let mut state = MonitorState::default();
    let (first, notice, _) = apply(&mut state, &m, probe(Verdict::Down), false, 1);
    assert!(!first.important);
    assert_eq!(notice, None);
    let (up, notice, _) = apply(&mut state, &m, probe(Verdict::Up), false, 2);
    assert!(up.important);
    assert_eq!(notice, None);
    let (pending, notice, _) = apply(&mut state, &m, probe(Verdict::Down), false, 3);
    assert!(!pending.important);
    assert_eq!(notice, None);
    let (up_again, notice, _) = apply(&mut state, &m, probe(Verdict::Up), false, 4);
    assert!(!up_again.important);
    assert_eq!(notice, None);
}

#[test]
fn success_decrements_retries() {
    let m = monitor(Kind::Push);
    let mut state = MonitorState {
        retries: 2,
        ..MonitorState::default()
    };
    let (beat, _, _) = apply(&mut state, &m, probe(Verdict::Up), false, 1);
    assert_eq!(beat.retries, 1);
    assert_eq!(state.retries, 1);
}

#[test]
fn upside_down_swaps() {
    let mut m = monitor(Kind::Push);
    m.upside_down = true;
    m.timing.max_retries = 0;
    let mut state = MonitorState::default();
    let (beat, _, _) = apply(&mut state, &m, probe(Verdict::Up), false, 1);
    assert_eq!(beat.status, Status::Down);
    let (beat, notify, _) = apply(&mut state, &m, probe(Verdict::Down), false, 21);
    assert_eq!(beat.status, Status::Up);
    assert_eq!(beat.duration_s, 20);
    assert_eq!(notify, Some(Notify::Up));
}

#[test]
fn reminder_every_resend_interval() {
    let mut m = monitor(Kind::Push);
    m.timing.max_retries = 0;
    m.timing.resend_interval = 3;
    let mut state = MonitorState::default();
    let mut notifications = Vec::new();
    for count in 1..=8 {
        if let (_, Some(notify), _) = apply(&mut state, &m, probe(Verdict::Down), false, count) {
            notifications.push((count, notify));
        }
    }
    assert_eq!(
        notifications,
        vec![
            (1, Notify::Down),
            (4, Notify::Reminder { count: 4 }),
            (7, Notify::Reminder { count: 7 })
        ]
    );
}

#[test]
fn pending_and_down_wait_retry_interval() {
    let m = monitor(Kind::Push);
    let mut state = MonitorState::default();
    for verdict in [Verdict::Down, Verdict::Down, Verdict::Down] {
        let (_, _, delay) = apply(&mut state, &m, probe(verdict), false, 1);
        assert_eq!(delay, Duration::from_secs(30));
    }
    let (_, _, delay) = apply(&mut state, &m, probe(Verdict::Up), false, 1);
    assert_eq!(delay, Duration::from_secs(60));
}

#[test]
fn maintenance_resets_retries_and_notifies_nothing() {
    let mut m = monitor(Kind::Push);
    m.upside_down = true;
    let mut state = MonitorState {
        status: Some(Status::Down),
        retries: 2,
        down_count: 7,
        last_important_at: Some(10),
    };
    let (beat, notify, delay) = apply(&mut state, &m, probe(Verdict::Up), true, 50);
    assert_eq!(beat.status, Status::Maintenance);
    assert!(beat.important);
    assert_eq!(beat.ping_ms, None);
    assert_eq!((beat.retries, state.retries, state.down_count), (0, 0, 0));
    assert_eq!(notify, None);
    assert_eq!(delay, Duration::from_secs(60));
}

fn key() -> Key {
    Key::from_bytes(&[11; 32])
}

async fn tcp_check() -> (TcpListener, Kind) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let kind = Kind::Port(PortSpec {
        host: Ipv4Addr::LOCALHOST.to_string(),
        port: listener.local_addr().unwrap().port(),
        tls: false,
    });
    (listener, kind)
}

struct TestSink {
    beats: mpsc::UnboundedSender<(Beat, Option<Notify>)>,
    last: Option<Beat>,
    block_first: Option<Arc<Semaphore>>,
    calls: AtomicUsize,
}

#[async_trait]
impl Sink for TestSink {
    async fn record(&self, beat: Beat, notify: Option<Notify>) -> Result<()> {
        self.beats.send((beat, notify)).unwrap();
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            if let Some(gate) = &self.block_first {
                gate.acquire().await.unwrap().forget();
            }
        }
        Ok(())
    }

    async fn last_beats(&self, ids: &[i64]) -> Result<Vec<Beat>> {
        Ok(self
            .last
            .iter()
            .filter(|beat| ids.contains(&beat.monitor_id))
            .cloned()
            .collect())
    }
}

fn test_sink() -> (TestSink, mpsc::UnboundedReceiver<(Beat, Option<Notify>)>) {
    let (beats, receiver) = mpsc::unbounded_channel();
    (
        TestSink {
            beats,
            last: None,
            block_first: None,
            calls: AtomicUsize::new(0),
        },
        receiver,
    )
}

async fn next_beat(beats: &mut mpsc::UnboundedReceiver<(Beat, Option<Notify>)>) -> (Beat, Option<Notify>) {
    tokio::time::timeout(Duration::from_secs(3), beats.recv())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn restart_replaces_the_task() {
    let (_listener, kind) = tcp_check().await;
    let monitor = monitor(kind);
    let (mut sink, mut beats) = test_sink();
    let gate = Arc::new(Semaphore::new(0));
    sink.block_first = Some(gate.clone());
    let registry = Arc::new(Registry::new(sink, 8, ProbeCtx::new(key()).unwrap()));
    registry.start(monitor.clone()).await.unwrap();
    let (first, _) = next_beat(&mut beats).await;
    let replacement = tokio::spawn({
        let registry = registry.clone();
        let monitor = monitor.clone();
        async move { registry.restart(monitor).await }
    });
    tokio::task::yield_now().await;
    assert!(!replacement.is_finished(), "replacement ran during a write");
    replacement.abort();
    assert!(replacement.await.unwrap_err().is_cancelled());

    let replacement = tokio::spawn({
        let registry = registry.clone();
        async move { registry.start(monitor).await }
    });
    assert!(tokio::time::timeout(Duration::from_millis(50), beats.recv())
        .await
        .is_err());
    gate.add_permits(1);
    replacement.await.unwrap().unwrap();
    let (next, _) = next_beat(&mut beats).await;
    assert_ne!(first.uuid, next.uuid);
    assert!(!next.important);
    registry.stop_all().await;
    assert!(beats.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn clock_jump_checks_once() {
    let (sink, mut beats) = test_sink();
    let registry = Registry::new(sink, 8, ProbeCtx::new(key()).unwrap());
    // An invalid host fails locally, so the paused clock exercises only the scheduler.
    let m = monitor(Kind::Port(PortSpec {
        host: "invalid host".into(),
        port: 80,
        tls: false,
    }));
    registry.start(m).await.unwrap();
    assert_eq!(next_beat(&mut beats).await.0.status, Status::Pending);
    tokio::time::advance(Duration::from_secs(3_600)).await;
    assert_eq!(next_beat(&mut beats).await.0.status, Status::Pending);
    tokio::time::advance(Duration::from_secs(29)).await;
    assert!(beats.try_recv().is_err());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(next_beat(&mut beats).await.0.status, Status::Down);
    registry.stop_all().await;
}

#[tokio::test]
async fn state_rebuilt_from_last_heartbeat() {
    let (listener, kind) = tcp_check().await;
    drop(listener);
    let mut m = monitor(kind);
    m.timing.max_retries = 2;
    let (mut sink, mut beats) = test_sink();
    sink.last = Some(Beat {
        uuid: Uuid::new_v4(),
        org_id: m.org_id,
        monitor_id: m.id,
        time: 1,
        status: Status::Pending,
        msg: String::new(),
        ping_ms: None,
        important: false,
        duration_s: 0,
        retries: 2,
    });
    let registry = Registry::new(sink, 8, ProbeCtx::new(key()).unwrap());
    registry.start(m).await.unwrap();
    let (beat, notify) = next_beat(&mut beats).await;
    assert_eq!(beat.status, Status::Down);
    assert_eq!(beat.retries, 2);
    assert_eq!(notify, Some(Notify::Down));
    registry.stop_all().await;
}

#[tokio::test]
async fn concurrency_capped() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap()).parse().unwrap();
    let gate = Arc::new(Semaphore::new(0));
    let live = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (started, mut starts) = mpsc::unbounded_channel();
    let handler = {
        let (gate, live, peak) = (gate.clone(), live.clone(), peak.clone());
        move || {
            let (gate, live, peak, started) = (gate.clone(), live.clone(), peak.clone(), started.clone());
            async move {
                let concurrent = live.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(concurrent, Ordering::SeqCst);
                started.send(()).unwrap();
                gate.acquire().await.unwrap().forget();
                live.fetch_sub(1, Ordering::SeqCst);
                StatusCode::OK
            }
        }
    };
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/", get(handler)))
            .await
            .unwrap();
    });
    let (sink, mut beats) = test_sink();
    let registry = Registry::new(sink, 8, ProbeCtx::new(key()).unwrap());
    let mut m = monitor(Kind::Http(HttpSpec::new(url)));
    // Keep every check in the first round throughout this test.
    m.timing.interval = 3_600;
    for id in 1..=100 {
        m.id = id;
        registry.start(m.clone()).await.unwrap();
    }
    for _ in 0..8 {
        tokio::time::timeout(Duration::from_secs(3), starts.recv())
            .await
            .unwrap()
            .unwrap();
    }
    assert!(tokio::time::timeout(Duration::from_millis(50), starts.recv())
        .await
        .is_err());
    gate.add_permits(100);
    for _ in 0..100 {
        assert_eq!(next_beat(&mut beats).await.0.status, Status::Up);
    }
    assert_eq!(peak.load(Ordering::SeqCst), 8);
    registry.stop_all().await;
    server.abort();
}

async fn open_store(kind: Kind) -> (tempfile::TempDir, Store, OrgScope, Monitor) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let scope = store.organization("default").await.unwrap();
    let monitor = repo::create(&scope, &store, &key(), monitor(kind)).await.unwrap();
    (dir, store, scope, monitor)
}

fn beat(monitor: &Monitor, time: i64, status: Status, ping_ms: Option<u32>) -> Beat {
    Beat {
        uuid: Uuid::new_v4(),
        org_id: monitor.org_id,
        monitor_id: monitor.id,
        time,
        status,
        msg: "check completed".into(),
        ping_ms,
        important: true,
        duration_s: 0,
        retries: 0,
    }
}

#[tokio::test]
async fn stats_buckets_minute_hour_day() {
    let (_dir, store, scope, monitor) = open_store(Kind::Push).await;
    let sink = StoreSink::new(store);
    let events = [
        beat(&monitor, 86_401, Status::Up, Some(10)),
        beat(&monitor, 86_459, Status::Up, Some(20)),
        beat(&monitor, 86_460, Status::Down, Some(90)),
        beat(&monitor, 90_000, Status::Up, Some(30)),
    ];
    for event in &events {
        sink.record(event.clone(), None).await.unwrap();
    }
    sink.record(events[0].clone(), None).await.unwrap();
    for (bucket, counts) in [(Bucket::Minute, (2, 0)), (Bucket::Hour, (2, 1)), (Bucket::Day, (3, 1))] {
        let stats = sink.stats(&scope, monitor.id, bucket, 86_400).await.unwrap();
        assert_eq!((stats.up, stats.down), counts);
        assert_eq!(stats.ping_avg, Some(if bucket == Bucket::Day { 20.0 } else { 15.0 }));
        assert_eq!(stats.ping_min, Some(10));
        assert_eq!(stats.ping_max, Some(if bucket == Bucket::Day { 30 } else { 20 }));
    }
}

#[tokio::test]
async fn stats_follow_kuma_for_pending() {
    let (_dir, store, scope, monitor) = open_store(Kind::Push).await;
    let sink = StoreSink::new(store);
    // Kuma's uptime calculator counts PENDING as DOWN. MAINTENANCE increments
    // only its own counter, so it never changes the uptime denominator.
    for status in [Status::Up, Status::Pending, Status::Maintenance] {
        let latency = if status == Status::Up { 10 } else { 90 };
        sink.record(beat(&monitor, 1, status, Some(latency)), None)
            .await
            .unwrap();
    }
    for bucket in Bucket::ALL {
        let stats = sink.stats(&scope, monitor.id, bucket, 0).await.unwrap();
        assert_eq!((stats.up, stats.down, stats.maintenance), (1, 1, 1));
        assert_eq!(stats.uptime(), Some(0.5));
        assert_eq!(stats.ping_avg, Some(10.0));
    }
}

#[tokio::test]
async fn retention_deletes_in_batches() {
    let (_dir, store, scope, monitor) = open_store(Kind::Push).await;
    let (org_id, monitor_id) = (scope.org_id, monitor.id);
    let now = 400 * 86_400;
    store
        .write(move |tx| {
            tx.execute(
                "WITH RECURSIVE seq(x) AS (SELECT 0 UNION ALL SELECT x+1 FROM seq WHERE x < 2004)
             INSERT INTO heartbeat(uuid, org_id, monitor_id, time, status, msg, important, duration_s, retries)
             SELECT 'fixture-' || x, ?1, ?2, 1, 1, '', 0, 0, 0 FROM seq",
                (org_id, monitor_id),
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let sink = StoreSink::new(store);
    for time in [0, now - 86_400, now] {
        sink.record(beat(&monitor, time, Status::Up, None), None).await.unwrap();
    }
    assert_eq!(sink.prune_batch(Cutoff::Heartbeats(now - 86_400)).await.unwrap(), 1000);
    assert_eq!(sink.prune_batch(Cutoff::Heartbeats(now - 86_400)).await.unwrap(), 1000);
    prune(&sink, now, 1).await.unwrap();
    assert_eq!(sink.prune_batch(Cutoff::Heartbeats(now - 86_400)).await.unwrap(), 0);
    let remaining = sink.last_beats(&[monitor.id]).await.unwrap();
    assert_eq!(remaining[0].time, now);
    for bucket in Bucket::ALL {
        assert!(sink.stats(&scope, monitor.id, bucket, 0).await.is_err());
        assert!(sink.stats(&scope, monitor.id, bucket, now - 86_400).await.is_ok());
    }
}

async fn health(store: &Store) -> (StatusCode, serde_json::Value) {
    let response = router(AppState { store: store.clone() })
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

struct ObservedStore {
    inner: StoreSink,
    results: mpsc::UnboundedSender<(Status, Option<Notify>, Result<()>)>,
}

#[async_trait]
impl Sink for ObservedStore {
    async fn record(&self, beat: Beat, notify: Option<Notify>) -> Result<()> {
        let status = beat.status;
        let result = self.inner.record(beat, notify).await;
        self.results.send((status, notify, result.clone())).unwrap();
        result
    }

    async fn last_beats(&self, ids: &[i64]) -> Result<Vec<Beat>> {
        self.inner.last_beats(ids).await
    }
}

#[tokio::test(start_paused = true)]
async fn write_failure_keeps_the_task_alive() {
    let (_dir, store, _, mut m) = open_store(Kind::Port(PortSpec {
        host: "example.com".into(),
        port: 80,
        tls: false,
    }))
    .await;
    // Force a write failure on an otherwise readable database.
    store
        .write(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER broken BEFORE INSERT ON heartbeat BEGIN SELECT RAISE(FAIL, 'test'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    m.kind = Kind::Port(PortSpec {
        host: "invalid host".into(),
        port: 80,
        tls: false,
    });
    m.timing.max_retries = 0;
    let sink = StoreSink::new(store.clone());
    let (results, mut observed) = mpsc::unbounded_channel();
    let registry = Registry::new(
        ObservedStore {
            inner: sink.clone(),
            results,
        },
        8,
        ProbeCtx::new(key()).unwrap(),
    );
    registry.start(m.clone()).await.unwrap();
    assert_eq!(
        observed.recv().await.unwrap(),
        (
            Status::Down,
            Some(Notify::Down),
            Err(Error::Code("database operation failed"))
        )
    );
    let (status, body) = health(&store).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["database"], "error");

    store
        .write(|tx| {
            tx.execute_batch("DROP TRIGGER broken")?;
            Ok(())
        })
        .await
        .unwrap();
    tokio::time::advance(Duration::from_secs(30)).await;
    assert_eq!(observed.recv().await.unwrap(), (Status::Down, None, Ok(())));
    assert!(!sink.last_beats(&[m.id]).await.unwrap()[0].important);
    assert_eq!(health(&store).await.0, StatusCode::OK);
    registry.stop_all().await;
}
