use super::*;
use crate::engine::{Beat, Notify, Registry, Sink, Status};
use crate::import::import;
use crate::monitor::repo;
use crate::probe::ProbeCtx;
use crate::store::StoreSink;
use axum::extract::Request;
use axum::routing::post;
use axum::Router;
use serde_json::{json, Value};
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;

const SCOPE: OrgScope = OrgScope { org_id: 1 };
const WHEN: i64 = 1_767_261_942; // 2026-01-01 10:05:42 UTC

fn key() -> Key {
    Key::from_bytes(&[5; 32])
}

fn event(time: i64, notify: Notify, status: Status) -> OutboxEvent {
    OutboxEvent {
        beat: Beat {
            uuid: Uuid::new_v4(),
            org_id: SCOPE.org_id,
            monitor_id: 1,
            time,
            status,
            msg: "check completed".into(),
            ping_ms: None,
            important: true,
            duration_s: 303,
            retries: 0,
        },
        notify,
    }
}

fn assert_payloads(event: &OutboxEvent, expected_event: &str, expected_text: &str, days: Option<u16>) {
    let name = "Example API";
    let message = Message::new(name, event);
    assert_eq!(message.text, expected_text);
    let mut expected = json!({
        "version": 1,
        "event": expected_event,
        "monitor": {"id": 1, "name": name},
        "status": event.beat.status,
        "msg": "check completed",
        "time": WHEN,
        "text": expected_text
    });
    if let Some(days) = days {
        expected["days"] = json!(days);
    }
    let body = webhook::body(event, name, &message, &[]).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), expected);
    assert_eq!(discord::payload(&message.text), on_discord(expected_text));
}

fn on_discord(text: &str) -> Value {
    let content = text.replace('[', "\\[").replace(']', "\\]");
    json!({"content": content, "allowed_mentions": {"parse": []}, "flags": 4})
}

#[test]
fn punctuation_is_shown_as_it_was_written() {
    let text = "a_b [c](d) <e>";
    assert_eq!(discord::payload(text)["content"], r"a\_b \[c\](d) \<e\>");
    assert_eq!(google_chat::payload(text)["text"], "a_b [c](d) <\u{200b}e>");
    let longest = discord::payload(&"_".repeat(1500));
    assert_eq!(longest["content"].as_str().unwrap().len(), 2000);
}

mod down {
    use super::*;

    #[test]
    fn texts_match_exactly() {
        assert_payloads(
            &event(WHEN, Notify::Down, Status::Down),
            "down",
            "🔴 [Example API] is down: check completed (2026-01-01 10:05 UTC)",
            None,
        );
    }
}

mod up {
    use super::*;

    #[test]
    fn texts_match_exactly() {
        let mut event = event(WHEN, Notify::Up, Status::Up);
        for (seconds, duration) in [(303, "5m 03s"), (3900, "1h 05m"), (183_600, "2d 03h")] {
            event.beat.duration_s = seconds;
            let expected = format!("✅ [Example API] is up again after {duration} (2026-01-01 10:05 UTC)");
            assert_payloads(&event, "up", &expected, None);
        }
    }
}

mod reminder {
    use super::*;

    #[test]
    fn texts_match_exactly() {
        assert_payloads(
            &event(WHEN, Notify::Reminder { count: 4 }, Status::Down),
            "reminder",
            "🔴 [Example API] is still down after 4 checks: check completed",
            None,
        );
    }
}

mod certificate {
    use super::*;

    #[test]
    fn texts_match_exactly() {
        let expires = WHEN + 7 * clock::DAY - 1;
        assert_payloads(
            &event(WHEN, Notify::Certificate { not_after: expires }, Status::Up),
            "certificate",
            "⚠️ [Example API] TLS certificate expires in 7 days (2026-01-08)",
            Some(7),
        );
    }
}

mod slow {
    use super::*;

    #[test]
    fn texts_match_exactly() {
        let mut event = event(WHEN, Notify::Slow { threshold_ms: 800 }, Status::Up);
        event.beat.ping_ms = Some(1200);
        assert_payloads(
            &event,
            "slow",
            "🟠 [Example API] is slow: 1200 ms, above 800 ms (2026-01-01 10:05 UTC)",
            None,
        );
    }
}

mod incident {
    use super::*;

    #[test]
    fn link_opens_the_screen_that_exists() {
        let origin = Url::parse("https://status.example.com").unwrap();
        let notice = |state| IncidentNotice {
            organisation: "acme".into(),
            page: "Services".into(),
            incident_id: 7,
            state,
        };
        let console = incident_url(&origin, &notice(NoticeState::Draft), true);
        assert_eq!(
            console.as_str(),
            "https://status.example.com/console/#/incidents/7?organisation=acme"
        );
        let pages = incident_url(&origin, &notice(NoticeState::Draft), false);
        assert_eq!(pages.as_str(), "https://status.example.com/app/o/acme/incidents/7");
        for (state, expected) in [
            (NoticeState::Draft, "A message for “Services” is ready, not published: "),
            (
                NoticeState::Scheduled(WHEN),
                "A message goes out on “Services” at 2026-01-01 10:05 UTC: ",
            ),
            (NoticeState::Published, "A message is published on “Services”: "),
        ] {
            let notice = Notice {
                incident: notice(state),
                url: pages.clone(),
            };
            assert_eq!(notice.text(), format!("{expected}{pages}"));
        }
    }
}

#[test]
fn domain_outbox_uses_team_webhook_without_an_availability_state() {
    let event = DomainEvent {
        org_id: SCOPE.org_id,
        monitor_id: 1,
        time: WHEN,
        host: "example.com".into(),
        domain_alert: DomainAlert::Expiry {
            expires_on: "2026-01-02".into(),
            days: 1,
        },
    };
    let job = PendingDelivery {
        id: 1,
        notification_id: 1,
        monitor_id: Some(1),
        monitor_name: Some("Website".into()),
        collector_event_id: None,
        payload: serde_json::to_string(&event).unwrap(),
        created_at: WHEN,
        attempts: 0,
        kind: "webhook".into(),
        config: vec![],
        enabled: true,
    };
    let (DeliveryEvent::Domain(event, name), message) = DeliveryEvent::from_job(&SCOPE, &job).unwrap() else {
        panic!("expected a domain notice");
    };
    let payload: Value = serde_json::from_slice(&webhook::domain_body(&event, name, &message).unwrap()).unwrap();
    assert_eq!(
        payload,
        json!({
            "version": 1, "event": "domain_expiry", "time": WHEN,
            "monitor": {"id": 1, "name": "Website"}, "domain": "example.com",
            "alert": {"expiry": {"expires_on": "2026-01-02", "days": 1}},
            "text": "⚠️ [Website] Domain example.com expires in 1 day (2026-01-02)"
        })
    );
    assert!(DeliveryEvent::from_job(&OrgScope { org_id: 2 }, &job).is_none());
}

#[test]
fn dns_change_alert_includes_both_values_in_team_channels() {
    let before = "10 mail-old.example.test.";
    let after = "20 mail-new.example.test.";
    let event = DomainEvent {
        org_id: SCOPE.org_id,
        monitor_id: 1,
        time: WHEN,
        host: "example.test".into(),
        domain_alert: DomainAlert::SettingsChanged(crate::store::domain_settings::Change {
            id: WHEN,
            before: [("MX".into(), vec![before.into()])].into(),
            after: [("MX".into(), vec![after.into()])].into(),
        }),
    };
    let message = Message::domain("Website", &event);
    assert_eq!(
        message.text,
        "⚠️ [Website] DNS settings changed for example.test\nMX\nBefore: 10 mail-old.example.test.\nAfter: 20 mail-new.example.test."
    );
    let payload: Value = serde_json::from_slice(&webhook::domain_body(&event, "Website", &message).unwrap()).unwrap();
    assert_eq!(payload["event"], "domain_settings_changed");
    assert_eq!(payload["alert"]["settings_changed"]["before"]["MX"], json!([before]));
    assert_eq!(payload["alert"]["settings_changed"]["after"]["MX"], json!([after]));
}

struct Endpoint {
    addr: SocketAddr,
    task: JoinHandle<()>,
}

impl Endpoint {
    async fn start(app: Router) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        Self {
            addr: listener.local_addr().unwrap(),
            task: tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn configure(store: &Store, url: &str, kind: &str) {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    let config = json!({
        "notifications": [{"name": "Alerts", "type": kind, "url": url}],
        "monitors": [{
            "name": "Example API", "kind": {"type": "http", "spec": {"url": "https://example.com"}},
            "notifications": ["Alerts"]
        }]
    });
    write!(file, "{config}").unwrap();
    import(store, &key(), file.path()).await.unwrap();
}

async fn queue(store: &Store, now: i64) {
    let OutboxEvent { beat, notify } = event(now, Notify::Down, Status::Down);
    StoreSink::new(store.clone()).record(beat, Some(notify)).await.unwrap();
}

async fn pending(store: &Store) -> Vec<(i64, u32)> {
    store
        .read(|conn| {
            let mut query = conn
                .prepare("SELECT next_attempt_at, attempts FROM notification_outbox WHERE org_id = ?1 ORDER BY id")?;
            let rows = query.query_map([SCOPE.org_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap()
}

async fn last_outcome(store: &Store) -> (i64, String) {
    store
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT last_delivery_at, last_delivery_outcome FROM notification WHERE org_id = ?1 AND id = 1",
                [SCOPE.org_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap()
}

async fn open(data: &Path) -> (Store, Worker) {
    let store = Store::open(data).await.unwrap();
    let worker = Worker::new(store.clone(), key()).unwrap();
    (store, worker)
}

#[tokio::test]
async fn outbox_survives_restart() {
    let requests = Arc::new(AtomicUsize::new(0));
    let endpoint = Endpoint::start(Router::new().route(
        "/hook",
        post({
            let requests = requests.clone();
            move |request: Request| async move {
                assert_eq!(request.headers()[header::CONTENT_TYPE], "application/json");
                let body = axum::body::to_bytes(request.into_body(), 4096).await.unwrap();
                assert_eq!(
                    serde_json::from_slice::<Value>(&body).unwrap(),
                    on_discord("🔴 [Example API] is down: check completed (2026-01-01 10:05 UTC)")
                );
                if requests.fetch_add(1, Ordering::SeqCst) == 0 {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::NO_CONTENT
                }
            }
        }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let store = Store::open(&data).await.unwrap();
    configure(&store, &endpoint.url("/hook"), "discord").await;
    queue(&store, WHEN).await;
    drop(store);

    let (store, worker) = open(&data).await;
    worker.deliver_due(|| WHEN).await.unwrap();
    assert_eq!(pending(&store).await, [(WHEN + 60, 1)]);
    assert_eq!(last_outcome(&store).await, (WHEN, "http_503".into()));
    drop(worker);
    drop(store);

    let (store, worker) = open(&data).await;
    worker.deliver_due(|| WHEN + 59).await.unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    worker.deliver_due(|| WHEN + 60).await.unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    assert!(pending(&store).await.is_empty());
    assert_eq!(last_outcome(&store).await, (WHEN + 60, "sent".into()));
}

#[tokio::test]
async fn outage_alert_waits_for_its_incident() {
    let bodies = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let endpoint = Endpoint::start(Router::new().route(
        "/hook",
        post({
            let bodies = bodies.clone();
            move |request: Request| async move {
                let body = axum::body::to_bytes(request.into_body(), 4096).await.unwrap();
                bodies.lock().unwrap().push(serde_json::from_slice(&body).unwrap());
                StatusCode::NO_CONTENT
            }
        }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    configure(&store, &endpoint.url("/hook"), "webhook").await;
    store
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO status_page (org_id, id, slug, lifecycle, visibility, title, description, locale, footer_links)
                 VALUES (1, 1, 'services', 'published', 'public', 'Services', '', 'en', '[]');
                 INSERT INTO page_component (org_id, page_id, id, monitor_id, public_id, name, published)
                 VALUES (1, 1, 1, 1, 'c-api', 'API', 1);
                 INSERT INTO page_automation (org_id, page_id, kind, mode, delay_s) VALUES (1, 1, 'outage', 'delayed', 300);",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let origin = Url::parse("https://status.example.com").unwrap();
    let phase3 =
        crate::phase3::Phase3::new(store.clone(), &key(), origin.clone(), vec![], None, Arc::new(|| WHEN)).unwrap();
    let worker = Worker::new(store.clone(), key()).unwrap().with_public_url(origin);

    queue(&store, WHEN).await;
    worker.deliver_due(|| WHEN).await.unwrap();
    assert_eq!(pending(&store).await, [(WHEN, 0)]);
    phase3.follow_incidents().await.unwrap();
    worker.deliver_due(|| WHEN + 1).await.unwrap();
    assert!(pending(&store).await.is_empty());
    {
        let bodies = bodies.lock().unwrap();
        assert_eq!(bodies.len(), 1);
        let incident = &bodies[0]["incidents"][0];
        assert_eq!(incident["state"], "scheduled");
        assert_eq!(incident["publish_at"], WHEN + 300);
        assert_eq!(incident["page"], "Services");
        let text = bodies[0]["text"].as_str().unwrap();
        assert!(text.contains("A message goes out on “Services” at 2026-01-01 10:10 UTC: https://status.example.com/"));
        assert!(text.contains("/incidents/1"));
    }

    // An observer that no longer runs must not hold the alert back.
    queue(&store, WHEN + 20).await;
    worker.deliver_due(|| WHEN + 20).await.unwrap();
    assert_eq!(pending(&store).await, [(WHEN + 20, 0)]);
    worker.deliver_due(|| WHEN + 20 + INCIDENT_WAIT_S).await.unwrap();
    assert_eq!(bodies.lock().unwrap().len(), 2);
}

async fn advance(now: &mut i64, to: i64) {
    // Resume for loopback I/O so Tokio cannot auto-advance an HTTP timeout.
    time::pause();
    let start = time::Instant::now();
    time::advance(Duration::from_secs((to - *now) as u64)).await;
    *now += start.elapsed().as_secs() as i64;
    time::resume();
}

#[tokio::test]
async fn backoff_then_drop_after_24h() {
    let requests = Arc::new(AtomicUsize::new(0));
    let endpoint = Endpoint::start(Router::new().route(
        "/hook",
        post({
            let requests = requests.clone();
            move || async move {
                requests.fetch_add(1, Ordering::SeqCst);
                StatusCode::SERVICE_UNAVAILABLE
            }
        }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let (store, worker) = open(&dir.path().join("data")).await;
    configure(&store, &endpoint.url("/hook"), "webhook").await;
    queue(&store, WHEN).await;

    let mut now = WHEN;
    let expiry = WHEN + clock::DAY;
    let delays = [1, 2, 4, 8, 16, 32].into_iter().chain(std::iter::repeat(60));
    for (attempt, minutes) in (1..).zip(delays) {
        worker.deliver_due(|| now).await.unwrap();
        let next = (now + minutes * 60).min(expiry);
        assert_eq!(pending(&store).await, [(next, attempt)]);
        advance(&mut now, next).await;
        if now == expiry {
            worker.deliver_due(|| now).await.unwrap();
            assert!(pending(&store).await.is_empty());
            assert_eq!(last_outcome(&store).await, (expiry, "expired".into()));
            assert_eq!(requests.load(Ordering::SeqCst), attempt as usize);
            break;
        }
    }
}

#[tokio::test]
async fn retry_after_controls_429_and_other_4xx_are_terminal() {
    let requests = Arc::new(AtomicUsize::new(0));
    let endpoint = Endpoint::start(Router::new().route(
        "/hook",
        post({
            let requests = requests.clone();
            move || async move {
                match requests.fetch_add(1, Ordering::SeqCst) {
                    0 => (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "120")]),
                    1 => (
                        StatusCode::TOO_MANY_REQUESTS,
                        [(header::RETRY_AFTER, "Thu, 01 Jan 2026 10:10:00 GMT")],
                    ),
                    _ => (StatusCode::GONE, [(header::RETRY_AFTER, "60")]),
                }
            }
        }),
    ))
    .await;
    let dir = tempfile::tempdir().unwrap();
    let (store, worker) = open(&dir.path().join("data")).await;
    configure(&store, &endpoint.url("/hook"), "webhook").await;
    queue(&store, WHEN).await;

    worker.deliver_due(|| WHEN).await.unwrap();
    assert_eq!(pending(&store).await, [(WHEN + 120, 1)]);
    worker.deliver_due(|| WHEN + 119).await.unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    worker.deliver_due(|| WHEN + 120).await.unwrap();
    let date = clock::parse_stamp("2026-01-01T10:10:00Z").unwrap();
    assert_eq!(pending(&store).await, [(date, 2)]);
    worker.deliver_due(|| date).await.unwrap();
    assert!(pending(&store).await.is_empty());
    assert_eq!(last_outcome(&store).await, (date, "http_410".into()));
}

#[tokio::test]
async fn a_suspended_organisation_sends_nothing_until_it_is_resumed() {
    async fn suspend(store: &Store, at: Option<i64>) {
        store
            .write(move |tx| {
                tx.execute(
                    "UPDATE organization SET suspended_at = ?2 WHERE id = ?1",
                    rusqlite::params![SCOPE.org_id, at],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    let endpoint = Endpoint::start(Router::new().route("/hook", post(|| async { StatusCode::NO_CONTENT }))).await;
    let dir = tempfile::tempdir().unwrap();
    let (store, worker) = open(&dir.path().join("data")).await;
    configure(&store, &endpoint.url("/hook"), "webhook").await;
    queue(&store, WHEN).await;

    suspend(&store, Some(WHEN)).await;
    worker.deliver_due(|| WHEN).await.unwrap();
    assert_eq!(pending(&store).await, [(WHEN, 0)]);
    suspend(&store, None).await;
    worker.deliver_due(|| WHEN + 1).await.unwrap();
    assert!(pending(&store).await.is_empty());
    assert_eq!(last_outcome(&store).await, (WHEN + 1, "sent".into()));
}

#[tokio::test]
async fn transport_errors_retry() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let reject = tokio::spawn(async move {
        // Close before sending any HTTP response to force a reqwest transport error.
        drop(listener.accept().await.unwrap());
    });
    let dir = tempfile::tempdir().unwrap();
    let (store, worker) = open(&dir.path().join("data")).await;
    let marker = "fixture-secret";
    let url = format!("http://{addr}/hook?key={marker}");
    configure(&store, &url, "webhook").await;
    queue(&store, WHEN).await;
    worker.deliver_due(|| WHEN).await.unwrap();
    reject.await.unwrap();

    let outcome = last_outcome(&store).await;
    assert!(!outcome.1.contains(&url) && !outcome.1.contains(marker));
    assert_eq!(outcome, (WHEN, "network_error".into()));
    assert_eq!(pending(&store).await, [(WHEN + 60, 1)]);
}

#[tokio::test]
async fn slow_channel_does_not_delay_checks() {
    let (entered, mut in_flight) = oneshot::channel();
    let entered = Arc::new(std::sync::Mutex::new(Some(entered)));
    let endpoint = Endpoint::start(Router::new().route(
        "/hook",
        post(move || {
            let entered = entered.clone();
            async move {
                entered.lock().unwrap().take().unwrap().send(()).unwrap();
                std::future::pending::<StatusCode>().await
            }
        }),
    ))
    .await;
    let checked = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (store, worker) = open(&dir.path().join("data")).await;
    configure(&store, &endpoint.url("/hook"), "webhook").await;
    let started = clock::now();
    queue(&store, started).await;
    let (stop, stop_rx) = watch::channel(false);
    let task = tokio::spawn(worker.run(stop_rx));
    time::timeout(Duration::from_secs(2), &mut in_flight)
        .await
        .unwrap()
        .unwrap();

    let mut monitor = repo::list(&SCOPE, &store, &key()).await.unwrap().remove(0);
    let addr = checked.local_addr().unwrap();
    monitor.kind = crate::monitor::Kind::Port(crate::monitor::PortSpec {
        host: addr.ip().to_string(),
        port: addr.port(),
        tls: false,
    });
    let registry = Registry::new(StoreSink::new(store.clone()), 1, ProbeCtx::new(key()).unwrap());
    registry.start(monitor).await.unwrap();
    time::timeout(Duration::from_secs(2), checked.accept())
        .await
        .unwrap()
        .unwrap();
    registry.stop_all().await;
    // The request is still in flight. Shutdown leaves the row for the next process.
    stop.send_replace(true);
    time::timeout(Duration::from_secs(1), task).await.unwrap().unwrap();
    assert!(pending(&store).await.contains(&(started, 0)));
}

/// Another organisation with one channel and a delivery that is due.
async fn organization(store: &Store, id: i64, url: &str) {
    let scope = OrgScope { org_id: id };
    let config = crate::crypto::seal_with_aad(&key(), url, &scope.aad(b'n')).unwrap();
    let now = clock::now();
    let payload = serde_json::to_string(&test_event(scope, now)).unwrap();
    store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO organization (id, slug, name, created_at) VALUES (?1, 'other-' || ?1, 'Other', ?2)",
                [id, now],
            )?;
            tx.execute(
                "INSERT INTO notification (id, org_id, name, kind, config) VALUES (?1, ?1, 'Alerts', 'webhook', ?2)",
                rusqlite::params![id, config],
            )?;
            tx.execute(
                "INSERT INTO notification_outbox (org_id, notification_id, payload, created_at, next_attempt_at)
                 VALUES (?1, ?1, ?2, ?3, ?3)",
                rusqlite::params![id, payload, now],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn an_organisation_does_not_wait_for_another() {
    let (received, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let endpoint = Endpoint::start(
        Router::new()
            .route("/slow", post(std::future::pending::<StatusCode>))
            .route(
                "/hook",
                post(move || {
                    received.send(()).unwrap();
                    async { StatusCode::NO_CONTENT }
                }),
            ),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let (store, worker) = open(&dir.path().join("data")).await;
    organization(&store, 2, &endpoint.url("/slow")).await;
    organization(&store, 3, &endpoint.url("/hook")).await;
    let (stop, stopped) = watch::channel(false);
    let task = tokio::spawn(worker.run(stopped));
    let before_the_timeout = SEND_TIMEOUT - Duration::from_secs(1);
    time::timeout(before_the_timeout, requests.recv())
        .await
        .unwrap()
        .unwrap();
    // Nor does the next alert wait for the slow delivery to end.
    organization(&store, 4, &endpoint.url("/hook")).await;
    time::timeout(before_the_timeout, requests.recv())
        .await
        .unwrap()
        .unwrap();
    stop.send_replace(true);
    task.await.unwrap();
}

#[test]
fn every_organisation_gets_a_turn() {
    let turns = |busy: &[i64], last| -> Vec<i64> {
        let due = (1..=40).map(|org_id| OrgScope { org_id }).collect();
        next_turns(due, &busy.iter().copied().collect(), last)
            .iter()
            .map(|scope| scope.org_id)
            .collect()
    };
    assert_eq!(turns(&[], 0), (1..=16).collect::<Vec<_>>());
    assert_eq!(turns(&[], 16), (17..=32).collect::<Vec<_>>());
    assert_eq!(
        turns(&[17, 35], 32),
        (33..=40).filter(|id| *id != 35).chain(1..=7).collect::<Vec<_>>()
    );
    assert!(turns(&(1..=16).collect::<Vec<_>>(), 16).is_empty());
}
