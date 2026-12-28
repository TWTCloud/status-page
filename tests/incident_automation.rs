//! Messages a page publishes without a person, from the checks to what visitors read.

use axum::body::{to_bytes, Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use rusqlite::{params, Transaction};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;
use twt_status::clock;
use twt_status::crypto::Key;
use twt_status::engine::{Beat, Sink, Status};
use twt_status::error::Result;
use twt_status::http::admin::{credential_digest, AdminState};
use twt_status::http::{router_with_phase3, AppState};
use twt_status::phase3::Phase3;
use twt_status::store::pages::{AuditActor, PageAudit, PageAuditEvent, PageRepo, SupplierSelection};
use twt_status::store::{OrgScope, Store, StoreSink};
use url::Url;
use uuid::Uuid;

const ORIGIN: &str = "https://status.example.com";
const WRITER: &str = "automation-test-writer";
const READER: &str = "automation-test-reader";
const OTHER: &str = "automation-test-other";
const API: i64 = 1;
const SHOP: i64 = 2;
/// Checked from the same location, on no page.
const WITNESS: i64 = 3;

struct NoAudit;

impl PageAudit for NoAudit {
    fn record(&self, _: &OrgScope, _: &Transaction<'_>, _: AuditActor, _: PageAuditEvent) -> Result<()> {
        Ok(())
    }
}

struct Fixture {
    directory: tempfile::TempDir,
    store: Store,
    phase3: Phase3,
    app: Router,
    now: Arc<AtomicI64>,
    checks: Mutex<BTreeMap<i64, (Status, u32)>>,
}

async fn assemble(data: &Path, now: &Arc<AtomicI64>) -> (Store, Phase3, Router) {
    let store = Store::open(data).await.unwrap();
    let key = Key::from_bytes(&[7; 32]);
    let url = Url::parse(ORIGIN).unwrap();
    let time = now.clone();
    let clock = Arc::new(move || time.load(Ordering::Relaxed));
    let phase3 = Phase3::new(store.clone(), &key, url.clone(), vec![], None, clock).unwrap();
    let mut admin = AdminState::new(store.clone()).with_security(key.clone(), url);
    admin.access = Arc::new(twt_status::http::admin::access::Access::new(store.clone()));
    let identity = Arc::new(twt_status::http::admin::identity::Identity::new(
        store.clone(),
        key,
        vec![],
    ));
    admin.identity = identity.clone();
    let app = router_with_phase3(AppState { store: store.clone() }, admin, &phase3).layer(axum::Extension(identity));
    (store, phase3, app)
}

impl Fixture {
    /// One published page with two services, and every monitor answering.
    async fn new() -> Self {
        Self::started(0).await
    }

    /// The management API reads the system clock. A test that reads there what depends on the
    /// time starts as long ago as it will then let pass.
    async fn started(seconds_ago: i64) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let now = Arc::new(AtomicI64::new(clock::now() - seconds_ago));
        let (store, phase3, app) = assemble(&directory.path().join("data"), &now).await;
        let created_at = now.load(Ordering::Relaxed);
        store
            .write(move |tx| {
                tx.execute_batch(
                    "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other', 0);
                     INSERT INTO account (id, email, password_hash, created_at)
                     VALUES (1, 'editor@example.com', 'fixture', 0);
                     INSERT INTO membership (org_id, account_id, role, created_at)
                     VALUES (1, 1, 'editor', 0), (2, 1, 'editor', 0);
                     INSERT INTO monitor (id, org_id, name, active, location_id, kind, spec, interval, retry_interval,
                         max_retries, timeout, resend_interval, upside_down, expiry_notification)
                     VALUES (1, 1, 'private-api', 1, 1, 'http', X'00', 60, 60, 0, 10, 0, 0, 0),
                            (2, 1, 'private-shop', 1, 1, 'http', X'00', 60, 60, 0, 10, 0, 0, 0),
                            (3, 1, 'private-witness', 1, 1, 'http', X'00', 60, 60, 0, 10, 0, 0, 0);
                     INSERT INTO status_page (org_id, id, slug, lifecycle, visibility, title, description, locale, footer_links)
                     VALUES (1, 1, 'services', 'published', 'public', 'Services', '', 'en', '[]');
                     INSERT INTO page_component (org_id, page_id, id, monitor_id, public_id, name, published, position)
                     VALUES (1, 1, 1, 1, 'c-api', 'API', 1, 0), (1, 1, 2, 2, 'c-shop', 'Shop', 1, 1);",
                )?;
                for (org, secret, scope) in [(1, WRITER, "write"), (1, READER, "read"), (2, OTHER, "write")] {
                    tx.execute(
                        "INSERT INTO api_token (org_id, hash, name, scope, issued_by, created_at)
                         VALUES (?1, ?2, 'Fixture', ?3, 1, ?4)",
                        params![org, credential_digest(secret).as_slice(), scope, created_at],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let fixture = Self {
            directory,
            store,
            phase3,
            app,
            now,
            checks: Mutex::default(),
        };
        for monitor in [API, SHOP, WITNESS] {
            fixture.set(monitor, Status::Up).await;
        }
        fixture.tick().await;
        fixture
    }

    async fn restart(&mut self) {
        (self.store, self.phase3, self.app) = assemble(&self.directory.path().join("data"), &self.now).await;
    }

    fn now(&self) -> i64 {
        self.now.load(Ordering::Relaxed)
    }

    async fn check(&self, monitor_id: i64, status: Status, ping_ms: u32, important: bool) {
        let beat = Beat {
            uuid: Uuid::new_v4(),
            org_id: 1,
            monitor_id,
            time: self.now(),
            status,
            msg: "private-check-message".into(),
            ping_ms: (status == Status::Up).then_some(ping_ms),
            important,
            duration_s: 60,
            retries: 0,
        };
        StoreSink::new(self.store.clone()).record(beat, None).await.unwrap();
    }

    /// The state of a monitor changes now, and stays so in the checks that follow.
    async fn set(&self, monitor: i64, status: Status) {
        self.checks.lock().unwrap().insert(monitor, (status, 100));
        self.check(monitor, status, 100, true).await;
    }

    fn answers_in(&self, monitor: i64, ping_ms: u32) {
        self.checks.lock().unwrap().insert(monitor, (Status::Up, ping_ms));
    }

    async fn tick(&self) {
        self.phase3.follow_incidents().await.unwrap();
    }

    /// Let time pass with one check of each monitor a minute.
    async fn run(&self, minutes: u32) {
        for _ in 0..minutes {
            self.now.fetch_add(60, Ordering::Relaxed);
            let checks = self.checks.lock().unwrap().clone();
            for (monitor, (status, ping_ms)) in checks {
                self.check(monitor, status, ping_ms, false).await;
            }
            self.tick().await;
        }
    }

    async fn sql(&self, statement: &'static str) {
        self.store
            .write(move |tx| {
                tx.execute_batch(statement)?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn request(&self, method: Method, path: &str, token: Option<&str>, body: Value) -> (StatusCode, Bytes) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "status.example.com")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let mut request = request.body(Body::from(body.to_string())).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo("192.0.2.10:12345".parse::<SocketAddr>().unwrap()));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        (status, to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
    }

    async fn manage(&self, method: Method, path: &str, body: Value) -> Value {
        let (status, bytes) = self.request(method, path, Some(WRITER), body).await;
        assert!(
            status.is_success(),
            "{path}: {status} {}",
            String::from_utf8_lossy(&bytes)
        );
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn configure(&self, settings: Value) -> Value {
        self.manage(Method::PUT, "/api/v1/pages/1/automation", settings).await
    }

    async fn outage(&self, mode: &str) {
        self.configure(json!({"outage": {"mode": mode}, "slowdown": {"mode": "off"}}))
            .await;
    }

    /// What visitors read now.
    async fn public(&self) -> Vec<Value> {
        let (status, body) = self
            .request(Method::GET, "/p/services/summary.json", None, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert!(!String::from_utf8_lossy(&body).contains("private"));
        let summary: Value = serde_json::from_slice(&body).unwrap();
        summary["incidents"].as_array().unwrap().clone()
    }

    /// Every incident of the page, the oldest first.
    async fn incidents(&self) -> Vec<Value> {
        let list = self
            .manage(Method::GET, "/api/v1/incidents?page_id=1", Value::Null)
            .await;
        let mut items = list["items"].as_array().unwrap().clone();
        items.reverse();
        items
    }

    async fn incident(&self, id: &Value) -> Value {
        self.manage(Method::GET, &format!("/api/v1/incidents/{id}"), Value::Null)
            .await
    }

    /// The stage, the author and the text of each message, the oldest first.
    async fn messages(&self, id: &Value) -> Vec<(String, bool, String)> {
        let list = self
            .manage(Method::GET, &format!("/api/v1/incidents/{id}/updates"), Value::Null)
            .await;
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .map(|item| {
                (
                    text(&item["status"]),
                    item["automatic"].as_bool().unwrap(),
                    text(&item["body_markdown"]),
                )
            })
            .collect()
    }

    async fn stages(&self, id: &Value) -> Vec<String> {
        self.messages(id).await.into_iter().map(|(stage, ..)| stage).collect()
    }
}

#[tokio::test]
async fn rules_are_checked_and_start_as_before() {
    let page = Fixture::new().await;
    let path = "/api/v1/pages/1/automation";
    let rules = page.manage(Method::GET, path, Value::Null).await;
    assert_eq!(rules["outage"]["mode"], "manual");
    assert_eq!(rules["slowdown"]["mode"], "off");
    assert_eq!(rules["components"], json!([]));
    assert_eq!(rules["defaults"]["outage"]["title"], "Outage: {service}");

    let slowdown = json!({"mode": "off"});
    for (settings, field) in [
        (json!({"outage": {"mode": "off"}, "slowdown": slowdown}), "mode"),
        (
            json!({"outage": {"mode": "delayed", "delay_seconds": 59}, "slowdown": slowdown}),
            "delay_seconds",
        ),
        (
            json!({"outage": {"mode": "manual", "title": "a\u{7}"}, "slowdown": slowdown}),
            "title",
        ),
        (
            json!({"outage": {"mode": "manual", "body_markdown": "{service} ".repeat(11)}, "slowdown": slowdown}),
            "body_markdown",
        ),
        (
            // The mention only appears once the emphasis is removed.
            json!({"outage": {"mode": "manual", "body_markdown": "{**service**} ".repeat(11)}, "slowdown": slowdown}),
            "body_markdown",
        ),
        (
            json!({"outage": {"mode": "manual"}, "slowdown": slowdown,
                "components": [{"component_id": 99, "outage": {"mode": "immediate"}}]}),
            "components",
        ),
    ] {
        let (status, body) = page.request(Method::PUT, path, Some(WRITER), settings).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{field}");
        let problem: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(problem["errors"][0]["field"], field);
    }
    let valid = json!({
        "outage": {"mode": "delayed", "delay_seconds": 600, "title": "{service} is down", "body_markdown": "**{service}** is down."},
        "slowdown": {"mode": "manual"},
        "components": [{"component_id": 2, "outage": {"mode": "immediate"}}]
    });
    for (token, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(READER), StatusCode::FORBIDDEN),
        (Some(OTHER), StatusCode::NOT_FOUND),
    ] {
        assert_eq!(page.request(Method::PUT, path, token, valid.clone()).await.0, expected);
    }
    page.configure(valid).await;
    let rules = page.manage(Method::GET, path, Value::Null).await;
    assert_eq!(rules["outage"]["delay_seconds"], 600);
    assert_eq!(rules["outage"]["body_markdown"], "**{service}** is down.");
    assert_eq!(rules["components"][0]["outage"]["mode"], "immediate");
    assert_eq!(rules["components"][0]["slowdown"], Value::Null);
}

#[tokio::test]
async fn page_without_rules_only_prepares_drafts() {
    let page = Fixture::new().await;
    page.sql("UPDATE page_component SET latency_threshold_ms = 500 WHERE id = 2")
        .await;
    page.answers_in(SHOP, 900);
    page.set(API, Status::Down).await;
    page.run(20).await;
    assert!(page.public().await.is_empty());
    let drafts = page.incidents().await;
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0]["name"], "Service disruption");
    assert_eq!(drafts[0]["published_at"], Value::Null);
    let draft = page.incident(&drafts[0]["id"]).await;
    assert!(draft.get("automation").is_none());
    assert_eq!(
        page.messages(&draft["id"]).await,
        [(
            "investigating".into(),
            false,
            "We are investigating a service disruption.".into()
        )]
    );
}

#[tokio::test]
async fn message_goes_out_at_the_end_of_the_delay() {
    let page = Fixture::new().await;
    page.outage("delayed").await;
    let down_at = page.now();
    page.set(API, Status::Down).await;
    page.tick().await;
    let draft = page.incidents().await.remove(0);
    for _ in 0..2 {
        // This is all an alert's link does.
        let opened = page.incident(&draft["id"]).await;
        assert_eq!(opened["automation"], json!({"publish_at": down_at + 300, "hold": null}));
        assert_eq!(opened["published_at"], Value::Null);
    }
    page.run(4).await;
    assert!(page.public().await.is_empty());

    page.run(1).await;
    let public = page.public().await;
    assert_eq!(public.len(), 1);
    assert_eq!(public[0]["name"], "Outage: API");
    assert_eq!(public[0]["impact"], "major");
    assert_eq!(public[0]["components"].as_array().unwrap().len(), 1);
    let update = &public[0]["incident_updates"][0];
    assert_eq!(update["automatic"], true);
    assert_eq!(update["display_at"], clock::stamp(down_at + 300));
    assert_eq!(
        update["body"],
        "An outage was detected on API. News will be posted on this page."
    );
    for feed in ["rss.xml", "atom.xml"] {
        let (status, body) = page
            .request(Method::GET, &format!("/p/services/{feed}"), None, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert!(String::from_utf8_lossy(&body).contains("Automatic message"));
    }
    page.run(5).await;
    assert_eq!(page.stages(&draft["id"]).await, ["investigating"]);
}

#[tokio::test]
async fn service_that_recovers_first_is_never_announced() {
    let page = Fixture::new().await;
    page.outage("delayed").await;
    page.set(API, Status::Down).await;
    page.run(3).await;
    page.set(API, Status::Up).await;
    page.run(15).await;
    assert!(page.public().await.is_empty());
    let drafts = page.incidents().await;
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0]["published_at"], Value::Null);
    assert!(page.incident(&drafts[0]["id"]).await.get("automation").is_none());
}

#[tokio::test]
async fn unstable_service_keeps_one_incident_until_it_is_calm() {
    let page = Fixture::new().await;
    page.outage("immediate").await;
    page.set(API, Status::Down).await;
    page.tick().await;
    let id = page.incidents().await[0]["id"].clone();
    assert_eq!(page.public().await[0]["status"], "investigating");
    page.run(2).await;
    page.set(API, Status::Up).await;
    page.tick().await;
    assert_eq!(page.public().await[0]["status"], "monitoring");
    page.run(3).await;
    page.set(API, Status::Down).await;
    page.tick().await;
    assert_eq!(page.public().await[0]["status"], "investigating");
    page.run(1).await;
    page.set(API, Status::Up).await;
    page.run(9).await;
    assert_eq!(page.public().await[0]["status"], "monitoring");
    page.run(1).await;
    assert!(page.public().await.is_empty());

    let incidents = page.incidents().await;
    assert_eq!(incidents.len(), 1);
    assert_eq!(incidents[0]["status"], "resolved");
    let messages = page.messages(&id).await;
    assert!(messages.iter().all(|(_, automatic, _)| *automatic));
    assert_eq!(
        page.stages(&id).await,
        ["investigating", "monitoring", "investigating", "monitoring", "resolved"]
    );
    assert_eq!(messages[2].2, "The outage has resumed on API.");

    page.set(API, Status::Down).await;
    page.tick().await;
    assert_eq!(page.incidents().await.len(), 2);
}

#[tokio::test]
async fn incident_of_a_service_that_never_settles_stays_short() {
    let page = Fixture::new().await;
    page.outage("immediate").await;
    for _ in 0..12 {
        page.set(API, Status::Down).await;
        page.run(1).await;
        page.set(API, Status::Up).await;
        page.run(1).await;
    }
    let incidents = page.incidents().await;
    assert_eq!(incidents.len(), 1);
    let id = incidents[0]["id"].clone();
    let messages = page.messages(&id).await;
    assert_eq!(messages.len(), 9);
    assert_eq!(messages[8].0, "investigating");
    assert!(messages[8]
        .2
        .starts_with("The outage has resumed on API.\n\nThe situation is unstable."));
    assert_eq!(page.public().await[0]["status"], "investigating");

    page.run(10).await;
    assert!(page.public().await.is_empty());
    let stages = page.stages(&id).await;
    assert_eq!((stages.len(), stages[9].as_str()), (10, "resolved"));
}

#[tokio::test]
async fn new_delay_applies_to_the_message_that_waits() {
    let page = Fixture::new().await;
    page.outage("delayed").await;
    let down_at = page.now();
    page.set(API, Status::Down).await;
    page.run(4).await;
    let id = page.incidents().await[0]["id"].clone();
    let rule =
        |seconds: u32| json!({"outage": {"mode": "delayed", "delay_seconds": seconds}, "slowdown": {"mode": "off"}});
    page.configure(rule(900)).await;
    assert_eq!(page.incident(&id).await["automation"]["publish_at"], down_at + 900);
    page.run(8).await;
    assert!(page.public().await.is_empty());
    page.configure(rule(600)).await;
    page.tick().await;
    assert_eq!(page.public().await.len(), 1);
}

#[tokio::test]
async fn name_older_than_its_limit_is_cut_in_a_message() {
    let page = Fixture::new().await;
    page.sql("UPDATE page_component SET name = printf('%.*c', 5000, 'a') WHERE id = 1")
        .await;
    page.configure(json!({
        "outage": {"mode": "immediate", "body_markdown": "{service} ".repeat(10)}, "slowdown": {"mode": "off"}
    }))
    .await;
    page.set(API, Status::Down).await;
    page.tick().await;
    let public = page.public().await;
    let body = public[0]["incident_updates"][0]["body"].as_str().unwrap();
    assert!((2000..=2010).contains(&body.len()), "{}", body.len());
}

#[tokio::test]
async fn service_that_cannot_be_followed_does_not_stop_the_others() {
    let page = Fixture::new().await;
    page.outage("immediate").await;
    page.sql(
        "CREATE TRIGGER fixture_failure BEFORE INSERT ON incident_episode WHEN NEW.component_id = 1
         BEGIN SELECT RAISE(ABORT, 'fixture'); END",
    )
    .await;
    page.set(API, Status::Down).await;
    page.set(SHOP, Status::Down).await;
    page.tick().await;
    let public = page.public().await;
    assert_eq!(public.len(), 1);
    assert_eq!(public[0]["name"], "Outage: Shop");
}

#[tokio::test]
async fn common_failure_is_one_incident() {
    let page = Fixture::new().await;
    page.outage("immediate").await;
    page.set(API, Status::Down).await;
    page.tick().await;
    page.run(2).await;
    page.set(SHOP, Status::Down).await;
    page.tick().await;
    let public = page.public().await;
    assert_eq!(public.len(), 1);
    assert_eq!(public[0]["name"], "Outage: API and Shop");
    assert_eq!(public[0]["components"].as_array().unwrap().len(), 2);
    assert_eq!(public[0]["incident_updates"].as_array().unwrap().len(), 1);

    page.set(API, Status::Up).await;
    page.run(15).await;
    assert_eq!(page.public().await[0]["status"], "investigating");
    page.set(SHOP, Status::Up).await;
    page.run(10).await;
    assert_eq!(page.incidents().await[0]["status"], "resolved");
}

#[tokio::test]
async fn manual_service_is_never_published_with_the_others() {
    let page = Fixture::new().await;
    page.configure(json!({
        "outage": {"mode": "delayed"}, "slowdown": {"mode": "off"},
        "components": [{"component_id": SHOP, "outage": {"mode": "manual"}}]
    }))
    .await;
    page.set(SHOP, Status::Down).await;
    page.set(API, Status::Down).await;
    page.run(10).await;
    let public = page.public().await;
    assert_eq!(public.len(), 1);
    assert_eq!(public[0]["name"], "Outage: API");
    assert_eq!(public[0]["components"].as_array().unwrap().len(), 1);
    let drafts: Vec<_> = page
        .incidents()
        .await
        .into_iter()
        .filter(|incident| incident["published_at"].is_null())
        .collect();
    assert_eq!(drafts.len(), 1);
    assert_eq!(
        page.incident(&drafts[0]["id"]).await["components"],
        json!([{"id": SHOP, "override_state": null}])
    );
}

#[tokio::test]
async fn service_can_be_faster_than_its_page() {
    let page = Fixture::new().await;
    page.configure(json!({
        "outage": {"mode": "delayed", "title": "{service} is down", "body_markdown": "**{service}** does not answer."},
        "slowdown": {"mode": "off"},
        "components": [{"component_id": SHOP, "outage": {"mode": "immediate"}}]
    }))
    .await;
    page.sql("UPDATE page_component SET name = 'Shop *EU*' WHERE id = 2")
        .await;
    page.set(API, Status::Down).await;
    page.set(SHOP, Status::Down).await;
    page.tick().await;
    let public = page.public().await;
    assert_eq!(public.len(), 1);
    assert_eq!(public[0]["name"], "Shop *EU* is down");
    assert_eq!(public[0]["incident_updates"][0]["body"], "Shop *EU* does not answer.");
    page.run(5).await;
    let public = page.public().await;
    assert_eq!(public.len(), 1);
    assert_eq!(public[0]["name"], "API and Shop *EU* is down");
}

#[tokio::test]
async fn person_stops_the_automation_for_good() {
    let page = Fixture::new().await;
    page.outage("delayed").await;
    for (method, action, body) in [
        (Method::PATCH, "", json!({"name": "Checking the API"})),
        (Method::POST, "/take-over", Value::Null),
    ] {
        page.set(API, Status::Down).await;
        page.tick().await;
        let id = page.incidents().await.pop().unwrap()["id"].clone();
        assert!(page.incident(&id).await["automation"].is_object());
        page.manage(method, &format!("/api/v1/incidents/{id}{action}"), body)
            .await;
        assert!(page.incident(&id).await.get("automation").is_none());
        page.run(10).await;
        assert!(page.public().await.is_empty());
        page.set(API, Status::Up).await;
        page.run(1).await;
    }

    page.outage("immediate").await;
    page.set(API, Status::Down).await;
    page.tick().await;
    let id = page.incidents().await.pop().unwrap()["id"].clone();
    // The person writes at the very moment the service recovers.
    page.set(API, Status::Up).await;
    page.manage(
        Method::POST,
        &format!("/api/v1/incidents/{id}/updates"),
        json!({"status": "identified", "body_markdown": "A disk is full."}),
    )
    .await;
    page.run(20).await;
    assert_eq!(page.stages(&id).await, ["investigating", "identified"]);
    assert_eq!(page.public().await[0]["status"], "identified");

    // Their incident speaks for the service: no second message about it.
    page.set(API, Status::Down).await;
    page.run(5).await;
    assert_eq!(page.public().await.len(), 1);
}

#[tokio::test]
async fn restart_neither_loses_nor_repeats_a_message() {
    let mut page = Fixture::new().await;
    page.outage("delayed").await;
    page.set(API, Status::Down).await;
    page.run(2).await;
    page.restart().await;
    page.run(2).await;
    assert!(page.public().await.is_empty());
    page.run(1).await;
    assert_eq!(page.public().await.len(), 1);
    page.restart().await;
    page.run(3).await;
    let incidents = page.incidents().await;
    assert_eq!(incidents.len(), 1);
    assert_eq!(page.stages(&incidents[0]["id"]).await, ["investigating"]);
}

#[tokio::test]
async fn message_waits_while_the_checks_prove_nothing() {
    let page = Fixture::started(3 * 60 + 3600).await;
    page.outage("immediate").await;
    let held = async |reason: &str| {
        assert!(page.public().await.is_empty(), "{reason}");
        let id = page.incidents().await.pop().unwrap()["id"].clone();
        assert_eq!(page.incident(&id).await["automation"]["hold"], reason);
    };

    page.sql(
        "INSERT INTO maintenance (id, org_id, name, kind, started_at, created_at) VALUES (1, 1, 'Work', 'manual', 1, 1);
         INSERT INTO maintenance_monitor (org_id, maintenance_id, monitor_id) VALUES (1, 1, 1);",
    )
    .await;
    page.set(API, Status::Down).await;
    page.run(2).await;
    held("maintenance").await;
    page.sql("DELETE FROM maintenance").await;

    page.sql("UPDATE page_component SET operator_override = 'operational' WHERE id = 1")
        .await;
    page.run(1).await;
    held("forced_state").await;
    page.sql("UPDATE page_component SET operator_override = NULL WHERE id = 1")
        .await;

    // The collector of this check is silent.
    page.now.fetch_add(3600, Ordering::Relaxed);
    page.tick().await;
    held("no_data").await;

    page.run(1).await;
    assert_eq!(page.public().await.len(), 1);
}

#[tokio::test]
async fn location_that_fails_as_a_whole_stays_a_draft() {
    let page = Fixture::started(12 * 60).await;
    page.outage("immediate").await;
    // A group is judged by the monitors it holds.
    page.sql(
        "INSERT INTO monitor (id, org_id, name, active, location_id, kind, spec, interval, retry_interval,
             max_retries, timeout, resend_interval, upside_down, expiry_notification)
         VALUES (4, 1, 'private-group', 1, 1, 'group', X'00', 60, 60, 0, 10, 0, 0, 0);
         UPDATE monitor SET parent = 4 WHERE id = 1;
         UPDATE page_component SET monitor_id = 4 WHERE id = 1;",
    )
    .await;
    page.run(1).await;
    page.now.fetch_add(60, Ordering::Relaxed);
    for monitor in [API, 4, SHOP, WITNESS] {
        page.set(monitor, Status::Down).await;
    }
    page.run(10).await;
    assert!(page.public().await.is_empty());
    let id = page.incidents().await.pop().unwrap()["id"].clone();
    assert_eq!(page.incident(&id).await["automation"]["hold"], "location");

    // One monitor of the location answers: the others are really down.
    page.set(WITNESS, Status::Up).await;
    page.tick().await;
    let public = page.public().await;
    assert_eq!(public.len(), 1);
    assert_eq!(public[0]["name"], "Outage: API and Shop");
}

#[tokio::test]
async fn slowdown_has_its_own_rule_and_text() {
    let page = Fixture::new().await;
    page.sql("UPDATE page_component SET latency_threshold_ms = 500 WHERE id = 1; UPDATE status_page SET locale = 'fr'")
        .await;
    page.configure(json!({"outage": {"mode": "manual"}, "slowdown": {"mode": "immediate"}}))
        .await;
    page.answers_in(API, 900);
    page.run(2).await;
    assert!(page.incidents().await.is_empty());
    page.run(1).await;
    let public = page.public().await;
    assert_eq!(public.len(), 1);
    assert_eq!(public[0]["name"], "Ralentissement : API");
    assert_eq!(public[0]["impact"], "minor");
    page.run(5).await;
    assert_eq!(page.incidents().await.len(), 1);

    page.answers_in(API, 100);
    page.run(2).await;
    assert_eq!(page.public().await[0]["status"], "investigating");
    page.run(1).await;
    assert_eq!(page.public().await[0]["status"], "monitoring");
    page.run(10).await;
    assert_eq!(page.incidents().await[0]["status"], "resolved");
}

#[tokio::test]
async fn a_component_that_leaves_its_monitor_does_not_stop_the_others() {
    let page = Fixture::new().await;
    page.sql("UPDATE page_component SET latency_threshold_ms = 500").await;
    page.configure(json!({"outage": {"mode": "immediate"}, "slowdown": {"mode": "immediate"}}))
        .await;
    page.answers_in(API, 900);
    page.run(3).await;
    assert_eq!(page.public().await.len(), 1);

    let scope = OrgScope { org_id: 1 };
    let pages = PageRepo::new(page.store.clone(), Key::from_bytes(&[7; 32]), Arc::new(NoAudit));
    let mut fields = pages.get_component(&scope, 1, API).await.unwrap().fields;
    fields.monitor_id = None;
    fields.latency_threshold_ms = None;
    fields.supplier = Some(SupplierSelection {
        url: "https://status.example.org/".into(),
        component_id: "api".into(),
    });
    let actor = AuditActor::Account(1);
    pages.update_component(&scope, actor, 1, API, fields).await.unwrap();
    page.set(SHOP, Status::Down).await;
    page.run(3).await;
    let public = page.public().await;
    assert_eq!(public.len(), 2);
    assert!(public.iter().all(|incident| incident["status"] == "investigating"));
}

#[tokio::test]
async fn audit_log_names_no_person() {
    let page = Fixture::new().await;
    page.outage("immediate").await;
    page.set(API, Status::Down).await;
    page.tick().await;
    page.set(API, Status::Up).await;
    page.run(10).await;
    let actions: Vec<(String, String)> = page
        .store
        .read(|conn| {
            let mut query =
                conn.prepare("SELECT actor_kind, action FROM audit_event WHERE resource = 'incident' ORDER BY id")?;
            let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap();
    let expected = [
        "incident.draft.automatic",
        "incident.publish.automatic",
        "incident.recovery.automatic",
        "incident.resolve.automatic",
    ];
    assert_eq!(
        actions,
        expected.map(|action| ("automation".to_owned(), action.to_owned()))
    );
}
