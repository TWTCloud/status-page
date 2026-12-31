use twt_status::crypto::Key;
use twt_status::engine::{Beat, Sink, Status};
use twt_status::monitor::{repo, HttpSpec, Kind, Monitor, Timing};
use twt_status::probe::TlsInfo;
use twt_status::store::{OrgScope, Store, StoreSink};
use uuid::Uuid;

const DEFAULT: OrgScope = OrgScope { org_id: 1 };
const OTHER: OrgScope = OrgScope { org_id: 2 };
const NOW: i64 = 1_767_268_800;

fn key() -> Key {
    Key::from_bytes(&[7; 32])
}

async fn create_monitor(store: &Store, scope: OrgScope, name: &str, kind: Kind) -> Monitor {
    repo::create(
        &scope,
        store,
        &key(),
        Monitor {
            id: 0,
            org_id: scope.org_id,
            name: name.into(),
            description: None,
            active: true,
            location_id: 1,
            kind,
            timing: Timing::default(),
            parent: None,
            upside_down: false,
            expiry_notification: false,
            notifications: Vec::new(),
        },
    )
    .await
    .unwrap()
}

fn http_kind() -> Kind {
    Kind::Http(HttpSpec::new("https://example.com/".parse().unwrap()))
}

fn certificate(domain: &str, digit: &str) -> TlsInfo {
    TlsInfo {
        subject: format!("CN={domain}"),
        issuer: "CN=Example CA".into(),
        not_after: NOW + 86_400,
        fingerprint_sha256: digit.repeat(64),
    }
}

async fn record_beat(store: &Store, monitor: &Monitor, time: i64, tls: Option<TlsInfo>) {
    StoreSink::new(store.clone())
        .record_with_tls(
            Beat {
                uuid: Uuid::new_v4(),
                org_id: monitor.org_id,
                monitor_id: monitor.id,
                time,
                status: Status::Up,
                msg: "HTTP 200".into(),
                ping_ms: Some(12),
                important: true,
                duration_s: 0,
                retries: 0,
            },
            None,
            tls,
        )
        .await
        .unwrap();
}

async fn record_maintenance(store: &Store, monitor: &Monitor, time: i64) {
    StoreSink::new(store.clone())
        .record(
            Beat {
                uuid: Uuid::new_v4(),
                org_id: monitor.org_id,
                monitor_id: monitor.id,
                time,
                status: Status::Maintenance,
                msg: "Maintenance".into(),
                ping_ms: None,
                important: false,
                duration_s: 0,
                retries: 0,
            },
            None,
        )
        .await
        .unwrap();
}

async fn read_certificate(store: &Store, scope: OrgScope, id: i64) -> Option<(TlsInfo, i64)> {
    store
        .latest_certificate(&scope, id)
        .await
        .unwrap()
        .map(|certificate| (certificate.info, certificate.observed_at))
}

#[tokio::test]
async fn latest_certificate_is_kept_per_monitor() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let monitor = create_monitor(&store, DEFAULT, "Website", http_kind()).await;
    let other = create_monitor(&store, DEFAULT, "Secondary website", http_kind()).await;
    let previous = certificate("example.com", "a");
    let latest = certificate("www.example.com", "b");

    record_beat(&store, &monitor, NOW, Some(previous.clone())).await;
    record_beat(&store, &other, NOW, Some(previous.clone())).await;
    record_beat(&store, &monitor, NOW + 1, Some(latest.clone())).await;

    assert_eq!(
        read_certificate(&store, DEFAULT, monitor.id).await,
        Some((latest, NOW + 1))
    );
    assert_eq!(read_certificate(&store, DEFAULT, other.id).await, Some((previous, NOW)));
    let id = monitor.id;
    let count: i64 = store
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT count(*) FROM monitor_tls WHERE org_id = ?1 AND monitor_id = ?2",
                [DEFAULT.org_id, id],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn certificate_survives_a_beat_without_tls() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let monitor = create_monitor(&store, DEFAULT, "Website", http_kind()).await;
    let tls = certificate("example.com", "c");

    record_beat(&store, &monitor, NOW, Some(tls.clone())).await;
    record_beat(&store, &monitor, NOW + 1, None).await;

    assert_eq!(read_certificate(&store, DEFAULT, monitor.id).await, Some((tls, NOW)));
}

#[tokio::test]
async fn certificate_is_scoped_to_the_organisation() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO organization (id, slug, name, created_at) VALUES (?1, 'other', 'Other', ?2)",
                [OTHER.org_id, NOW],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let monitor = create_monitor(&store, DEFAULT, "Website", http_kind()).await;
    let tls = certificate("example.com", "d");

    record_beat(&store, &monitor, NOW, Some(tls.clone())).await;

    assert_eq!(read_certificate(&store, DEFAULT, monitor.id).await, Some((tls, NOW)));
    assert_eq!(
        read_certificate(&store, OTHER, monitor.id).await,
        read_certificate(&store, OTHER, monitor.id + 1).await
    );
    assert_eq!(read_certificate(&store, OTHER, monitor.id).await, None);
}

#[tokio::test]
async fn certificate_is_deleted_with_its_monitor() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let monitor = create_monitor(&store, DEFAULT, "Website", http_kind()).await;
    record_beat(&store, &monitor, NOW, Some(certificate("example.com", "e"))).await;
    assert!(read_certificate(&store, DEFAULT, monitor.id).await.is_some());

    repo::delete(&DEFAULT, &store, monitor.id).await.unwrap();

    let id = monitor.id;
    let count: i64 = store
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT count(*) FROM monitor_tls WHERE org_id = ?1 AND monitor_id = ?2",
                [DEFAULT.org_id, id],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert_eq!(read_certificate(&store, DEFAULT, monitor.id).await, None);
}

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt;
use twt_status::http::admin::contract::{
    AccessLookup, AdapterFuture, IdentityLookup, Membership, MonitorRuntime, Organisation, Role, SessionIdentity,
    TestProbe, TokenIdentity, TokenScope,
};
use twt_status::http::admin::{self, AdminState, Locale, SESSION_COOKIE};

const API: &str = "/api/v1/monitors";
const WEB: &str = "/app/o/default/monitors";
const COOKIE: &str = "fixture-admin-session";
const OTHER_COOKIE: &str = "fixture-other-session";
const BEARER: &str = "fixture-admin-api";
const ORIGIN: &str = "https://example.org";

struct Adapters {
    role: Mutex<Option<Role>>,
    tests: Mutex<Vec<(OrgScope, i64)>>,
    reconciliations: Mutex<Vec<(OrgScope, Vec<i64>)>>,
    stall: AtomicBool,
}

fn organisation(scope: OrgScope) -> Organisation {
    let (slug, name) = if scope == DEFAULT {
        ("default", "Workshop")
    } else {
        ("other", "Other")
    };
    Organisation {
        scope,
        slug: slug.into(),
        name: name.into(),
    }
}

impl IdentityLookup for Adapters {
    fn session(&self, digest: [u8; 32], _: i64) -> AdapterFuture<'_, Option<SessionIdentity>> {
        Box::pin(async move {
            let account_id = if digest == admin::credential_digest(COOKIE) {
                1
            } else if digest == admin::credential_digest(OTHER_COOKIE) {
                2
            } else {
                return Ok(None);
            };
            Ok(Some(SessionIdentity {
                account_id,
                locale: Locale::Fr,
                time_zone: "Europe/Paris".into(),
                platform_admin: false,
                verified_email: None,
                confirmation: Default::default(),
                reauthenticated_at: None,
            }))
        })
    }

    fn pre_session(&self, _: [u8; 32], _: i64) -> AdapterFuture<'_, bool> {
        Box::pin(async { Ok(false) })
    }
}

impl AccessLookup for Adapters {
    fn membership(&self, account: i64, slug: &str, _: i64) -> AdapterFuture<'_, Option<Membership>> {
        let role = *self.role.lock().unwrap();
        let scoped = match (account, slug) {
            (1, "default") => role.map(|role| (DEFAULT, role)),
            (2, "other") => Some((OTHER, Role::Admin)),
            _ => None,
        };
        Box::pin(async move {
            Ok(scoped.map(|(scope, role)| Membership {
                organisation: organisation(scope),
                permissions: role.permissions(),
            }))
        })
    }

    fn bearer(&self, digest: [u8; 32], _: i64) -> AdapterFuture<'_, Option<TokenIdentity>> {
        let role = *self.role.lock().unwrap();
        Box::pin(async move {
            Ok(role
                .filter(|_| digest == admin::credential_digest(BEARER))
                .map(|role| TokenIdentity {
                    id: 1,
                    organisation: organisation(DEFAULT),
                    scope: TokenScope::Admin,
                    issuer_permissions: Some(role.permissions()),
                }))
        })
    }
}

impl MonitorRuntime for Adapters {
    fn reconcile(&self, scope: OrgScope, ids: Vec<i64>) -> AdapterFuture<'_, ()> {
        self.reconciliations.lock().unwrap().push((scope, ids));
        Box::pin(async { Ok(()) })
    }

    fn test_now(&self, scope: OrgScope, monitor: Monitor) -> AdapterFuture<'_, TestProbe> {
        self.tests.lock().unwrap().push((scope, monitor.id));
        Box::pin(async move {
            if self.stall.load(Ordering::Relaxed) {
                std::future::pending::<()>().await;
            }
            Ok(TestProbe {
                up: true,
                code: "ok",
                ping_ms: Some(12),
            })
        })
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    app: Router,
    adapters: Arc<Adapters>,
    now: Arc<AtomicI64>,
}

impl Fixture {
    async fn new() -> Self {
        Self::at_origin(ORIGIN).await
    }

    async fn at_origin(origin: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO organization (id, slug, name, created_at) VALUES (?1, 'other', 'Other', ?2)",
                    [OTHER.org_id, NOW],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let adapters = Arc::new(Adapters {
            role: Mutex::new(Some(Role::Admin)),
            tests: Mutex::default(),
            reconciliations: Mutex::default(),
            stall: AtomicBool::new(false),
        });
        let now = Arc::new(AtomicI64::new(NOW));
        let clock = now.clone();
        let mut state = AdminState::new(store.clone())
            .with_security(key(), origin.parse().unwrap())
            .with_clock(move || clock.load(Ordering::Relaxed));
        state.identity = adapters.clone();
        state.access = adapters.clone();
        state.monitor_runtime = adapters.clone();
        Self {
            _dir: dir,
            store,
            app: admin::router(state),
            adapters,
            now,
        }
    }

    async fn json(&self, method: Method, path: &str, command: Value) -> Response {
        self.json_with_key(method, path, command, None).await
    }

    async fn json_with_key(&self, method: Method, path: &str, command: Value, key: Option<&str>) -> Response {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {BEARER}"))
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(key) = key {
            builder = builder.header("idempotency-key", key);
        }
        let body = if command.is_null() {
            Body::empty()
        } else {
            Body::from(command.to_string())
        };
        self.app.clone().oneshot(builder.body(body).unwrap()).await.unwrap()
    }

    async fn page(&self, path: &str) -> Response {
        self.browser_request(path, COOKIE, None).await
    }

    async fn browser_request(&self, path: &str, cookie: &str, form: Option<&[(&str, &str)]>) -> Response {
        let mut builder = Request::builder()
            .uri(path)
            .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"));
        let body = if let Some(form) = form {
            let token = admin::csrf_token(cookie);
            let mut fields = form.to_vec();
            fields.push(("csrf_token", token.expose()));
            builder = builder
                .method(Method::POST)
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
            Body::from(serde_urlencoded::to_string(fields).unwrap())
        } else {
            Body::empty()
        };
        self.app.clone().oneshot(builder.body(body).unwrap()).await.unwrap()
    }
}

async fn body_text(response: Response) -> String {
    let data = to_bytes(response.into_body(), 2_000_000).await.unwrap();
    String::from_utf8(data.to_vec()).unwrap()
}

async fn response_json(response: Response) -> Value {
    serde_json::from_str(&body_text(response).await).unwrap()
}

#[tokio::test]
async fn read_views_show_the_collectors_without_changing_the_list_api() {
    let fixture = Fixture::new().await;
    let local = create_monitor(&fixture.store, DEFAULT, "Local monitor", http_kind()).await;
    let remote = create_monitor(&fixture.store, DEFAULT, "Remote monitor", http_kind()).await;
    let remote_id = remote.id;
    fixture
        .store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO location (id, org_id, name, kind) VALUES (10, 1, 'Example collector', 'agent')",
                [],
            )?;
            tx.execute("UPDATE monitor SET location_id = 10 WHERE id = ?1", [remote_id])?;
            Ok(())
        })
        .await
        .unwrap();

    let list = fixture.page(WEB).await;
    assert_eq!(list.status(), StatusCode::OK);
    let html = body_text(list).await;
    let list = html
        .split_once("<ul class=\"monitor-list\">")
        .unwrap()
        .1
        .split_once("</ul>")
        .unwrap()
        .0;
    for (id, name) in [(local.id, "Collecteur local"), (remote.id, "Example collector")] {
        let marker = format!("data-monitor-collector>{name}</span>");
        assert!(list.contains(&marker));
        let detail = fixture.page(&format!("{WEB}/{id}")).await;
        assert_eq!(detail.status(), StatusCode::OK);
        assert!(body_text(detail).await.contains(&marker));
    }
    let api = response_json(fixture.json(Method::GET, API, Value::Null).await).await;
    assert!(!api["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item.get("remote_collector").is_some()));
}

#[tokio::test]
async fn an_empty_organisation_is_told_how_to_start() {
    let fixture = Fixture::new().await;
    let create = format!("href=\"{WEB}/new\">Créer le premier moniteur");
    let empty = "Aucun moniteur ne correspond aux filtres.";

    let first = body_text(fixture.page(WEB).await).await;
    assert!(first.contains(&create) && !first.contains(empty) && !first.contains("data-monitor-filters"));
    let filtered = body_text(fixture.page(&format!("{WEB}?search=absent")).await).await;
    assert!(filtered.contains(empty) && !filtered.contains(&create));

    *fixture.adapters.role.lock().unwrap() = Some(Role::Viewer);
    let reader = body_text(fixture.page(WEB).await).await;
    assert!(reader.contains("Aucun moniteur pour le moment.") && !reader.contains(&create));
}

#[tokio::test]
async fn all_eight_kinds_use_phase_one_validation() {
    let fixture = Fixture::new().await;
    for kind in [
        json!({"type": "http", "spec": {"url": "https://example.com"}}),
        json!({"type": "keyword", "spec": {"http": {"url": "https://example.com"}, "check": {"keyword": "OK"}}}),
        json!({"type": "json-query", "spec": {"http": {"url": "https://example.com"}, "check": {"path": "$.ok", "operator": "==", "expected": true}}}),
        json!({"type": "dns", "spec": {"host": "example.com", "record_type": "A", "servers": "192.0.2.53"}}),
        json!({"type": "port", "spec": {"host": "example.com", "port": 443}}),
        json!({"type": "ping", "spec": {"host": "example.net", "packet_count": 3}}),
        json!({"type": "push"}),
        json!({"type": "group"}),
    ] {
        let name = kind["type"].as_str().unwrap();
        let response = fixture
            .json(Method::POST, API, json!({"name": name, "kind": kind, "interval": 19}))
            .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY, "{name}");
        assert_eq!(response_json(response).await["errors"][0]["field"], "interval");

        let response = fixture
            .json(Method::POST, API, json!({"name": name, "kind": kind}))
            .await;
        assert_eq!(response.status(), StatusCode::CREATED, "{name}");
        assert_eq!(response_json(response).await["kind"]["type"], name);
    }
    for (kind, field) in [
        (json!({"type": "http", "spec": {"url": "ftp://example.com"}}), "url"),
        (
            json!({"type": "keyword", "spec": {"http": {"url": "https://example.com"}, "check": {"keyword": ""}}}),
            "keyword",
        ),
        (
            json!({"type": "json-query", "spec": {"http": {"url": "https://example.com"}, "check": {"path": "$[", "operator": "==", "expected": true}}}),
            "json_path",
        ),
        (
            json!({"type": "dns", "spec": {"host": "example.com", "record_type": "A", "servers": "192.0.2.53", "port": 0}}),
            "port",
        ),
        (
            json!({"type": "port", "spec": {"host": "example.com", "port": 0}}),
            "port",
        ),
        (
            json!({"type": "ping", "spec": {"host": "example.com", "packet_count": 0}}),
            "packet_count",
        ),
    ] {
        let response = fixture
            .json(Method::POST, API, json!({"name": "Invalid", "kind": kind}))
            .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(response_json(response).await["errors"][0]["field"], field);
    }
    assert_eq!(fixture.adapters.reconciliations.lock().unwrap().len(), 8);
}

#[tokio::test]
async fn domain_monitor_has_scoped_settings_and_no_immediate_probe() {
    let fixture = Fixture::new().await;
    let created = fixture
        .json(
            Method::POST,
            API,
            json!({
                "name": "Registration",
                "interval": 20,
                "kind": {"type": "domain", "spec": {"host": "www.Example.COM.", "manual_expiry": "2032-02-29"}}
            }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let saved = response_json(created).await;
    assert_eq!(saved["kind"]["spec"]["host"], "example.com");
    assert_eq!(saved["interval"], 86_400);
    assert_eq!(saved["retry_interval"], 86_400);
    let id = saved["id"].as_i64().unwrap();
    let path = format!("{API}/{id}");
    let details = response_json(fixture.json(Method::GET, &path, Value::Null).await).await;
    assert_eq!(details["kind"]["spec"]["manual_expiry"], "2032-02-29");
    assert_eq!(details["status"], "unknown");
    assert_eq!(details.get("domain"), Some(&Value::Null));
    let listed = response_json(
        fixture
            .json(Method::GET, &format!("{API}?kind=domain"), Value::Null)
            .await,
    )
    .await;
    assert_eq!(listed["items"][0]["id"], id);

    let probe = fixture.json(Method::POST, &format!("{path}/test"), Value::Null).await;
    assert_eq!(probe.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(fixture.adapters.tests.lock().unwrap().is_empty());
    let group = fixture
        .json(
            Method::POST,
            API,
            json!({"name": "Group", "kind": {"type": "group"}, "children": [id]}),
        )
        .await;
    assert_eq!(group.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let outside = create_monitor(
        &fixture.store,
        OTHER,
        "Other registration",
        Kind::Domain(twt_status::monitor::DomainSpec {
            host: "example.org".into(),
            manual_expiry: None,
            confirm_registered_domain: false,
        }),
    )
    .await;
    let outside = format!("{API}/{}", outside.id);
    for (method, body) in [
        (Method::GET, Value::Null),
        (Method::PUT, json!({"name": "Updated", "kind": saved["kind"]})),
        (Method::DELETE, Value::Null),
    ] {
        assert_eq!(
            fixture.json(method, &outside, body).await.status(),
            StatusCode::NOT_FOUND
        );
    }

    *fixture.adapters.role.lock().unwrap() = Some(Role::Viewer);
    assert_eq!(
        fixture
            .json(Method::PUT, &path, json!({"name": "Updated", "kind": saved["kind"]}))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn domain_monitor_validates_dates_and_confirmation() {
    let fixture = Fixture::new().await;
    for (spec, field, code) in [
        (
            json!({"host": "example.com", "manual_expiry": "2031-02-29"}),
            "manual_expiry",
            "invalid",
        ),
        (
            json!({"host": "example.com", "manual_expiry": "2032-02-29T00:00:00Z"}),
            "manual_expiry",
            "invalid",
        ),
        (json!({"host": "https://example.com"}), "host", "invalid"),
        (json!({"host": "example.co.uk"}), "host", "confirm_registered_domain"),
    ] {
        let response = fixture
            .json(
                Method::POST,
                API,
                json!({"name": "Registration", "kind": {"type": "domain", "spec": spec}}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY, "{field}");
        let body = response_json(response).await;
        assert_eq!(body["errors"][0]["field"], field);
        assert_eq!(body["errors"][0]["code"], code);
    }
    let response = fixture
        .json(
            Method::POST,
            API,
            json!({"name": "Registration", "kind": {"type": "domain", "spec": {
                "host": "example.co.uk",
                "confirm_registered_domain": true
            }}}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let saved = response_json(response).await;
    assert_eq!(saved["kind"]["spec"]["host"], "example.co.uk");
    assert_eq!(saved["kind"]["spec"]["confirm_registered_domain"], true);
}

#[tokio::test]
async fn batch_rejects_foreign_ids_atomically() {
    let fixture = Fixture::new().await;
    let own = create_monitor(&fixture.store, DEFAULT, "Website", http_kind()).await;
    let foreign = create_monitor(&fixture.store, OTHER, "Other website", http_kind()).await;
    let path = format!("{API}/bulk/pause");
    let response = fixture
        .json(Method::POST, &path, json!({"ids": [own.id, foreign.id]}))
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let response_missing = fixture
        .json(Method::POST, &path, json!({"ids": [own.id, foreign.id + 1]}))
        .await;
    assert_eq!(response_missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_text(response).await, body_text(response_missing).await);
    assert!(
        repo::get(&DEFAULT, &fixture.store, &key(), own.id)
            .await
            .unwrap()
            .active
    );
    assert!(
        repo::get(&OTHER, &fixture.store, &key(), foreign.id)
            .await
            .unwrap()
            .active
    );
    assert!(fixture.adapters.reconciliations.lock().unwrap().is_empty());

    *fixture.adapters.role.lock().unwrap() = Some(Role::Editor);
    let outcome = fixture
        .json(Method::POST, &path, json!({"ids": [own.id, own.id]}))
        .await;
    assert_eq!(outcome.status(), StatusCode::OK);
    assert_eq!(response_json(outcome).await["completed"], 1);
    assert!(
        !repo::get(&DEFAULT, &fixture.store, &key(), own.id)
            .await
            .unwrap()
            .active
    );
}

#[tokio::test]
async fn clone_never_copies_credentials() {
    let fixture = Fixture::new().await;
    let created = fixture
        .json(
            Method::POST,
            API,
            json!({
                "name": "Website", "tags": ["web"],
                "kind": {"type": "http", "spec": {
                    "url": "https://example.com/health?fixture-query",
                    "method": "POST",
                    "headers": {"authorization": "fixture-header"}, "body": "fixture-body",
                    "basic_auth": {"username": "fixture-user", "password": "fixture-pass"}
                }}
            }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let initial = body_text(created).await;
    for sentinel in [
        "fixture-query",
        "fixture-header",
        "fixture-body",
        "fixture-user",
        "fixture-pass",
    ] {
        assert!(!initial.contains(sentinel));
    }
    let initial: Value = serde_json::from_str(&initial).unwrap();
    assert_eq!(
        initial["kind"]["spec"]["headers"]["authorization"],
        json!({"set": true})
    );
    let original = initial["id"].as_i64().unwrap();
    let form = fixture.page(&format!("{WEB}/{original}/edit")).await;
    assert_eq!(form.status(), StatusCode::OK);
    let form = body_text(form).await;
    for sentinel in [
        "fixture-query",
        "fixture-header",
        "fixture-body",
        "fixture-user",
        "fixture-pass",
    ] {
        assert!(!form.contains(sentinel));
    }
    let cloned = fixture
        .json(
            Method::POST,
            &format!("{API}/{original}/clone"),
            json!({"name": "Copy"}),
        )
        .await;
    assert_eq!(cloned.status(), StatusCode::CREATED);
    let cloned = response_json(cloned).await;
    assert_eq!(cloned["tags"], json!(["web"]));
    let copied = repo::get(&DEFAULT, &fixture.store, &key(), cloned["id"].as_i64().unwrap())
        .await
        .unwrap();
    assert!(!copied.active);
    let Kind::Http(spec) = copied.kind else {
        panic!("HTTP copy")
    };
    assert_eq!(spec.method, "POST");
    assert_eq!(spec.url.as_str(), "https://example.com/health");
    assert!(spec.headers.is_empty() && spec.body.is_none() && spec.query.is_none() && spec.basic_auth.is_none());
}

#[tokio::test]
async fn saved_credentials_stay_on_the_route_they_were_entered_for() {
    let fixture = Fixture::new().await;
    let monitor = |index: usize, (url, proxy, ignore_tls): (&str, &Value, bool), saved: bool| {
        let secret = |text: &str| if saved { json!({"set": true}) } else { json!(text) };
        json!({"name": format!("Website {index}"), "kind": {"type": "http", "spec": {
            "url": url, "method": "POST", "body": secret("fixture-body"),
            "headers": {"authorization": secret("fixture-header")},
            "basic_auth": {"username": secret("fixture-user"), "password": secret("fixture-pass")},
            "proxy": proxy, "ignore_tls": ignore_tls,
        }}})
    };
    let proxy = |host: &str, port: u16| json!({"scheme": "http", "host": host, "port": port});
    let direct = Value::Null;
    let proxied = proxy("proxy.example.com", 3128);
    let (other_proxy, other_port) = (proxy("proxy.example.net", 3128), proxy("proxy.example.com", 3129));
    let mut other_scheme = proxied.clone();
    other_scheme["scheme"] = json!("https");
    let site = "https://example.com/health";
    // The same route, or a stricter one.
    let kept = [
        ((site, &direct, false), ("https://example.com/other", &direct, false)),
        ((site, &proxied, false), (site, &proxied, false)),
        ((site, &direct, true), (site, &direct, true)),
        ((site, &direct, true), (site, &direct, false)),
    ];
    // Another destination.
    let refused = [
        ((site, &direct, false), ("https://example.net/health", &direct, false)),
        ((site, &direct, false), ("http://example.com/health", &direct, false)),
        ((site, &direct, false), (site, &proxied, false)),
        ((site, &proxied, false), (site, &other_proxy, false)),
        ((site, &proxied, false), (site, &other_port, false)),
        ((site, &proxied, false), (site, &other_scheme, false)),
        ((site, &proxied, false), (site, &direct, false)),
        ((site, &direct, false), (site, &direct, true)),
    ];
    let kept = kept.map(|(from, to)| (from, to, StatusCode::OK));
    let refused = refused.map(|(from, to)| (from, to, StatusCode::UNPROCESSABLE_ENTITY));
    for (index, (from, to, status)) in kept.into_iter().chain(refused).enumerate() {
        let created = fixture.json(Method::POST, API, monitor(index, from, false)).await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let id = response_json(created).await["id"].as_i64().unwrap();
        let path = format!("{API}/{id}");
        let saved = fixture.json(Method::PUT, &path, monitor(index, to, true)).await;
        assert_eq!(saved.status(), status, "{from:?} -> {to:?}");
        let entered = fixture.json(Method::PUT, &path, monitor(index, to, false)).await;
        assert_eq!(entered.status(), StatusCode::OK, "{from:?} -> {to:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn test_now_obeys_timeout_without_persisting() {
    let fixture = Fixture::new().await;
    let monitor = create_monitor(&fixture.store, DEFAULT, "Website", http_kind()).await;
    let mut monitor = monitor;
    monitor.timing.timeout = 1;
    let monitor = repo::update(&DEFAULT, &fixture.store, &key(), monitor).await.unwrap();
    fixture.adapters.stall.store(true, Ordering::Relaxed);
    let start = tokio::time::Instant::now();
    let response = fixture
        .json(Method::POST, &format!("{API}/{}/test", monitor.id), Value::Null)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response_json(response).await,
        json!({"up": false, "code": "timeout", "ping_ms": null})
    );
    assert_eq!(tokio::time::Instant::now() - start, Duration::from_secs(1));
    assert_eq!(*fixture.adapters.tests.lock().unwrap(), [(DEFAULT, monitor.id)]);
    for table in ["heartbeat", "notification_outbox"] {
        let count = fixture
            .store
            .read(move |conn| {
                Ok(
                    conn.query_row(&format!("SELECT count(*) FROM {table} WHERE org_id = 1"), [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                )
            })
            .await
            .unwrap();
        assert_eq!(count, 0);
    }
}

#[tokio::test]
async fn test_now_enforces_monitor_and_organisation_limits() {
    let fixture = Fixture::new().await;
    let mut ids = Vec::new();
    for index in 0..11 {
        let monitor = create_monitor(&fixture.store, DEFAULT, &format!("Website {index}"), http_kind()).await;
        ids.push(monitor.id);
    }
    let api_test = format!("{API}/{}/test", ids[0]);
    let browser_test = format!("{WEB}/{}/test", ids[0]);
    let (first, simultaneous) = tokio::join!(
        fixture.json(Method::POST, &api_test, Value::Null),
        fixture.browser_request(&browser_test, COOKIE, Some(&[]))
    );
    let statuses = [first.status(), simultaneous.status()];
    assert!(statuses.contains(&StatusCode::TOO_MANY_REQUESTS));
    assert!(statuses.contains(&StatusCode::OK));

    fixture.now.store(NOW + 29, Ordering::Relaxed);
    for id in &ids[1..10] {
        assert_eq!(
            fixture
                .json(Method::POST, &format!("{API}/{id}/test"), Value::Null)
                .await
                .status(),
            StatusCode::OK
        );
    }
    fixture.now.store(NOW + 30, Ordering::Relaxed);
    assert_eq!(
        fixture
            .json(Method::POST, &format!("{API}/{}/test", ids[10]), Value::Null)
            .await
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(fixture.adapters.tests.lock().unwrap().len(), 10);
    let other = create_monitor(&fixture.store, OTHER, "Other website", http_kind()).await;
    assert_eq!(
        fixture
            .browser_request(
                &format!("/app/o/other/monitors/{}/test", other.id),
                OTHER_COOKIE,
                Some(&[])
            )
            .await
            .status(),
        StatusCode::OK
    );
    fixture.now.store(NOW + 60, Ordering::Relaxed);
    assert_eq!(
        fixture
            .json(Method::POST, &format!("{API}/{}/test", ids[0]), Value::Null)
            .await
            .status(),
        StatusCode::OK
    );
    let push = create_monitor(&fixture.store, DEFAULT, "Push", Kind::Push).await;
    let group = create_monitor(&fixture.store, DEFAULT, "Group", Kind::Group).await;
    for id in [push.id, group.id] {
        assert_eq!(
            fixture
                .json(Method::POST, &format!("{API}/{id}/test"), Value::Null)
                .await
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    assert_eq!(fixture.adapters.tests.lock().unwrap().len(), 12);
}

#[tokio::test]
async fn detail_uses_phase_one_uptime() {
    let fixture = Fixture::new().await;
    let monitor = create_monitor(&fixture.store, DEFAULT, "Website", http_kind()).await;
    let id = monitor.id;
    fixture
        .store
        .write(move |tx| {
            tx.execute("UPDATE monitor SET created_at = ?1 WHERE id = ?2", [NOW - 600, id])?;
            Ok(())
        })
        .await
        .unwrap();
    for (index, (status, latency)) in [
        (Status::Up, Some(40)),
        (Status::Pending, None),
        (Status::Down, None),
        (Status::Maintenance, None),
    ]
    .into_iter()
    .enumerate()
    {
        StoreSink::new(fixture.store.clone())
            .record_with_tls(
                Beat {
                    uuid: Uuid::new_v4(),
                    org_id: DEFAULT.org_id,
                    monitor_id: monitor.id,
                    time: NOW - 120 + index as i64,
                    status,
                    msg: "fixture-beat-message".into(),
                    ping_ms: latency,
                    important: true,
                    duration_s: 0,
                    retries: 0,
                },
                None,
                (index == 0).then(|| certificate("example.com", "a")),
            )
            .await
            .unwrap();
    }
    let response = fixture
        .json(
            Method::GET,
            &format!("{API}/{}/stats?period=24h", monitor.id),
            Value::Null,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let stats = response_json(response).await;
    for period in ["24h", "30d", "1y"] {
        assert_eq!(stats["uptime"][period], 1.0 / 3.0);
    }
    let buckets = stats["buckets"].as_array().unwrap();
    let observed = buckets.iter().find(|row| row["timestamp"] == NOW - 120).unwrap();
    assert_eq!(observed["uptime"], 1.0 / 3.0);
    assert_eq!(observed["ping_avg"], 40.0);
    assert_eq!(observed["maintenance"], 1);
    let gap = buckets.iter().find(|row| row["timestamp"] == NOW - 60).unwrap();
    assert!(gap["uptime"].is_null() && gap["ping_avg"].is_null());
    let response = fixture.page(&format!("{WEB}/{}", monitor.id)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let page = body_text(response).await;
    assert!(page.contains("33,33"));
    assert!(page.contains("CN=example.com"));
    assert!(!page.contains("fixture-beat-message"));
}

#[tokio::test]
async fn failure_causes_are_coded_for_those_who_manage_monitors() {
    let fixture = Fixture::new().await;
    let website = create_monitor(&fixture.store, DEFAULT, "Website", http_kind()).await;
    let backup = create_monitor(&fixture.store, DEFAULT, "Backup", Kind::Push).await;
    for (monitor, offset, status, msg) in [
        (&website, 0, Status::Down, "HTTP 503"),
        (&website, 1, Status::Pending, "timeout"),
        (&website, 2, Status::Up, "HTTP 200"),
        (&website, 3, Status::Down, "fixture-beat-message"),
        (&backup, 0, Status::Down, "timeout"),
    ] {
        StoreSink::new(fixture.store.clone())
            .record(
                Beat {
                    uuid: Uuid::new_v4(),
                    org_id: DEFAULT.org_id,
                    monitor_id: monitor.id,
                    time: NOW + offset,
                    status,
                    msg: msg.into(),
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
    let known = json!([
        {"code": "other", "text": "fixture-beat-message"},
        null,
        {"code": "timeout"},
        {"code": "http_status", "status": 503}
    ]);
    let written_by_script = json!([{"code": "other", "text": "timeout"}]);
    let hidden = [json!([null, null, null, null]), json!([null])];
    for (role, website_causes, backup_causes) in [
        (Role::Admin, &known, &written_by_script),
        (Role::Viewer, &hidden[0], &hidden[1]),
    ] {
        *fixture.adapters.role.lock().unwrap() = Some(role);
        for (monitor, expected) in [(&website, website_causes), (&backup, backup_causes)] {
            let path = format!("{API}/{}", monitor.id);
            let detail = response_json(fixture.json(Method::GET, &path, Value::Null).await).await;
            let path = format!("{path}/heartbeats");
            let page = response_json(fixture.json(Method::GET, &path, Value::Null).await).await;
            for list in [&detail["important_events"], &page["items"]] {
                let beats = list.as_array().unwrap();
                let causes: Value = beats.iter().map(|beat| beat["cause"].clone()).collect();
                assert_eq!(&causes, expected);
            }
        }
    }
}

#[tokio::test]
async fn detail_displays_only_periods_the_monitor_has_existed_for() {
    let fixture = Fixture::new().await;
    for (name, age) in [("Young probe", 600), ("Older probe", 8 * 86_400)] {
        fixture.now.store(NOW - age, Ordering::Relaxed);
        let response = fixture
            .json(
                Method::POST,
                API,
                json!({
                    "name": name, "kind": {"type": "http", "spec": {"url": "https://example.com"}},
                }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let id = response_json(response).await["id"].as_i64().unwrap();
        let monitor = repo::get(&DEFAULT, &fixture.store, &key(), id).await.unwrap();
        record_beat(&fixture.store, &monitor, NOW - 120, None).await;
        fixture.now.store(NOW, Ordering::Relaxed);

        let stats_path = format!("{API}/{id}/stats?period=1y");
        let raw = fixture.json(Method::GET, &stats_path, Value::Null).await;
        assert_eq!(raw.status(), StatusCode::OK);
        let raw = response_json(raw).await;
        assert_eq!(raw["period"], "1y");
        assert!(raw.get("available_periods").is_none());
        assert!(raw.get("short_history").is_none());
        let chart = fixture
            .json(Method::GET, &format!("{stats_path}&chart=true"), Value::Null)
            .await;
        assert_eq!(chart.status(), StatusCode::OK);
        let chart = response_json(chart).await;
        assert_eq!(chart["period"], "24h");

        let page = body_text(fixture.page(&format!("{WEB}/{id}?period=1y")).await).await;
        let (_, tables) = page.split_once("Résumé des mesures par période").unwrap();
        let (summary, _) = tables.split_once("</table>").unwrap();
        assert!(!page.contains(">30 j<") && !page.contains(">1 an<"));
        if age == 600 {
            assert_eq!(chart["available_periods"], json!([]));
            assert_eq!(chart["short_history"], json!({"since_creation": true, "checks": 1}));
            assert_eq!(chart["buckets"].as_array().unwrap().len(), 11);
            assert_eq!(summary.matches("scope=\"row\"").count(), 1);
            assert!(summary.contains(">Depuis la création</th><td>1</td>"));
            assert!(!page.contains(">24 h<") && !page.contains(">7 j<"));
        } else {
            assert_eq!(chart["available_periods"], json!(["24h", "7d"]));
            assert!(chart["short_history"].is_null());
            let week = fixture
                .json(
                    Method::GET,
                    &format!("{API}/{id}/stats?period=7d&chart=true"),
                    Value::Null,
                )
                .await;
            assert_eq!(week.status(), StatusCode::OK);
            assert_eq!(response_json(week).await["period"], "7d");
            assert_eq!(summary.matches("scope=\"row\"").count(), 2);
            assert!(summary.contains(">24 h</th>") && summary.contains(">7 j</th>"));
            assert!(!summary.contains("Depuis la création"));
        }
    }
}

#[tokio::test]
async fn detail_counts_retained_checks_when_the_creation_date_is_unknown() {
    let fixture = Fixture::new().await;
    let monitor = create_monitor(&fixture.store, DEFAULT, "Website", http_kind()).await;
    let id = monitor.id;
    record_beat(&fixture.store, &monitor, NOW - 120, None).await;
    record_maintenance(&fixture.store, &monitor, NOW - 8 * 86_400).await;
    record_maintenance(&fixture.store, &monitor, NOW - 60).await;
    fixture
        .store
        .write(move |tx| {
            tx.execute("UPDATE monitor SET created_at = NULL WHERE id = ?1", [id])?;
            tx.execute(
                "DELETE FROM heartbeat WHERE monitor_id = ?1 AND status <> ?2",
                rusqlite::params![id, Status::Maintenance as u8],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let page = body_text(fixture.page(&format!("{WEB}/{id}")).await).await;
    assert!(page.contains(">Mesures disponibles</th><td>1</td>"));
    assert!(!page.contains("Depuis la création"));
    let path = format!("{API}/{id}/stats?chart=true");
    let chart = fixture.json(Method::GET, &path, Value::Null).await;
    assert_eq!(chart.status(), StatusCode::OK);
    let chart = response_json(chart).await;
    assert_eq!(chart["available_periods"], json!([]));
    assert_eq!(chart["short_history"], json!({"since_creation": false, "checks": 1}));

    record_beat(&fixture.store, &monitor, NOW - 8 * 86_400, None).await;
    let chart = fixture.json(Method::GET, &path, Value::Null).await;
    assert_eq!(chart.status(), StatusCode::OK);
    let chart = response_json(chart).await;
    assert_eq!(chart["available_periods"], json!(["24h", "7d"]));
    assert!(chart["short_history"].is_null());
}

#[tokio::test]
async fn detail_paginates_only_intervals_with_measurements() {
    let fixture = Fixture::new().await;
    let monitor = create_monitor(&fixture.store, DEFAULT, "Website", http_kind()).await;
    let id = monitor.id;
    fixture
        .store
        .write(move |tx| {
            tx.execute(
                "UPDATE monitor SET created_at = ?1 WHERE id = ?2",
                [NOW - 2 * 86_400, id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let path = format!("{WEB}/{id}?period=24h&table=true");
    let empty = body_text(fixture.page(&path).await).await;
    assert!(empty.contains("open id=\"series-table\""));
    assert!(empty.contains("Aucune mesure enregistrée pour cette période."));

    record_maintenance(&fixture.store, &monitor, NOW - 60).await;
    let maintenance = body_text(fixture.page(&path).await).await;
    assert!(maintenance.contains("Aucune mesure enregistrée pour cette période."));

    for interval in 0..52 {
        record_beat(&fixture.store, &monitor, NOW - 120 * interval, None).await;
    }
    let times = |page: &str| {
        let (_, table) = page.split_once("<caption>Mesures par intervalle").unwrap();
        let (rows, _) = table.split_once("</table>").unwrap();
        rows.split("datetime=\"")
            .skip(1)
            .map(|row| row.split_once('"').unwrap().0.to_owned())
            .collect::<Vec<_>>()
    };
    let expected: Vec<_> = (0..52)
        .map(|interval| twt_status::clock::stamp(NOW - 120 * interval).replace('Z', "+00:00"))
        .collect();
    let first = body_text(fixture.page(&path).await).await;
    assert_eq!(times(&first), expected[..50]);
    let before = format!("&before={}", NOW - 120 * 49);
    assert!(first
        .replace("&#38;", "&")
        .contains(&format!("{path}{before}#series-table")));

    let second = body_text(fixture.page(&format!("{path}{before}")).await).await;
    assert_eq!(times(&second), expected[50..]);
    let after = format!("&after={}", NOW - 120 * 50);
    assert!(second
        .replace("&#38;", "&")
        .contains(&format!("{path}{after}#series-table")));
    let previous = body_text(fixture.page(&format!("{path}{after}")).await).await;
    assert_eq!(times(&previous), expected[..50]);
}

#[tokio::test]
async fn stream_stops_after_membership_is_revoked() {
    let fixture = Fixture::new().await;
    let monitor = create_monitor(&fixture.store, DEFAULT, "Website", http_kind()).await;
    create_monitor(&fixture.store, OTHER, "Private fixture website", http_kind()).await;

    let dashboard = body_text(fixture.page(WEB).await).await;
    let subscription = dashboard
        .split_once(r#"data-events=""#)
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    let foreign = subscription.replace("/o/default/", "/o/other/");
    assert_eq!(
        fixture.browser_request(&foreign, OTHER_COOKIE, None).await.status(),
        StatusCode::NOT_FOUND
    );
    let listing_stream = fixture.page(subscription).await;
    let mut listing_stream = listing_stream.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(4), listing_stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(std::str::from_utf8(&first).unwrap().starts_with(":"));
    drop(listing_stream);
    let response = fixture
        .app
        .clone()
        .oneshot(
            Request::get(format!("{API}/events"))
                .header(header::COOKIE, format!("{SESSION_COOKIE}={COOKIE}"))
                .header("x-organisation", "default")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "text/event-stream");
    let mut stream = response.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(4), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let first = std::str::from_utf8(&first).unwrap();
    assert!(first.contains("Website"));
    assert!(!first.contains("Private fixture website"));

    record_beat(&fixture.store, &monitor, NOW, None).await;
    *fixture.adapters.role.lock().unwrap() = None;

    assert!(tokio::time::timeout(Duration::from_secs(4), stream.next())
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn open_streams_are_limited_and_closing_one_makes_room() {
    let fixture = Fixture::new().await;
    let path = format!("{WEB}/events");
    let mut open = Vec::new();
    for _ in 0..10 {
        let response = fixture.page(&path).await;
        assert_eq!(response.status(), StatusCode::OK);
        open.push(response);
    }
    assert_eq!(fixture.page(&path).await.status(), StatusCode::TOO_MANY_REQUESTS);
    open.pop();
    assert_eq!(fixture.page(&path).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn monitor_forms_default_to_secure_urls_and_keep_explicit_schemes() {
    let fixture = Fixture::new().await;
    let path = format!("{WEB}/new");
    for (kind, field, secure, explicit) in [
        ("http", "url", "https", "http"),
        ("keyword", "url", "https", "http"),
        ("json-query", "url", "https", "http"),
        ("websocket-upgrade", "websocket_url", "wss", "ws"),
    ] {
        let default_name = format!("{kind} default");
        let explicit_name = format!("{kind} explicit");
        let mut fields = [
            ("kind", kind),
            ("name", ""),
            ("keyword", "Available"),
            ("json_path", "$.status"),
            ("expected", "true"),
            (field, ""),
        ];
        let explicit_url = format!("{explicit}://example.com");

        for (name, entered, expected) in [
            (default_name.as_str(), "example.com", format!("{secure}://example.com/")),
            (
                explicit_name.as_str(),
                explicit_url.as_str(),
                format!("{explicit_url}/"),
            ),
        ] {
            fields[1].1 = name;
            fields[5].1 = entered;
            let saved = fixture.browser_request(&path, COOKIE, Some(&fields)).await;
            assert_eq!(saved.status(), StatusCode::SEE_OTHER, "{kind}, {entered}");
            let detail_path = saved.headers()[header::LOCATION].to_str().unwrap();
            let detail = fixture.page(detail_path).await;
            assert_eq!(detail.status(), StatusCode::OK);
            assert!(body_text(detail).await.contains(&expected), "{kind}, {expected}");
            let edit = fixture.page(&format!("{detail_path}/edit")).await;
            assert_eq!(edit.status(), StatusCode::OK);
            let edit = body_text(edit).await;
            let (_, input) = edit.split_once(&format!("name=\"{field}\"")).unwrap();
            let (attributes, _) = input.split_once('>').unwrap();
            assert!(attributes.contains("type=\"text\" inputmode=\"url\""));
            assert!(
                attributes.contains(&format!("value=\"{expected}\"")),
                "{kind}, {expected}"
            );
        }

        let credentials = format!("{secure}://fixture-user:fixture-password@example.com");
        for invalid in [
            "not an address",
            "ftp://example.com",
            "javascript:123",
            "/example.com",
            "\\example.com",
            "example.com#fixture-fragment",
            credentials.as_str(),
        ] {
            fields[5].1 = invalid;
            let refused = fixture.browser_request(&path, COOKIE, Some(&fields)).await;
            assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY, "{kind}, {invalid}");
            let page = body_text(refused).await;
            assert!(page.contains(&format!("id=\"{field}-error\"")));
            assert!(!page.contains("fixture-password") && !page.contains("fixture-fragment"));
        }

        // Return the address selected by the server even when another field fails validation.
        fields[1].1 = "";
        fields[5].1 = "example.com:8443/health?fixture-query";
        let refused = fixture.browser_request(&path, COOKIE, Some(&fields)).await;
        assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY, "{kind}");
        let page = body_text(refused).await;
        assert!(page.contains(&format!("value=\"{secure}://example.com:8443/health\"")));
        assert!(!page.contains("fixture-query"));
    }
}

#[tokio::test]
async fn monitor_forms_work_with_and_without_javascript() {
    let fixture = Fixture::new().await;
    let path = format!("{WEB}/new");
    let response = fixture.page(&path).await;
    assert_eq!(response.status(), StatusCode::OK);
    let page = body_text(response).await;
    assert!(page.contains("id=\"monitor-kind\""));
    assert!(page.contains("value=\"choose_type\""));
    assert!(page.contains("/assets/admin/monitors.js"));

    let response = fixture
        .browser_request(
            &path,
            COOKIE,
            Some(&[("name", "Résolution"), ("kind", "dns"), ("intent", "choose_type")]),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let page = body_text(response).await;
    assert!(page.contains("value=\"Résolution\"") && page.contains("id=\"dns-host\""));
    assert!(page.contains("autofocus") && page.contains("name=\"csrf_token\""));

    let invalid = fixture
        .browser_request(
            &path,
            COOKIE,
            Some(&[
                ("name", "Résolution"),
                ("kind", "dns"),
                ("host", "example.com"),
                ("servers", "192.0.2.53"),
                ("record_type", "A"),
                ("port", "0"),
            ]),
        )
        .await;
    assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let page = body_text(invalid).await;
    assert!(page.contains("aria-invalid=\"true\""));
    assert!(page.contains("Vérifiez les champs signalés"));
    // The shared red error style keys on these hooks.
    assert!(page.contains("<div class=\"callout\" role=\"alert\">"));
    assert!(page.contains("<small class=\"field-error\" id=\"port-error\">"));
    let styles = include_str!("../assets/admin/admin.css");
    assert!(styles.contains(".callout[role=\"alert\"]") && styles.contains(".field .field-error"));

    let valid = fixture
        .browser_request(
            &path,
            COOKIE,
            Some(&[
                ("name", "Résolution"),
                ("kind", "dns"),
                ("host", "example.com"),
                ("servers", "192.0.2.53"),
                ("record_type", "A"),
                ("port", "53"),
                ("active", "on"),
            ]),
        )
        .await;
    assert_eq!(valid.status(), StatusCode::SEE_OTHER);
    let destination = valid.headers()[header::LOCATION].to_str().unwrap();
    assert!(destination.starts_with(WEB));
    let created = fixture.page(destination).await;
    assert_eq!(created.status(), StatusCode::OK);
    assert!(body_text(created).await.contains("Résolution"));

    if let Some(browser) = webdriver::Browser::start().await {
        check_browser_forms(&browser).await;
    }
}

#[tokio::test]
async fn monitor_roles_references_and_replays_stay_in_scope() {
    let fixture = Fixture::new().await;
    let owned = create_monitor(&fixture.store, DEFAULT, "Website", http_kind()).await;
    let foreign = create_monitor(&fixture.store, OTHER, "Other group", Kind::Group).await;
    let unauthorized = fixture
        .app
        .clone()
        .oneshot(Request::get(format!("{API}/{}", owned.id)).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

    *fixture.adapters.role.lock().unwrap() = Some(Role::Viewer);
    let own = fixture
        .json(Method::POST, &format!("{API}/{}/pause", owned.id), Value::Null)
        .await;
    assert_eq!(own.status(), StatusCode::FORBIDDEN);
    let foreign_pause = fixture
        .json(Method::POST, &format!("{API}/{}/pause", foreign.id), Value::Null)
        .await;
    let unknown = fixture
        .json(Method::POST, &format!("{API}/{}/pause", foreign.id + 1), Value::Null)
        .await;
    assert_eq!(foreign_pause.status(), StatusCode::NOT_FOUND);
    let unknown = body_text(unknown).await;
    assert_eq!(body_text(foreign_pause).await, unknown);
    let malformed = fixture
        .json(Method::POST, &format!("{API}/invalid/pause"), Value::Null)
        .await;
    assert_eq!(malformed.status(), StatusCode::NOT_FOUND);
    assert_eq!(malformed.headers()[header::CONTENT_TYPE], "application/problem+json");
    assert_eq!(body_text(malformed).await, unknown);
    let cmd = json!({"name": "New", "kind": {"type": "push"}, "parent": foreign.id});
    assert_eq!(
        fixture.json(Method::POST, API, cmd).await.status(),
        StatusCode::NOT_FOUND
    );

    *fixture.adapters.role.lock().unwrap() = Some(Role::Admin);
    let new = json!({"name": "Group", "kind": {"type": "group"}, "children": [owned.id]});
    let (first, second) = tokio::join!(
        fixture.json_with_key(Method::POST, API, new.clone(), Some("create-group")),
        fixture.json_with_key(Method::POST, API, new, Some("create-group"))
    );
    assert_eq!(first.status(), StatusCode::CREATED);
    assert_eq!(second.status(), StatusCode::CREATED);
    let created = response_json(first).await;
    assert_eq!(created, response_json(second).await);
    let group = created["id"].as_i64().unwrap();
    assert_eq!(fixture.adapters.reconciliations.lock().unwrap().len(), 1);
    assert_eq!(
        repo::get(&DEFAULT, &fixture.store, &key(), owned.id)
            .await
            .unwrap()
            .parent,
        Some(group)
    );
    let changed = json!({"name": "Different", "kind": {"type": "group"}});
    assert_eq!(
        fixture
            .json_with_key(Method::POST, API, changed, Some("create-group"))
            .await
            .status(),
        StatusCode::CONFLICT
    );
}

#[allow(dead_code)]
#[path = "phase3_skeleton/browser.rs"]
mod webdriver;

struct BrowserServer(tokio::task::JoinHandle<()>);

impl Drop for BrowserServer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn browser_fixture() -> (String, Fixture, BrowserServer) {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let fixture = Fixture::at_origin(&origin).await;
    let app = fixture.app.clone().route(
        "/fixture/sign-in",
        axum::routing::get(|| async {
            (
                [(
                    header::SET_COOKIE,
                    format!("{SESSION_COOKIE}={COOKIE}; Path=/; Secure; HttpOnly; SameSite=Lax"),
                )],
                axum::response::Redirect::to(WEB),
            )
        }),
    );
    let server = BrowserServer(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    }));
    (origin, fixture, server)
}

async fn check_browser_forms(browser: &webdriver::Browser) {
    let (origin, fixture, _server) = browser_fixture().await;
    create_monitor(&fixture.store, DEFAULT, "Website", http_kind()).await;
    let alternate = create_monitor(&fixture.store, DEFAULT, "Alternate website", http_kind()).await;
    browser.visit(&format!("{origin}/fixture/sign-in")).await;
    browser
        .eval(
            "const rows = document.querySelectorAll('[data-preview-link]');
         rows[1].click();",
        )
        .await;
    browser.until("document.querySelector('#preview-name')?.textContent === 'Alternate website' && location.search.includes('preview=')").await;
    let removed = fixture
        .json(Method::DELETE, &format!("{API}/{}", alternate.id), Value::Null)
        .await;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    browser.until("document.querySelector('#preview-name')?.textContent === 'Website' && !location.search.includes('preview=')").await;
    browser.visit(&format!("{origin}{WEB}/new")).await;
    assert_eq!(browser.eval("return document.documentElement.lang;").await, "fr");
    browser
        .eval(
            "const name = document.querySelector('#field-name');
         name.value = 'Résolution navigateur';
         const select = document.querySelector('#monitor-kind');
         select.value = 'dns';
         select.dispatchEvent(new Event('change', {bubbles: true}));",
        )
        .await;
    browser
        .until("document.querySelector('#dns-host') && document.activeElement.id === 'monitor-kind'")
        .await;
    assert_eq!(
        browser
            .eval("return document.querySelector('#field-name').value;")
            .await,
        "Résolution navigateur"
    );
    browser
        .eval(
            "document.querySelector('#dns-host').value = 'example.com';
         document.querySelector('#dns-servers').value = '192.0.2.53';
         document.querySelector('#dns-port').value = '0';
         document.querySelector('#monitor-form button[value=save]').click();",
        )
        .await;
    browser.until("document.activeElement.id === 'dns-port' && document.activeElement.getAttribute('aria-invalid') === 'true'").await;
    assert_eq!(
        browser
            .eval("return document.querySelector('[role=alert]').textContent.includes('Vérifiez les champs signalés');")
            .await,
        true
    );

    browser
        .cdp("Emulation.setScriptExecutionDisabled", json!({"value": true}))
        .await;
    browser.visit(&format!("{origin}{WEB}/new?kind=push")).await;
    browser
        .until("document.querySelector('#monitor-kind').value === 'push' && typeof htmx === 'undefined'")
        .await;
    assert_eq!(
        browser
            .eval("return document.querySelector('#probe-settings').closest('section').textContent.includes('/heartbeats');")
            .await,
        true
    );
    browser
        .eval(
            "const select = document.querySelector('#monitor-kind');
         select.value = 'ping';
         document.querySelector('[data-kind-submit]').click();",
        )
        .await;
    browser
        .until("document.querySelector('#icmp-host') !== null && typeof htmx === 'undefined'")
        .await;
    browser
        .eval(
            "document.querySelector('#field-name').value = 'Ping navigateur';
         document.querySelector('#icmp-host').value = 'example.net';
         document.querySelector('#monitor-form button[value=save]').click();",
        )
        .await;
    browser
        .until("document.querySelector('h1')?.textContent === 'Ping navigateur' && typeof htmx === 'undefined'")
        .await;
}
