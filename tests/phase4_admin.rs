use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use rusqlite::params;
use serde_json::{json, Value};
use status_page::collector_contract::AgentAuthorization;
use status_page::crypto::Key;
use status_page::http::admin::access::Access;
use status_page::http::admin::identity::Identity;
use status_page::http::admin::{self, credential_digest, csrf_token, AdminState, SESSION_COOKIE};
use status_page::store::{collectors::CollectorStore, Store};
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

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
        let collectors = Arc::new(CollectorStore::with_clock(store.clone(), key.clone(), || NOW));
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), ORIGIN.parse().unwrap())
            .with_clock(|| NOW);
        state.identity = Arc::new(Identity::new(store.clone(), key, Vec::new()));
        state.access = Arc::new(Access::new(store.clone()));
        state.collectors = collectors.clone();
        Self {
            _dir: dir,
            store,
            collectors,
            app: admin::router(state),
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

#[tokio::test]
async fn collector_form_limits_expiry_to_four_digit_civil_years() {
    let f = Fixture::new().await;
    let path = format!("{WEB}/10/rotate");
    for (date, key) in [
        ("10000-01-01", "plain-out-of-range"),
        ("+10000-01-01", "signed-out-of-range"),
    ] {
        let response = f.form_with(&path, key, true, &[("expires_on", date)]).await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY, "{date}");
        assert!(body(response).await.contains("Choose an expiry date in the future."));
    }
    let response = f
        .form_with(&path, "final-day", true, &[("expires_on", "9999-12-31")])
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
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
async fn lost_pairing_reply_can_be_recovered_only_through_a_fresh_rotation() {
    let f = Fixture::new().await;
    f.store
        .write(|tx| {
            tx.execute("DELETE FROM api_token WHERE org_id = 1 AND agent_id = 10", [])?;
            Ok(())
        })
        .await
        .unwrap();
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
    assert!(html.contains("--token-file"));
    let old = html
        .split_once("id=\"pairing-token\">")
        .unwrap()
        .1
        .split('<')
        .next()
        .unwrap();
    let old_digest = credential_digest(old);
    f.collectors.authorize(old_digest, NOW).await.unwrap();
    let retry = f.form(&pair, "first", true).await;
    assert_eq!(retry.status(), StatusCode::CONFLICT);
    assert!(!body(retry).await.contains(old));
    let detail = body(f.get(OWNER, "default", PRIVATE).await).await;
    assert!(detail.contains("Own private probe"));
    assert!(!detail.contains(old));
    let rotate = format!("{WEB}/10/rotate");
    let response = f.form(&rotate, "second", true).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let current = body(response).await;
    let current = current
        .split_once("id=\"pairing-token\">")
        .unwrap()
        .1
        .split('<')
        .next()
        .unwrap();
    assert!(old != current);
    assert!(f.collectors.authorize(old_digest, NOW).await.is_err());
    let digest = credential_digest(current);
    f.collectors.authorize(digest, NOW).await.unwrap();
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
    use status_page::collector_contract::{AgentConfiguration, ConfigRevision, ProtocolOffer};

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
        .contains("The collector does not support this probe type."));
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
