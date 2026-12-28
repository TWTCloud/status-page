use async_trait::async_trait;
use aws_lc_rs::digest::{digest, SHA256};
use axum::body::{to_bytes, Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::{header, HeaderMap, Method, Request, StatusCode};
use axum::Router;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::ops::Range;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;
use twt_status::backup::{restore, RestoreSource};
use twt_status::clock;
use twt_status::crypto::Key;
use twt_status::engine::{Beat, Sink, Status};
use twt_status::error::Result;
use twt_status::http::admin::{credential_digest, csrf_token, AdminState, SESSION_COOKIE};
use twt_status::http::{router_with_phase3, AppState};
use twt_status::monitor::{repo as monitors, Kind, Monitor, Timing};
use twt_status::phase3::Phase3;
use twt_status::public_snapshot::{Publication, SnapshotStorage, MAX_AGE_SECONDS};
use twt_status::store::{OrgScope, Store, StoreSink};
use url::Url;
use uuid::Uuid;

const HOST: &str = "status.example.com";
const ORIGIN: &str = "https://status.example.com";
const SHELL: &str = "https://page.example.org";
const SESSION: &str = "phase3-test-session";
const WRITER: &str = "phase3-test-writer";
const READER: &str = "phase3-test-reader";
const OTHER: &str = "phase3-test-other";

#[derive(Default)]
struct MemorySnapshots(Mutex<BTreeMap<String, Bytes>>);

fn object(page: &Publication, name: impl std::fmt::Display) -> String {
    format!(
        "{}/{}/{}/{name}",
        page.storage_epoch().unwrap_or_default(),
        page.page_id(),
        page.revision()
    )
}

#[async_trait]
impl SnapshotStorage for MemorySnapshots {
    async fn manifest(&self, page: &Publication) -> Result<Option<Bytes>> {
        Ok(self.0.lock().unwrap().get(&object(page, "manifest")).cloned())
    }

    async fn generation_range(
        &self,
        page: &Publication,
        generation: Uuid,
        range: Range<usize>,
    ) -> Result<Option<Bytes>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get(&object(page, generation))
            .map(|body| body.slice(range)))
    }

    async fn stage_generation(&self, page: &Publication, generation: Uuid, body: Bytes) -> Result<()> {
        self.0.lock().unwrap().insert(object(page, generation), body);
        Ok(())
    }

    async fn commit_manifest(&self, page: &Publication, body: Bytes) -> Result<()> {
        self.0.lock().unwrap().insert(object(page, "manifest"), body);
        Ok(())
    }
}

struct Fixture {
    directory: tempfile::TempDir,
    store: Store,
    phase3: Phase3,
    app: Router,
    now: Arc<AtomicI64>,
}

impl Fixture {
    async fn new(snapshots: Option<Arc<dyn SnapshotStorage>>) -> Self {
        Self::build(snapshots, None).await
    }

    async fn build(snapshots: Option<Arc<dyn SnapshotStorage>>, shell_origin: Option<Url>) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("data")).await.unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let now = Arc::new(AtomicI64::new(clock::now()));
        let seed_time = now.load(Ordering::Relaxed);
        store.write(move |tx| {
            tx.execute_batch(
                "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Private organisation', 0);
                 INSERT INTO account (id, email, password_hash, created_at)
                 VALUES (1, 'editor@example.com', 'fixture', 0);
                 INSERT INTO membership (org_id, account_id, role, created_at) VALUES (1, 1, 'editor', 0), (2, 1, 'editor', 0);"
            )?;
            tx.execute(
                "INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at, preferred_org_id)
                 VALUES (1, ?1, ?2, ?2, ?2, 1)", rusqlite::params![credential_digest(SESSION).as_slice(), seed_time],
            )?;
            for (org, secret, scope) in [(1, WRITER, "write"), (1, READER, "read"), (2, OTHER, "write")] {
                tx.execute(
                    "INSERT INTO api_token (org_id, hash, name, scope, issued_by, created_at)
                     VALUES (?1, ?2, 'Fixture', ?3, 1, ?4)", rusqlite::params![org, credential_digest(secret).as_slice(), scope, seed_time],
                )?;
            }
            Ok(())
        }).await.unwrap();
        for scope in [OrgScope { org_id: 1 }, OrgScope { org_id: 2 }] {
            monitors::create(
                &scope,
                &store,
                &key,
                Monitor {
                    id: 0,
                    org_id: scope.org_id,
                    name: format!("private-monitor-{}", scope.org_id),
                    description: None,
                    kind: Kind::Push,
                    active: true,
                    location_id: 1,
                    timing: Timing::default(),
                    parent: None,
                    upside_down: false,
                    expiry_notification: false,
                    notifications: Vec::new(),
                },
            )
            .await
            .unwrap();
        }
        let url = Url::parse(ORIGIN).unwrap();
        let time = now.clone();
        let phase3 = Phase3::with_shell_origin(
            store.clone(),
            &key,
            url.clone(),
            shell_origin,
            vec![],
            snapshots,
            Arc::new(move || time.load(Ordering::Relaxed)),
        )
        .unwrap();
        let mut admin = AdminState::new(store.clone()).with_security(key.clone(), url);
        admin.access = Arc::new(twt_status::http::admin::access::Access::new(store.clone()));
        let identity = Arc::new(twt_status::http::admin::identity::Identity::new(
            store.clone(),
            key,
            vec![],
        ));
        admin.identity = identity.clone();
        let app =
            router_with_phase3(AppState { store: store.clone() }, admin, &phase3).layer(axum::Extension(identity));
        Self {
            directory,
            store,
            phase3,
            app,
            now,
        }
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        credential: Option<&str>,
        body: Value,
    ) -> (StatusCode, HeaderMap, Bytes) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .header(header::CONTENT_TYPE, "application/json");
        match credential {
            Some("session" | "session-no-csrf") => {
                request = request
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={SESSION}"))
                    .header(header::ORIGIN, ORIGIN)
                    .header("x-organisation", "default");
                if credential == Some("session") {
                    request = request.header("x-csrf-token", csrf_token(SESSION).expose());
                }
            }
            Some(secret) => request = request.header(header::AUTHORIZATION, format!("Bearer {secret}")),
            None => {}
        }
        let mut request = request.body(Body::from(body.to_string())).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo("192.0.2.10:12345".parse::<SocketAddr>().unwrap()));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        (
            parts.status,
            parts.headers,
            to_bytes(body, 8 * 1024 * 1024).await.unwrap(),
        )
    }

    async fn write(&self, method: Method, path: &str, token: &str, body: Value) -> Value {
        let (status, _, bytes) = self.request(method, path, Some(token), body).await;
        assert!(
            status.is_success(),
            "{path} returned {status}: {}",
            String::from_utf8_lossy(&bytes)
        );
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    async fn page(&self, slug: &str, title: &str, token: &str, monitor: i64) -> (i64, String) {
        let page = self
            .write(
                Method::POST,
                "/api/v1/pages",
                token,
                json!({"slug":slug,"title":title,"visibility":"unlisted"}),
            )
            .await;
        let id = page["id"].as_i64().unwrap();
        let component = self
            .write(
                Method::POST,
                &format!("/api/v1/pages/{id}/components"),
                token,
                json!({"monitor_id":monitor,"name":title,"published":true}),
            )
            .await;
        self.write(Method::POST, &format!("/api/v1/pages/{id}/publish"), token, Value::Null)
            .await;
        (id, component["public_id"].as_str().unwrap().into())
    }

    async fn get(&self, path: &str) -> Bytes {
        let (status, headers, body) = self.request(Method::GET, path, None, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(!headers.contains_key(header::SET_COOKIE));
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        body
    }

    async fn get_json(&self, path: &str) -> Value {
        serde_json::from_slice(&self.get(path).await).unwrap()
    }
}

#[tokio::test]
async fn anonymous_route_inventory_is_denied_by_default() {
    let fixture = Fixture::new(None).await;
    let document = fixture
        .request(Method::GET, "/api/v1/openapi.json", None, Value::Null)
        .await
        .2;
    let document: Value = serde_json::from_slice(&document).unwrap();
    let paths = document["paths"].as_object().unwrap();
    assert!(paths.contains_key("/api/v1/pages/{page}/publish"));
    assert!(paths.contains_key("/api/v1/incidents/{id}/resolve"));
    for (path, operations) in paths {
        let mut actual_path = String::new();
        let mut path_param = false;
        for character in path.chars() {
            match character {
                '{' => path_param = true,
                '}' => {
                    path_param = false;
                    actual_path.push('1');
                }
                character if !path_param => actual_path.push(character),
                _ => {}
            }
        }
        for (verb, operation) in operations.as_object().unwrap() {
            if operation["security"]
                .as_array()
                .is_some_and(|schemes| schemes.is_empty())
            {
                continue;
            }
            let method = Method::from_bytes(verb.to_ascii_uppercase().as_bytes()).unwrap();
            let (status, _, _) = fixture.request(method, &actual_path, None, json!({})).await;
            assert!(
                matches!(status, StatusCode::UNAUTHORIZED | StatusCode::NOT_FOUND),
                "{verb} {path}: {status}"
            );
        }
    }

    let mutation = "/api/v1/pages";
    for credential in [READER, "session-no-csrf"] {
        let (status, _, _) = fixture
            .request(Method::POST, mutation, Some(credential), json!({"slug":"denied"}))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let page = fixture
        .write(
            Method::POST,
            mutation,
            "session",
            json!({"slug":"permitted","title":"Example"}),
        )
        .await;
    assert_eq!(page["slug"], "permitted");
    let count = fixture
        .store
        .read(|conn| Ok(conn.query_row("SELECT count(*) FROM status_page", [], |row| row.get::<_, i64>(0))?))
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn two_orgs_never_share_public_payloads() {
    let fixture = Fixture::new(Some(Arc::new(MemorySnapshots::default()))).await;
    let (page, component) = fixture.page("north", "North public", WRITER, 1).await;
    let (_, other_component) = fixture.page("south", "South public", OTHER, 2).await;
    let incident = fixture
        .write(
            Method::POST,
            "/api/v1/incidents",
            WRITER,
            json!({
                "page_id":page,"name":"North notice","impact":"minor","body_markdown":"Public update","components":[]
            }),
        )
        .await;
    fixture
        .write(
            Method::POST,
            &format!("/api/v1/incidents/{}/publish", incident["id"]),
            WRITER,
            Value::Null,
        )
        .await;
    let event = incident["public_id"].as_str().unwrap();
    for suffix in [
        "".into(),
        "history".into(),
        "summary.json".into(),
        "history.json".into(),
        "incidents.json".into(),
        format!("incidents/{event}"),
        format!("incidents/{event}.json"),
        format!("components/{component}.json"),
        format!("components/{component}/badge/status.svg"),
        "rss.xml".into(),
        "atom.xml".into(),
    ] {
        let body = fixture.get(&format!("/p/north/{suffix}")).await;
        let text = String::from_utf8_lossy(&body);
        for private in [
            "South public",
            "private-monitor",
            "Private organisation",
            &other_component,
        ] {
            assert!(!text.contains(private), "{suffix} contains {private}");
        }
    }
    for suffix in [
        format!("incidents/{event}"),
        format!("incidents/{event}.json"),
        format!("components/{component}.json"),
        format!("components/{component}/badge/status.svg"),
    ] {
        assert_eq!(
            fixture
                .request(Method::GET, &format!("/p/south/{suffix}"), None, Value::Null)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }
    fixture.phase3.publish_snapshots_once().await.unwrap();
    let north = fixture.get_json("/p/north/snapshot/manifest.json").await;
    let north_generation = north["generation"].as_str().unwrap();
    let foreign_snapshot = format!("/p/south/snapshot/{north_generation}/summary.json");
    assert_eq!(
        fixture
            .request(Method::GET, &foreign_snapshot, None, Value::Null)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fixture
            .request(Method::GET, &format!("/api/v1/pages/{page}"), Some(OTHER), Value::Null)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fixture
            .request(Method::POST, "/p/north/summary.json", None, json!({}))
            .await
            .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
}

#[tokio::test]
async fn engine_beat_to_public_incident_lifecycle() {
    let fixture = Fixture::new(None).await;
    let (page, _) = fixture.page("example", "Example Status", WRITER, 1).await;
    let sink = StoreSink::new(fixture.store.clone());
    for elapsed in [2, 1] {
        sink.record(
            Beat {
                uuid: Uuid::new_v4(),
                org_id: 1,
                monitor_id: 1,
                time: clock::now() - elapsed,
                status: Status::Down,
                msg: "private-beat-message".into(),
                ping_ms: None,
                important: true,
                duration_s: 30,
                retries: 0,
            },
            None,
        )
        .await
        .unwrap();
    }
    fixture.phase3.reconcile_drafts().await.unwrap();
    fixture.phase3.reconcile_drafts().await.unwrap();
    let list = fixture
        .write(
            Method::GET,
            &format!("/api/v1/incidents?page_id={page}"),
            WRITER,
            Value::Null,
        )
        .await;
    let drafts = list["items"].as_array().unwrap();
    assert_eq!(drafts.len(), 1);
    let draft = &drafts[0];
    assert_eq!(draft["automatic"], true);
    let id = draft["id"].as_i64().unwrap();
    let public_id = draft["public_id"].as_str().unwrap();
    let path = format!("/p/example/incidents/{public_id}.json");
    assert_eq!(
        fixture.request(Method::GET, &path, None, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
    let publish = format!("/api/v1/incidents/{id}/publish");
    assert_eq!(
        fixture
            .request(Method::POST, &publish, Some(WRITER), Value::Null)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    fixture.write(Method::POST, &publish, "session", Value::Null).await;
    assert_eq!(fixture.get_json(&path).await["incident"]["status"], "investigating");
    fixture
        .write(
            Method::POST,
            &format!("/api/v1/incidents/{id}/resolve"),
            WRITER,
            json!({"body_markdown":"Service restored."}),
        )
        .await;
    let body = fixture.get(&path).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["incident"]["status"],
        "resolved"
    );
    assert!(!String::from_utf8_lossy(&body).contains("private-beat-message"));
}

const REPORT_TEXT: &str = "Requests stopped reaching the service.";
const REPORT_EDIT: &str = "Requests stopped reaching one service.";
const REPORT_IMPACT: &str = "Requests timed out.";
const REPORT_FOLLOW_UP: &str = "Add a health check.";

fn report_fields(what_happened: &str) -> Value {
    json!({ "what_happened": what_happened, "impact": REPORT_IMPACT, "cause": "", "follow_up": REPORT_FOLLOW_UP })
}

async fn report_incident(fixture: &Fixture, page: i64) -> (String, String, i64) {
    let component = fixture
        .store
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT id FROM page_component WHERE org_id = 1 AND page_id = ?1",
                [page],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    let incident = fixture
        .write(
            Method::POST,
            "/api/v1/incidents",
            WRITER,
            json!({
                "page_id": page, "name": "Service disruption", "impact": "minor",
                "body_markdown": "The service is being checked.",
                "components": [{ "id": component }]
            }),
        )
        .await;
    let id = incident["id"].as_i64().unwrap();
    let started = incident["created_at"].as_i64().unwrap() - 300;
    fixture
        .store
        .write(move |tx| {
            tx.execute(
                "UPDATE incident SET created_at = ?2 WHERE org_id = 1 AND id = ?1",
                rusqlite::params![id, started],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let api = format!("/api/v1/incidents/{id}");
    fixture
        .write(Method::POST, &format!("{api}/publish"), WRITER, Value::Null)
        .await;
    let public_id = incident["public_id"].as_str().unwrap().to_owned();
    (api, public_id, started)
}

async fn resolve_report_incident(fixture: &Fixture, api: &str) -> i64 {
    let incident = fixture
        .write(
            Method::POST,
            &format!("{api}/resolve"),
            WRITER,
            json!({ "body_markdown": "The service was restored." }),
        )
        .await;
    let resolved = incident["resolved_at"].as_i64().unwrap();
    fixture.now.fetch_max(resolved, Ordering::Relaxed);
    resolved
}

async fn freeze_report_page(fixture: &Fixture) -> String {
    fixture.phase3.publish_snapshots_once().await.unwrap();
    let manifest = fixture.get_json("/p/example/snapshot/manifest.json").await;
    format!("/p/example/snapshot/{}", manifest["generation"].as_str().unwrap())
}

#[tokio::test]
async fn incident_report_stays_private_until_published_and_can_be_edited_and_withdrawn() {
    let storage = Arc::new(MemorySnapshots::default());
    let fixture = Fixture::new(Some(storage.clone())).await;
    let (page, component) = fixture.page("example", "Example Status", WRITER, 1).await;
    let (api, public_id, started) = report_incident(&fixture, page).await;
    let resolved = resolve_report_incident(&fixture, &api).await;
    let report_path = format!("{api}/report");
    let detail = format!("incidents/{public_id}.json");
    let detail_page = format!("incidents/{public_id}");
    let component_json = format!("components/{component}.json");
    let badge = format!("components/{component}/badge/status.svg");
    let json_paths = [
        detail.as_str(),
        "incidents.json",
        "summary.json",
        "history.json",
        component_json.as_str(),
    ];
    let mut baseline = Vec::new();
    for path in json_paths.into_iter().chain([
        "",
        "history",
        detail_page.as_str(),
        badge.as_str(),
        "rss.xml",
        "atom.xml",
    ]) {
        baseline.push((path, fixture.get(&format!("/p/example/{path}")).await));
    }
    let initial_detail: Value = serde_json::from_slice(&baseline[0].1).unwrap();
    assert!(initial_detail["incident"].get("report").is_none());
    let initial_copy = freeze_report_page(&fixture).await;

    let fields = report_fields(&format!("{REPORT_TEXT} <script>hidden-html-marker</script>"));
    let draft = fixture.write(Method::PUT, &report_path, WRITER, fields.clone()).await;
    assert_eq!(draft["report"]["what_happened"], fields["what_happened"]);
    assert!(draft["report"]["published_at"].is_null());
    assert_eq!(draft["duration_seconds"], resolved - started);
    for (path, body) in &baseline {
        assert_eq!(fixture.get(&format!("/p/example/{path}")).await, *body, "{path}");
    }

    // Saving a draft leaves the existing public generation usable.
    assert_eq!(fixture.get(&format!("{initial_copy}/{detail}")).await, baseline[0].1);
    let draft_copy = freeze_report_page(&fixture).await;
    for (path, body) in &baseline[..json_paths.len()] {
        assert_eq!(fixture.get(&format!("{draft_copy}/{path}")).await, *body, "{path}");
    }
    for body in storage.0.lock().unwrap().values() {
        let body = String::from_utf8_lossy(body);
        for marker in [REPORT_TEXT, REPORT_IMPACT, REPORT_FOLLOW_UP, "hidden-html-marker"] {
            assert!(!body.contains(marker));
        }
    }

    let pending = fixture
        .write(Method::POST, &format!("{report_path}/publish"), WRITER, Value::Null)
        .await;
    let published_at = pending["report"]["published_at"].as_i64().unwrap();
    fixture.now.fetch_max(published_at, Ordering::Relaxed);
    let published = fixture.get_json(&format!("/p/example/{detail}")).await;
    assert_eq!(published["incident"]["created_at"], clock::stamp(started));
    assert_eq!(published["incident"]["resolved_at"], clock::stamp(resolved));
    assert_eq!(published["incident"]["components"][0]["id"], component);
    assert_eq!(published["incident"]["components"][0]["name"], "Example Status");
    let report = &published["incident"]["report"];
    assert_eq!(report["duration_seconds"], resolved - started);
    assert_eq!(report["published_at"], clock::stamp(published_at));
    assert_eq!(report["what_happened"], REPORT_TEXT);
    assert_eq!(report["impact"], REPORT_IMPACT);
    assert_eq!(report["cause"], "");
    assert_eq!(report["follow_up"], REPORT_FOLLOW_UP);
    let archive = fixture.get_json("/p/example/incidents.json").await;
    assert_eq!(archive["incidents"][0]["report"], *report);
    let started_at = clock::utc_minute(started);
    let resolved_at = clock::utc_minute(resolved);
    let duration = format!("{} min", (resolved - started) / 60);
    for feed in ["rss.xml", "atom.xml"] {
        let bytes = fixture.get(&format!("/p/example/{feed}")).await;
        let xml = String::from_utf8_lossy(&bytes);
        for part in [
            REPORT_TEXT,
            REPORT_IMPACT,
            REPORT_FOLLOW_UP,
            &detail_page,
            &started_at,
            &resolved_at,
            &duration,
        ] {
            assert!(xml.contains(part), "{feed} is missing {part}");
        }
        assert!(!xml.contains("hidden-html-marker"));
        assert_eq!(xml.matches("<item>").count() + xml.matches("<entry>").count(), 1);
    }
    let published_copy = freeze_report_page(&fixture).await;
    let frozen = fixture.get_json(&format!("{published_copy}/{detail}")).await;
    assert_eq!(frozen["incident"]["report"], *report);

    let mut edit = report_fields(REPORT_EDIT);
    assert_eq!(
        fixture
            .request(Method::PUT, &report_path, Some(WRITER), edit.clone())
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        fixture.get_json(&format!("/p/example/{detail}")).await["incident"]["report"],
        *report
    );
    edit["update_published"] = json!(true);
    let edited = fixture.write(Method::PUT, &report_path, WRITER, edit).await;
    fixture
        .now
        .fetch_max(edited["report"]["updated_at"].as_i64().unwrap(), Ordering::Relaxed);
    assert_eq!(edited["report"]["published_at"], published_at);
    let edited_copy = freeze_report_page(&fixture).await;
    for path in [
        format!("/p/example/{detail}"),
        format!("{edited_copy}/{detail}"),
        "/p/example/rss.xml".into(),
        "/p/example/atom.xml".into(),
    ] {
        let bytes = fixture.get(&path).await;
        let body = String::from_utf8_lossy(&bytes);
        assert!(body.contains(REPORT_EDIT));
        assert!(!body.contains(REPORT_TEXT));
    }

    let withdrawn = fixture
        .write(Method::POST, &format!("{report_path}/withdraw"), WRITER, Value::Null)
        .await;
    assert!(withdrawn["report"]["published_at"].is_null());
    assert_eq!(withdrawn["report"]["what_happened"], REPORT_EDIT);
    assert_eq!(
        fixture
            .request(Method::GET, &format!("{edited_copy}/{detail}"), None, Value::Null)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let withdrawn_copy = freeze_report_page(&fixture).await;
    for path in [
        format!("/p/example/{detail}"),
        format!("{withdrawn_copy}/{detail}"),
        format!("{withdrawn_copy}/incidents.json"),
        "/p/example/incidents.json".into(),
        "/p/example/rss.xml".into(),
        "/p/example/atom.xml".into(),
    ] {
        let bytes = fixture.get(&path).await;
        let body = String::from_utf8_lossy(&bytes);
        assert!(!body.contains(REPORT_EDIT));
        assert!(!body.contains("\"report\""));
    }
}

#[tokio::test]
async fn incident_report_reopen_returns_the_published_report_to_draft() {
    let fixture = Fixture::new(Some(Arc::new(MemorySnapshots::default()))).await;
    let (page, _) = fixture.page("example", "Example Status", WRITER, 1).await;
    let (api, public_id, _) = report_incident(&fixture, page).await;
    resolve_report_incident(&fixture, &api).await;
    let report_path = format!("{api}/report");
    let publish = format!("{report_path}/publish");
    let detail = format!("incidents/{public_id}.json");
    fixture
        .write(Method::PUT, &report_path, WRITER, report_fields(REPORT_TEXT))
        .await;
    fixture.write(Method::POST, &publish, WRITER, Value::Null).await;
    let published_copy = freeze_report_page(&fixture).await;
    let old_snapshot = format!("{published_copy}/{detail}");
    assert_eq!(
        fixture.get_json(&old_snapshot).await["incident"]["report"]["what_happened"],
        REPORT_TEXT
    );

    // A reopening clears the resolution regardless of which workflow makes the change.
    fixture
        .store
        .write(move |tx| {
            tx.execute(
                "UPDATE incident SET status = 'investigating', resolved_at = NULL
                 WHERE org_id = 1 AND page_id = ?1 AND public_id = ?2",
                rusqlite::params![page, public_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let draft = fixture.write(Method::GET, &report_path, READER, Value::Null).await;
    assert!(draft["report"]["published_at"].is_null());
    assert!(draft["duration_seconds"].is_null());
    assert_eq!(draft["report"]["what_happened"], REPORT_TEXT);
    assert_eq!(
        fixture.request(Method::GET, &old_snapshot, None, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fixture
            .request(Method::POST, &publish, Some(WRITER), Value::Null)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    for status in ["investigating", "resolved"] {
        if status == "resolved" {
            resolve_report_incident(&fixture, &api).await;
        }
        let copy = freeze_report_page(&fixture).await;
        for path in [format!("/p/example/{detail}"), format!("{copy}/{detail}")] {
            let event = fixture.get_json(&path).await;
            assert_eq!(event["incident"]["status"], status);
            assert!(event["incident"].get("report").is_none());
        }
        for feed in ["rss.xml", "atom.xml"] {
            let bytes = fixture.get(&format!("/p/example/{feed}")).await;
            assert!(!String::from_utf8_lossy(&bytes).contains(REPORT_TEXT));
        }
    }
    fixture.write(Method::POST, &publish, WRITER, Value::Null).await;
    assert_eq!(
        fixture.get_json(&format!("/p/example/{detail}")).await["incident"]["report"]["what_happened"],
        REPORT_TEXT
    );
}

#[tokio::test]
async fn incident_report_requires_permissions_and_a_valid_resolved_incident() {
    let fixture = Fixture::new(None).await;
    let (page, _) = fixture.page("example", "Example Status", WRITER, 1).await;
    let (api, _, _) = report_incident(&fixture, page).await;
    let report_path = format!("{api}/report");
    let publish = format!("{report_path}/publish");
    let withdraw = format!("{report_path}/withdraw");
    let fields = report_fields(REPORT_TEXT);
    assert_eq!(
        fixture
            .request(Method::PUT, &report_path, Some(WRITER), fields.clone())
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    resolve_report_incident(&fixture, &api).await;
    let incomplete = fixture
        .write(Method::PUT, &report_path, WRITER, report_fields(""))
        .await;
    assert!(incomplete["report"]["published_at"].is_null());
    assert_eq!(
        fixture
            .request(Method::POST, &publish, Some(WRITER), Value::Null)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        fixture
            .request(
                Method::PUT,
                &report_path,
                Some(WRITER),
                report_fields(&"é".repeat(2001)),
            )
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let saved = fixture
        .write(Method::PUT, &report_path, "session", fields.clone())
        .await;
    for (method, path, body) in [
        (Method::PUT, &report_path, fields),
        (Method::POST, &publish, Value::Null),
        (Method::POST, &withdraw, Value::Null),
    ] {
        for (credential, expected) in [
            (READER, StatusCode::FORBIDDEN),
            ("session-no-csrf", StatusCode::FORBIDDEN),
            (OTHER, StatusCode::NOT_FOUND),
        ] {
            assert_eq!(
                fixture
                    .request(method.clone(), path, Some(credential), body.clone())
                    .await
                    .0,
                expected
            );
        }
    }
    let (status, headers, body) = fixture
        .request(Method::GET, &report_path, Some(READER), Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), saved);
    assert_eq!(
        fixture
            .request(Method::GET, &report_path, Some(OTHER), Value::Null)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fixture.request(Method::GET, &report_path, None, Value::Null).await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn server_and_static_assets_use_the_same_contract() {
    let fixture = Fixture::new(None).await;
    let (_, component) = fixture.page("example", "Example Status", WRITER, 1).await;
    for (served, source) in [
        (
            "/p/example/",
            include_bytes!("../web/public-status/index.html").as_slice(),
        ),
        (
            "/public-status/status.js",
            include_bytes!("../web/public-status/status.js").as_slice(),
        ),
        (
            "/public-status/ui-tokens.css",
            include_bytes!("../web/public-status/ui-tokens.css").as_slice(),
        ),
        (
            "/public-status/widget.js",
            include_bytes!("../web/public-status/widget.js").as_slice(),
        ),
        (
            "/public-status/source.js",
            include_bytes!("../web/public-status/source.js").as_slice(),
        ),
        (
            "/public-status/theme.js",
            include_bytes!("../web/public-status/theme.js").as_slice(),
        ),
        (
            "/public-status/appearance.js",
            include_bytes!("../web/public-status/appearance.js").as_slice(),
        ),
        (
            "/public-status/hanken-grotesk-latin.woff2",
            include_bytes!("../web/fonts/hanken-grotesk-latin.woff2").as_slice(),
        ),
    ] {
        assert_eq!(fixture.get(served).await, source);
    }
    let schema: Value = serde_json::from_str(include_str!("../docs/mockups/status/data/status.schema.json")).unwrap();
    for (path, definition) in [
        ("/p/example/summary.json".to_owned(), "summary"),
        ("/p/example/history.json".to_owned(), "history"),
        ("/p/example/incidents.json".to_owned(), "incident_list"),
        (format!("/p/example/components/{component}.json"), "embed_state"),
    ] {
        let contract = json!({"$ref": format!("#/$defs/{definition}"), "$defs": schema["$defs"]});
        let validator = jsonschema::draft202012::options()
            .should_validate_formats(true)
            .build(&contract)
            .unwrap();
        let document = fixture.get_json(&path).await;
        assert!(validator.is_valid(&document), "{path}: {document}");
    }
}

#[tokio::test]
async fn imported_images_use_the_data_origin_in_the_public_contract() {
    let shell = "https://page.example.test";
    let fixture = Fixture::build(None, Some(Url::parse(shell).unwrap())).await;
    let (page, _) = fixture.page("example", "Example Status", WRITER, 1).await;
    let png = STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNQSOgDAAGyAQ9IFK7eAAAAAElFTkSuQmCC")
        .unwrap();
    let hash: String = digest(&SHA256, &png)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let stored = (hash.clone(), png.clone());
    fixture
        .store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO page_branding (org_id, page_id, kind, hash, content_type, image)
                 VALUES (1, ?1, 'logo', ?2, 'image/png', ?3)",
                rusqlite::params![page, stored.0, stored.1],
            )?;
            tx.execute(
                "UPDATE status_page SET favicon_url = '/images/icon.png' WHERE id = ?1",
                [page],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let data = fixture.get_json("/p/example/summary.json").await;
    let path = format!("/p/example/branding/logo/{hash}");
    assert_eq!(data["page"]["logo_url"], format!("{ORIGIN}{path}"));
    assert_eq!(data["page"]["favicon_url"], "/images/icon.png");
    assert_eq!(data["page"]["url"], format!("{shell}/p/example/"));

    let (status, headers, body) = fixture.request(Method::GET, &path, None, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "image/png");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(body.as_ref(), png);

    let schema: Value = serde_json::from_str(include_str!("../docs/mockups/status/data/status.schema.json")).unwrap();
    let contract = json!({"$ref": "#/$defs/summary", "$defs": schema["$defs"]});
    let validator = jsonschema::draft202012::options()
        .should_validate_formats(true)
        .build(&contract)
        .unwrap();
    assert!(validator.is_valid(&data), "{data}");
}

#[tokio::test]
async fn page_hosted_on_a_shell_origin_gets_links_and_redirects() {
    let storage = Arc::new(MemorySnapshots::default());
    let fixture = Fixture::build(Some(storage), Some(Url::parse(SHELL).unwrap())).await;
    let (page, _) = fixture.page("example", "Example Status", WRITER, 1).await;
    let incident = fixture
        .write(
            Method::POST,
            "/api/v1/incidents",
            WRITER,
            json!({"page_id":page,"name":"Notice","impact":"minor","body_markdown":"Public update","components":[]}),
        )
        .await;
    fixture
        .write(
            Method::POST,
            &format!("/api/v1/incidents/{}/publish", incident["id"]),
            WRITER,
            Value::Null,
        )
        .await;
    let event = incident["public_id"].as_str().unwrap();
    // The administration API stamps the update with the real clock, which may
    // be past the public clock the fixture froze; the feed only lists updates
    // displayed at or before the public clock.
    fixture.now.store(clock::now(), Ordering::Relaxed);

    let summary = fixture.get_json("/p/example/summary.json").await;
    assert_eq!(summary["page"]["url"], format!("{SHELL}/p/example/"));
    let (_, headers, _) = fixture
        .request(Method::GET, "/p/example/summary.json", None, Value::Null)
        .await;
    assert_eq!(headers["x-robots-tag"], "noindex, nofollow");
    assert_eq!(headers[header::ACCESS_CONTROL_EXPOSE_HEADERS], "x-robots-tag");

    let feed = String::from_utf8(fixture.get("/p/example/atom.xml").await.to_vec()).unwrap();
    assert!(
        feed.contains(&format!(r#"<link href="{SHELL}/p/example/"/>"#)),
        "{feed}"
    );
    assert!(
        feed.contains(&format!(r#"<link href="{ORIGIN}/p/example/atom.xml" rel="self"/>"#)),
        "{feed}"
    );
    assert!(feed.contains(&format!("{SHELL}/p/example/incidents/{event}")), "{feed}");

    for (path, location) in [
        ("/p/example".to_owned(), format!("{SHELL}/p/example/")),
        ("/p/example/".to_owned(), format!("{SHELL}/p/example/")),
        (
            "/p/example/history?month=2026-12".to_owned(),
            format!("{SHELL}/p/example/history?month=2026-12"),
        ),
        (
            format!("/p/example/incidents/{event}"),
            format!("{SHELL}/p/example/incidents/{event}"),
        ),
    ] {
        let (status, headers, _) = fixture.request(Method::GET, &path, None, Value::Null).await;
        assert_eq!(status, StatusCode::PERMANENT_REDIRECT, "{path}");
        assert_eq!(headers[header::LOCATION], location.as_str(), "{path}");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store", "{path}");
    }
    for path in ["/p/missing/", "/p/example/incidents/missing"] {
        let (status, _, _) = fixture.request(Method::GET, path, None, Value::Null).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }

    fixture.phase3.publish_snapshots_once().await.unwrap();
    let (status, headers, body) = fixture
        .request(Method::GET, "/p/example/snapshot/manifest.json", None, Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers[header::ACCESS_CONTROL_EXPOSE_HEADERS]
        .to_str()
        .unwrap()
        .contains("x-robots-tag"));
    let generation = serde_json::from_slice::<Value>(&body).unwrap()["generation"]
        .as_str()
        .unwrap()
        .to_owned();
    let frozen = fixture
        .get_json(&format!("/p/example/snapshot/{generation}/summary.json"))
        .await;
    assert_eq!(frozen["page"]["url"], format!("{SHELL}/p/example/"));
}

#[tokio::test]
async fn frozen_response_times_match_live_and_are_revoked_when_disabled() {
    let fixture = Fixture::new(Some(Arc::new(MemorySnapshots::default()))).await;
    let (page, _) = fixture.page("example", "Example Status", WRITER, 1).await;
    let manifest = "/p/example/snapshot/manifest.json";
    let frozen_path = |generation: &Value| {
        let generation = generation.as_str().unwrap();
        format!("/p/example/snapshot/{generation}/response-times.json")
    };
    fixture.phase3.publish_snapshots_once().await.unwrap();
    let disabled = frozen_path(&fixture.get_json(manifest).await["generation"]);
    assert_eq!(
        fixture.request(Method::GET, &disabled, None, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );

    fixture
        .store
        .write(move |tx| {
            tx.execute(
                "UPDATE page_component SET public_response_times = 1 WHERE org_id = 1 AND page_id = ?1",
                [page],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    fixture.phase3.publish_snapshots_once().await.unwrap();
    let enabled = frozen_path(&fixture.get_json(manifest).await["generation"]);
    assert_eq!(
        fixture.get(&enabled).await,
        fixture.get("/p/example/response-times.json").await
    );

    fixture
        .store
        .write(move |tx| {
            tx.execute(
                "UPDATE page_component SET public_response_times = 0 WHERE org_id = 1 AND page_id = ?1",
                [page],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        fixture.request(Method::GET, &enabled, None, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn full_frozen_copy_and_restore_drill() {
    let storage = Arc::new(MemorySnapshots::default());
    let fixture = Fixture::new(Some(storage.clone())).await;
    let (page, component) = fixture.page("example", "Example Status", WRITER, 1).await;
    fixture.phase3.publish_snapshots_once().await.unwrap();
    let manifest = "/p/example/snapshot/manifest.json";
    let generation = fixture.get_json(manifest).await["generation"]
        .as_str()
        .unwrap()
        .to_owned();
    for path in [
        "summary.json".to_owned(),
        "history.json".to_owned(),
        "incidents.json".to_owned(),
        format!("components/{component}.json"),
    ] {
        let actual = fixture.get(&format!("/p/example/snapshot/{generation}/{path}")).await;
        assert_eq!(actual, fixture.get(&format!("/p/example/{path}")).await);
    }
    let backup = fixture.directory.path().join("backup.sqlite3");
    fixture.store.backup(&backup).await.unwrap();
    let bytes = std::fs::read(&backup).unwrap();
    let checksum: String = digest(&SHA256, &bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let key_file = fixture.directory.path().join("instance.key");
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&key_file)
        .unwrap()
        .write_all(&[7; 32])
        .unwrap();
    let recovered = fixture.directory.path().join("recovered");
    let report = restore(
        &recovered,
        &key_file,
        Store::SCHEMA_VERSION,
        RestoreSource::File {
            path: &backup,
            sha256: &checksum,
        },
    )
    .await
    .unwrap();
    assert!(report.directory_synced);
    let restored = Store::open(&recovered).await.unwrap();
    assert_eq!(restored.organization("default").await.unwrap(), OrgScope { org_id: 1 });
    assert!(restored
        .read(move |conn| Ok(conn.query_row(
            "SELECT title FROM status_page WHERE org_id = 1 AND id = ?1",
            [page],
            |row| row.get::<_, String>(0)
        )? == "Example Status"))
        .await
        .unwrap());
    let recovered_projection = Phase3::new(
        restored,
        &Key::from_bytes(&[7; 32]),
        Url::parse(ORIGIN).unwrap(),
        Vec::new(),
        Some(storage),
        Arc::new(clock::now),
    )
    .unwrap();
    let mut request = Request::get(manifest)
        .header(header::HOST, HOST)
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo("192.0.2.10:12345".parse::<SocketAddr>().unwrap()));
    let response = twt_status::http::snapshot_gateway(&recovered_projection)
        .unwrap()
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "a restored revision must not revive the old generation"
    );
    fixture.now.fetch_add(MAX_AGE_SECONDS, Ordering::Relaxed);
    assert_eq!(
        fixture.request(Method::GET, manifest, None, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
    fixture.now.fetch_sub(MAX_AGE_SECONDS, Ordering::Relaxed);
    fixture
        .write(
            Method::POST,
            &format!("/api/v1/pages/{page}/unpublish"),
            WRITER,
            Value::Null,
        )
        .await;
    assert_eq!(
        fixture.request(Method::GET, manifest, None, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn phase_two_database_upgrades_without_losing_data() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let store = Store::open_phase_two_fixture(&data).await.unwrap();
    let key = Key::from_bytes(&[7; 32]);
    let scope = OrgScope { org_id: 1 };
    let monitor = monitors::create(
        &scope,
        &store,
        &key,
        Monitor {
            id: 0,
            org_id: scope.org_id,
            name: "Migration fixture".into(),
            description: None,
            kind: Kind::Push,
            active: true,
            location_id: 1,
            timing: Timing::default(),
            parent: None,
            upside_down: false,
            expiry_notification: false,
            notifications: Vec::new(),
        },
    )
    .await
    .unwrap();
    // Seed the phase-two schema with a beat before opening the current writer.
    store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO heartbeat (uuid, org_id, monitor_id, time, status, msg, important, duration_s, retries)
             VALUES (?1, ?2, ?3, ?4, 0, 'migration canary', 1, 30, 0)",
                rusqlite::params![Uuid::new_v4().to_string(), scope.org_id, monitor.id, clock::now()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    drop(store);
    let reopened = Store::open(&data).await.unwrap();
    assert_eq!(
        monitors::get(&scope, &reopened, &key, monitor.id).await.unwrap().name,
        "Migration fixture"
    );
    reopened
        .read(|conn| {
            let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
            assert_eq!(version, Store::SCHEMA_VERSION);
            assert!(version >= 6);
            let marker: String = conn.query_row(
                "SELECT h.msg FROM heartbeat AS h JOIN incident_important_beat AS b
             ON (h.org_id, h.monitor_id, h.uuid) = (b.org_id, b.monitor_id, b.uuid) WHERE h.org_id = 1",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(marker, "migration canary");
            assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn maintenance_announcements_require_the_scoped_phase_two_occurrence() {
    let fixture = Fixture::new(None).await;
    let (page, _) = fixture.page("example", "Example Status", WRITER, 1).await;
    let (foreign_page, _) = fixture.page("other", "Other Status", OTHER, 2).await;
    let components = fixture
        .write(
            Method::GET,
            &format!("/api/v1/pages/{page}/components"),
            WRITER,
            Value::Null,
        )
        .await;
    let component = components[0]["id"].as_i64().unwrap();
    let start = (clock::now() + clock::DAY).div_euclid(60) * 60;
    let starts = clock::stamp(start);
    let rule = fixture
        .write(
            Method::POST,
            "/api/v1/maintenances",
            WRITER,
            json!({
                "name":"private rule name","monitor_ids":[1],
                "schedule":{"kind":"single","starts":&starts[..16],"duration_minutes":30}
            }),
        )
        .await;
    let rule = rule["id"].as_i64().unwrap();
    let route = format!("/api/v1/maintenances/{rule}/announcements");
    let payload = json!({
        "page_id":page,"occurrence":start.to_string(),"component_ids":[component],
        "name":"Scheduled update","body_markdown":"We will update the service."
    });
    let mut foreign = payload.clone();
    foreign["page_id"] = json!(foreign_page);
    assert_eq!(
        fixture.request(Method::POST, &route, Some(WRITER), foreign).await.0,
        StatusCode::NOT_FOUND
    );
    let announcement = fixture.write(Method::POST, &route, WRITER, payload).await;
    let event = announcement["public_id"].as_str().unwrap();
    let detail = fixture.get_json(&format!("/p/example/incidents/{event}.json")).await;
    assert_eq!(detail["incident"]["name"], "Scheduled update");
    assert_eq!(detail["incident"]["scheduled_for"], starts);
    assert_eq!(detail["incident"]["scheduled_until"], clock::stamp(start + 1800));
    assert!(!detail.to_string().contains("private rule name"));
}
