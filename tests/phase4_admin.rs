use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rusqlite::params;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;
use twt_status::collector_contract::{
    AgentAuthorization, AGENT_PAIR_PATH, KINDS_HEADER, MONITORS_PATH, PROTOCOL_HEADER, VERSION_HEADER,
};
use twt_status::crypto::Key;
use twt_status::http::admin::access::Access;
use twt_status::http::admin::identity::Identity;
use twt_status::http::admin::{self, credential_digest, csrf_token, AdminState, SESSION_COOKIE};
use twt_status::http::agents;
use twt_status::store::{collectors::CollectorStore, Store};

const NOW: i64 = 1_800_000_000;
const ORIGIN: &str = "https://example.org";
const API: &str = "/api/v1/collectors";
const PLATFORM: &str = "/api/v1/platform/collectors";
const WEB: &str = "/app/o/default/collectors";
const OWNER: i64 = 1;
const VIEWER: i64 = 2;
const OPERATOR: i64 = 3;
const PRIVATE: &str = "/api/v1/collectors/10";
const SHARED: &str = "/api/v1/collectors/20";

fn session(account: i64) -> String {
    format!("fixture-session-{account}")
}

struct Fixture {
    _dir: TempDir,
    store: Store,
    collectors: Arc<CollectorStore>,
    clock: Arc<AtomicI64>,
    app: Router,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        store
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other', 1);
                     INSERT INTO account (id, email, password_hash, platform_admin, created_at) VALUES
                     (1, 'owner@example.org', '', 0, 1),
                     (2, 'viewer@example.org', '', 0, 1),
                     (3, 'operator@example.org', '', 1, 1);
                     INSERT INTO membership VALUES (1, 1, 'owner', 1), (1, 2, 'viewer', 1), (2, 2, 'admin', 1);
                     INSERT INTO location (id, org_id, name, kind, region) VALUES
                     (10, 1, 'Private', 'agent', NULL), (11, 2, 'Foreign', 'agent', NULL),
                     (20, NULL, 'Platform inventory name', 'agent', 'North');
                     INSERT INTO collector_contact
                     (collector_id, last_contact_at, binary_version, pending, bytes, dropped_total)
                     VALUES (20, 1, '1.2.3', 7, 432, 0);
                     INSERT INTO monitor
                     (org_id, name, location_id, active, kind, spec, interval, retry_interval, max_retries, timeout,
                      resend_interval, upside_down, expiry_notification) VALUES
                     (1, 'Own private probe', 10, 1, 'http', x'00', 60, 60, 1, 30, 0, 0, 1),
                     (1, 'Own shared probe', 20, 1, 'http', x'00', 60, 60, 1, 30, 0, 0, 1),
                     (2, 'Other shared probe', 20, 1, 'http', x'00', 60, 60, 1, 30, 0, 0, 1),
                     (2, 'Second other shared probe', 20, 1, 'http', x'00', 60, 60, 1, 30, 0, 0, 1);",
                )?;
                for (id, fresh) in [(OWNER, Some(NOW)), (VIEWER, None), (OPERATOR, Some(NOW))] {
                    tx.execute(
                        "INSERT INTO account_session
                         (account_id, token_hash, authenticated_at, created_at, last_seen_at, reauthenticated_at)
                         VALUES (?1, ?2, ?3, ?3, ?3, ?4)",
                        params![id, credential_digest(&session(id)).as_slice(), NOW, fresh],
                    )?;
                }
                for (name, scope, agent_id) in [("fixture-agent", "agent", Some(10)), ("fixture-read", "read", None)] {
                    tx.execute(
                        "INSERT INTO api_token (org_id, name, hash, scope, agent_id, issued_by)
                         VALUES (1, ?1, ?2, ?3, ?4, 1)",
                        params![name, credential_digest(name).as_slice(), scope, agent_id],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let clock = Arc::new(AtomicI64::new(NOW));
        let collector_clock = clock.clone();
        let collectors = Arc::new(CollectorStore::with_clock(store.clone(), key.clone(), move || {
            collector_clock.load(Ordering::Relaxed)
        }));
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), ORIGIN.parse().unwrap())
            .with_clock(|| NOW);
        state.identity = Arc::new(Identity::new(store.clone(), key, Vec::new()));
        state.access = Arc::new(Access::new(store.clone()));
        state.collectors = collectors.clone();
        let agent_routes = agents::router(
            state.clone(),
            collectors.clone(),
            collectors.clone(),
            collectors.clone(),
        )
        .unwrap()
        .merge(agents::pairing_router(collectors.clone()));
        Self {
            _dir: dir,
            store,
            collectors,
            clock,
            app: admin::router(state).merge(agent_routes),
        }
    }

    async fn get(&self, account: i64, scope: &str, path: &str) -> Response {
        self.api(account, scope, Method::GET, path, Value::Null).await
    }

    async fn api(&self, account: i64, scope: &str, method: Method, path: &str, body: Value) -> Response {
        let cookie = session(account);
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
            .header(header::ORIGIN, ORIGIN)
            .header("x-csrf-token", csrf_token(&cookie).expose())
            .header("x-organisation", scope)
            .header("idempotency-key", "fixture-api-request");
        let body = if body.is_null() {
            Body::empty()
        } else {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        };
        self.app.clone().oneshot(request.body(body).unwrap()).await.unwrap()
    }

    async fn form(&self, path: &str, key: &str, csrf: bool) -> Response {
        self.form_with(path, key, csrf, &[]).await
    }

    async fn exchange(&self, code: &str, key: &str) -> Response {
        self.app
            .clone()
            .oneshot(
                Request::post(AGENT_PAIR_PATH)
                    .header(header::AUTHORIZATION, format!("Bearer {code}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({"key": key}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn poll(&self, key: &str) -> Response {
        self.app
            .clone()
            .oneshot(
                Request::get(MONITORS_PATH)
                    .header(header::AUTHORIZATION, format!("Bearer {key}"))
                    .header(PROTOCOL_HEADER, "1")
                    .header(VERSION_HEADER, "1.2.3")
                    .header(KINDS_HEADER, "http")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn form_with(&self, path: &str, key: &str, csrf: bool, extra: &[(&str, &str)]) -> Response {
        let cookie = session(OWNER);
        let token = csrf_token(&cookie);
        let mut fields = extra.to_vec();
        fields.push(("request_key", key));
        if csrf {
            fields.push(("csrf_token", token.expose()));
        }
        self.app
            .clone()
            .oneshot(
                Request::post(path)
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(serde_urlencoded::to_string(fields).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }
}

async fn body(response: Response) -> String {
    String::from_utf8(to_bytes(response.into_body(), 262_144).await.unwrap().to_vec()).unwrap()
}

async fn json_body(response: Response) -> Value {
    serde_json::from_str(&body(response).await).unwrap()
}

fn pairing_code(html: &str) -> &str {
    html.split_once("id=\"pairing-token\">")
        .unwrap()
        .1
        .split('<')
        .next()
        .unwrap()
}

fn pairing_status_path(html: &str) -> &str {
    html.split_once("data-pairing-status=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap()
}

#[tokio::test]
async fn collector_pairing_code_expires_after_one_hour() {
    let f = Fixture::new().await;
    let response = f.form(&format!("{WEB}/10/pair"), "pair", true).await;
    let html = body(response).await;
    let code = pairing_code(&html);
    let key = URL_SAFE_NO_PAD.encode([1; 32]);
    f.clock.store(NOW + 3600, Ordering::Relaxed);
    assert_eq!(f.exchange(code, &key).await.status(), StatusCode::UNAUTHORIZED);
    assert!(f.collectors.authorize(credential_digest(&key), NOW).await.is_err());
    f.collectors
        .authorize(credential_digest("fixture-agent"), NOW)
        .await
        .unwrap();
}

#[tokio::test]
async fn collector_api_limits_expiry_to_the_last_civil_second_in_utc() {
    let f = Fixture::new().await;
    for (account, path) in [
        (OWNER, "/api/v1/collectors/10/rotate"),
        (OPERATOR, "/api/v1/platform/collectors/20/pair"),
    ] {
        let response = f
            .api(
                account,
                "default",
                Method::POST,
                path,
                json!({"expires_at": 253_402_300_800_i64}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            json_body(response).await["errors"],
            json!([{"field": "expires_at", "code": "invalid"}])
        );
        let response = f
            .api(
                account,
                "default",
                Method::POST,
                path,
                json!({"expires_at": 253_402_300_799_i64}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }
}

#[tokio::test]
async fn collectors_are_readable_but_roles_and_organisations_are_isolated() {
    let f = Fixture::new().await;
    let list = f.get(VIEWER, "default", API).await;
    assert_eq!(list.status(), StatusCode::OK);
    let list = json_body(list).await;
    assert_eq!(list["locations"].as_array().unwrap().len(), 3);
    assert_eq!(f.get(VIEWER, "default", PRIVATE).await.status(), StatusCode::OK);
    let foreign = f.get(VIEWER, "default", "/api/v1/collectors/11").await;
    let missing = f.get(VIEWER, "default", "/api/v1/collectors/99").await;
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(foreign).await, body(missing).await);
    assert_eq!(
        f.get(VIEWER, "other", "/api/v1/collectors/11").await.status(),
        StatusCode::OK
    );
    assert_eq!(
        f.api(VIEWER, "default", Method::POST, API, json!({"name":"Example"}))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(f.get(VIEWER, "other", PLATFORM).await.status(), StatusCode::FORBIDDEN);
    let invalid = f
        .api(OPERATOR, "default", Method::POST, PLATFORM, json!({"name":"Example"}))
        .await;
    assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let created = f
        .api(
            OPERATOR,
            "default",
            Method::POST,
            PLATFORM,
            json!({"name":"Example","region":"East"}),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    assert_eq!(
        f.get(OPERATOR, "default", "/api/v1/platform/collectors/10")
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    for (account, scope, count) in [(OWNER, "default", 1), (VIEWER, "other", 2)] {
        let shared = json_body(f.get(account, scope, SHARED).await).await;
        assert_eq!(
            shared,
            json!({"id":20, "kind":"shared", "region":"North", "assignment_count":count})
        );
    }
    let global = json_body(f.get(OPERATOR, "default", "/api/v1/platform/collectors/20").await).await;
    assert_eq!(global["assignment_count"], 3);
    assert_eq!(global["binary_version"], "1.2.3");
    assert_eq!(global["queue"]["pending"], 7);

    for (token, method, expected) in [
        ("fixture-agent", Method::GET, StatusCode::FORBIDDEN),
        ("fixture-read", Method::POST, StatusCode::FORBIDDEN),
        ("fixture-read", Method::GET, StatusCode::OK),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(API)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"name":"Example"}"#))
            .unwrap();
        assert_eq!(f.app.clone().oneshot(request).await.unwrap().status(), expected);
    }
}

#[tokio::test]
async fn collector_list_says_which_monitors_each_location_refuses() {
    let f = Fixture::new().await;
    f.store
        .write(|tx| {
            tx.execute_batch(
                r#"INSERT INTO collector_contact (collector_id, last_contact_at, capabilities_json)
                   VALUES (10, 1, '{"binary_version":"1.2.3","kinds":["http"],"options":[]}');
                   UPDATE location SET suspended_at = 1 WHERE id = 20;"#,
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let list = json_body(f.get(VIEWER, "default", API).await).await;
    let locations = list["locations"].as_array().unwrap();
    let ids: Vec<_> = locations.iter().map(|row| row["id"].as_i64().unwrap()).collect();
    assert_eq!(ids.len(), 3);
    assert!(!ids.contains(&11));
    let local = ids[0];
    for (id, transport, kind, expected) in [
        (local, "direct", "http", Value::Null),
        (local, "direct", "push", Value::Null),
        (10, "direct", "http", Value::Null),
        (10, "proxy", "http", json!("location_unsupported_transport")),
        (10, "direct", "dns", json!("location_unsupported_kind")),
        (10, "direct", "push", json!("location_local_only")),
        (20, "direct", "http", json!("location_suspended")),
        (20, "direct", "redis", json!("location_policy")),
    ] {
        let location = locations.iter().find(|location| location["id"] == id).unwrap();
        let unavailable = &location["unavailable"][transport];
        assert!(unavailable.is_object());
        assert_eq!(unavailable[kind], expected, "{id} {transport} {kind}");
    }

    let platform = json_body(f.get(OPERATOR, "default", PLATFORM).await).await;
    assert!(platform["locations"][0].get("unavailable").is_none());
}

#[tokio::test]
async fn collector_pairing_supersedes_unused_codes_and_exchanges_once() {
    let f = Fixture::new().await;
    f.store
        .write(|tx| {
            tx.execute("UPDATE monitor SET active = 0 WHERE location_id = 10", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(f.poll("fixture-agent").await.status(), StatusCode::OK);
    let pair = format!("{WEB}/10/pair");
    assert_eq!(f.form(&pair, "first", false).await.status(), StatusCode::FORBIDDEN);
    let blocked = f
        .api(VIEWER, "other", Method::POST, "/api/v1/collectors/11/pair", json!({}))
        .await;
    assert_eq!(blocked.status(), StatusCode::FORBIDDEN);
    assert_eq!(json_body(blocked).await["code"], "reauthentication_required");
    let remove = f.api(OWNER, "default", Method::DELETE, PRIVATE, Value::Null).await;
    assert_eq!(remove.status(), StatusCode::CONFLICT);
    assert_eq!(json_body(remove).await["code"], "collector_assigned");

    let response = f.form(&pair, "first", true).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let html = body(response).await;
    assert!(html.contains("TWT_STATUS_AGENT_PAIRING_CODE="));
    assert!(html.contains("docker run"));
    assert!(html.contains(ORIGIN));
    let command = |id: &str| {
        let (_, rest) = html.split_once(&format!("id=\"{id}\">")).unwrap();
        rest.split_once("</code>").unwrap().0.to_owned()
    };
    assert!(
        !command("pairing-docker").contains("docker.sock"),
        "access to Docker is opted into"
    );
    let updating = command("pairing-docker-updates");
    for option in [
        "source=/var/run/docker.sock",
        "--group-add",
        "TWT_STATUS_DOCKER_UPDATES=1",
        "--read-only --cap-drop ALL",
        "TWT_STATUS_AGENT_PAIRING_CODE=",
    ] {
        assert!(updating.contains(option), "{option}");
    }
    assert!(!html.contains("--token-file"));
    let old = pairing_code(&html);
    let old_status = pairing_status_path(&html);
    let detail_status = format!("{WEB}/10/pairing-status");
    assert_eq!(
        json_body(f.get(OWNER, "default", &detail_status).await).await["state"],
        "online"
    );
    assert_eq!(
        json_body(f.get(OWNER, "default", old_status).await).await["state"],
        "waiting"
    );
    assert!(f.collectors.authorize(credential_digest(old), NOW).await.is_err());
    let retry = f.form(&pair, "first", true).await;
    assert_eq!(retry.status(), StatusCode::CONFLICT);
    assert!(!body(retry).await.contains(old));
    let detail = body(f.get(OWNER, "default", PRIVATE).await).await;
    assert!(detail.contains("Own private probe"));
    assert!(!detail.contains(old));
    let rotate = format!("{WEB}/10/rotate");
    let response = f.form(&rotate, "second", true).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let current_html = body(response).await;
    let current = pairing_code(&current_html);
    let current_status = pairing_status_path(&current_html);
    assert!(old != current, "the pairing code must change on reissue");
    assert_eq!(
        json_body(f.get(OWNER, "default", old_status).await).await["state"],
        "invalid"
    );
    let key = URL_SAFE_NO_PAD.encode([2; 32]);
    assert_eq!(f.exchange(old, &key).await.status(), StatusCode::UNAUTHORIZED);
    let previous_key = credential_digest("fixture-agent");
    f.collectors.authorize(previous_key, NOW).await.unwrap();
    let (a, b) = tokio::join!(f.exchange(current, &key), f.exchange(current, &key));
    let mut statuses = [a.status(), b.status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::NO_CONTENT, StatusCode::UNAUTHORIZED]);
    let digest = credential_digest(&key);
    let grant = f.collectors.authorize(digest, NOW).await.unwrap();
    assert_eq!(grant.principal.collector_id, 10);
    assert!(f.collectors.authorize(previous_key, NOW).await.is_err());
    assert!(f.collectors.authorize(credential_digest(current), NOW).await.is_err());
    assert_eq!(
        json_body(f.get(OWNER, "default", current_status).await).await["state"],
        "waiting"
    );
    assert_eq!(f.poll(&key).await.status(), StatusCode::OK);
    assert_eq!(
        json_body(f.get(OWNER, "default", current_status).await).await["state"],
        "online"
    );
    assert_eq!(
        f.api(
            OWNER,
            "default",
            Method::POST,
            "/api/v1/collectors/10/revoke",
            json!({})
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    assert!(f.collectors.authorize(digest, NOW).await.is_err());

    let audit = f
        .store
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT count(*) FROM audit_event WHERE org_id = 1 AND resource = 'collector' AND resource_id = 10",
                [],
                |row| row.get::<_, u32>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(audit, 3);
}

#[tokio::test]
async fn collector_detail_reports_online_on_first_authenticated_contact() {
    let f = Fixture::new().await;
    let html = body(
        f.form_with(&format!("{WEB}/new"), "create", true, &[("name", "Remote")])
            .await,
    )
    .await;
    let detail = html
        .split_once("data-pairing-return=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    let status_path = format!("{detail}/pairing-status");
    let detail_html = body(f.get(OWNER, "default", detail).await).await;
    assert!(detail_html.contains(&format!("data-pairing-status=\"{status_path}\"")));
    assert_eq!(
        json_body(f.get(OWNER, "default", &status_path).await).await["state"],
        "waiting",
    );
    assert_eq!(
        f.get(VIEWER, "other", &status_path).await.status(),
        StatusCode::NOT_FOUND
    );
    let key = URL_SAFE_NO_PAD.encode([3; 32]);
    assert_eq!(
        f.exchange(pairing_code(&html), &key).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(f.poll(&key).await.status(), StatusCode::OK);
    let status = json_body(f.get(OWNER, "default", &status_path).await).await;
    assert_eq!(status["state"], "online");
    assert_eq!(status["version"], "1.2.3");
    assert!(status["contact"]["iso"].is_string());
}

#[tokio::test]
async fn platform_pairing_replays_only_the_outcome() {
    let f = Fixture::new().await;
    let route = "/api/v1/platform/collectors/20/pair";
    let issued = f
        .api(
            OPERATOR,
            "default",
            Method::POST,
            route,
            json!({"expires_at": NOW + 60}),
        )
        .await;
    assert_eq!(issued.status(), StatusCode::CREATED);
    assert_eq!(issued.headers()[header::CACHE_CONTROL], "no-store");
    let issued = json_body(issued).await;
    let token = issued["token"].as_str().unwrap();
    let digest = credential_digest(token);
    assert_eq!(
        f.collectors
            .authorize(digest, NOW)
            .await
            .unwrap()
            .principal
            .collector_id,
        20
    );
    assert!(f.collectors.authorize(digest, NOW + 60).await.is_err());

    let retry = f
        .api(
            OPERATOR,
            "default",
            Method::POST,
            route,
            json!({"expires_at": NOW + 60}),
        )
        .await;
    assert_eq!(retry.status(), StatusCode::CONFLICT);
    assert_eq!(
        json_body(retry).await,
        json!({
            "type":"about:blank", "title":"Conflict", "status":409, "code":"already_issued"
        })
    );
    let changed = f.api(OPERATOR, "default", Method::POST, route, json!({})).await;
    assert_eq!(json_body(changed).await["code"], "idempotency_conflict");
    let safe = f.get(OPERATOR, "default", "/api/v1/platform/collectors/20").await;
    assert!(!body(safe).await.contains(token));
}

#[tokio::test]
async fn monitor_placement_checks_live_capabilities_and_keeps_remote_tests_out_of_runtime() {
    use twt_status::collector_contract::{AgentConfiguration, ConfigRevision, ProtocolOffer};

    let f = Fixture::new().await;
    let grant = f
        .collectors
        .authorize(credential_digest("fixture-agent"), NOW)
        .await
        .unwrap();
    let capabilities = ProtocolOffer::parse("1", "1.2.3", "http", "").unwrap().capabilities;
    let revision = f
        .store
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT config_revision FROM location WHERE org_id = 1 AND id = 10",
                [],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert!(f
        .collectors
        .record_contact_with_capabilities(&grant, ConfigRevision(revision), NOW, &capabilities)
        .await
        .unwrap());

    let route = "/api/v1/monitors";
    for (location_id, kind, expected) in [
        (
            10,
            json!({"type":"dns","spec":{"host":"example.org","record_type":"A","servers":"192.0.2.1"}}),
            "location_unsupported_kind",
        ),
        (10, json!({"type":"push"}), "location_local_only"),
        (20, json!({"type":"group"}), "location_local_only"),
        (
            10,
            json!({"type":"domain", "spec":{"host":"example.org"}}),
            "location_local_only",
        ),
    ] {
        let response = f
            .api(
                OWNER,
                "default",
                Method::POST,
                route,
                json!({"name":"Example","location_id":location_id,"kind":kind}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            json_body(response).await["errors"][0],
            json!({"field":"location_id","code":expected})
        );
    }

    let create =
        |id| json!({"name":"Example","location_id":id,"kind":{"type":"http","spec":{"url":"https://example.org/"}}});
    let foreign = f.api(OWNER, "default", Method::POST, route, create(11)).await;
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND);
    let response = f.api(OWNER, "default", Method::POST, route, create(10)).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let result = json_body(response).await;
    assert_eq!(result["location_id"], 10);
    let id = result["id"].as_i64().unwrap();
    let remote = f
        .api(
            OWNER,
            "default",
            Method::POST,
            &format!("{route}/{id}/test"),
            Value::Null,
        )
        .await;
    assert_eq!(remote.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(json_body(remote).await["code"], "remote_test_unavailable");

    let edit = f
        .get(OWNER, "default", &format!("/app/o/default/monitors/{id}/edit"))
        .await;
    assert_eq!(edit.status(), StatusCode::OK);
    let edit = body(edit).await;
    assert!(edit.contains("value=\"10\" data-location-reason=\"\" selected"));
    assert!(edit.contains("saved on the local collector"));
    assert!(!edit.contains("monitor-test-form"));
    let new = f
        .get(OWNER, "default", "/app/o/default/monitors/new?kind=dns&location_id=10")
        .await;
    assert_eq!(new.status(), StatusCode::OK);
    assert!(body(new)
        .await
        .contains("The collector does not support this monitor type."));
    let no_test_effect = f
        .store
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT count(*) FROM audit_event WHERE org_id = 1 AND resource = 'monitor' AND action = 'tested'",
                [],
                |row| row.get::<_, i64>(0),
            )? == 0)
        })
        .await
        .unwrap();
    assert!(no_test_effect);
}
