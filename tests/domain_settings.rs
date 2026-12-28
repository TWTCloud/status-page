use axum::body::{to_bytes, Body};
use axum::http::{header, request::Builder, Method, Request, StatusCode};
use axum::Router;
use rusqlite::params;
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;
use twt_status::crypto::Key;
use twt_status::http::admin::access::Access;
use twt_status::http::admin::identity::Identity;
use twt_status::http::admin::{
    self, credential_digest, csrf_token, AdminState, CSRF_HEADER, ORGANISATION_HEADER, SESSION_COOKIE,
};
use twt_status::monitor::{repo, DomainSpec, Kind, Monitor, Timing};
use twt_status::store::{OrgScope, Store};

const NOW: i64 = 1_800_000_000;
const ORIGIN: &str = "https://status.example.test";
const BEARER: &str = "sp_fixture-domain-management";

struct Fixture {
    _directory: tempfile::TempDir,
    store: Store,
    app: Router,
    own: i64,
    foreign: i64,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("data")).await.unwrap();
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other', ?1)",
                    [NOW],
                )?;
                for (id, role) in [(1, "admin"), (2, "editor"), (3, "viewer")] {
                    tx.execute(
                        "INSERT INTO account (id, email, password_hash, created_at, email_verified_at)
                         VALUES (?1, ?2, 'fixture', ?3, ?3)",
                        params![id, format!("account{id}@example.test"), NOW],
                    )?;
                    tx.execute(
                        "INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at)
                         VALUES (?1, ?2, ?3, ?3, ?3)",
                        params![id, credential_digest(&format!("fixture-session-{id}")).as_slice(), NOW],
                    )?;
                    tx.execute(
                        "INSERT INTO membership (org_id, account_id, role, created_at) VALUES (1, ?1, ?2, ?3)",
                        params![id, role, NOW],
                    )?;
                }
                tx.execute(
                    "INSERT INTO api_token (org_id, hash, name, scope, issued_by, created_at)
                     VALUES (1, ?1, 'Fixture token', 'admin', 1, ?2)",
                    params![credential_digest(BEARER).as_slice(), NOW],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let mut ids = Vec::new();
        for org_id in [1, 2] {
            let monitor = repo::create(
                &OrgScope { org_id },
                &store,
                &key,
                Monitor {
                    id: 0,
                    org_id,
                    name: "Registration".into(),
                    description: None,
                    active: true,
                    location_id: 1,
                    kind: Kind::Domain(DomainSpec {
                        host: "example.test".into(),
                        manual_expiry: None,
                        confirm_registered_domain: false,
                    }),
                    timing: Timing::default(),
                    parent: None,
                    upside_down: false,
                    expiry_notification: false,
                    notifications: Vec::new(),
                },
            )
            .await
            .unwrap();
            ids.push(monitor.id);
        }
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), ORIGIN.parse().unwrap())
            .with_clock(|| NOW);
        state.identity = Arc::new(Identity::new(store.clone(), key, Vec::new()));
        state.access = Arc::new(Access::new(store.clone()));
        let app = admin::router(state);
        Self {
            _directory: directory,
            store,
            app,
            own: ids[0],
            foreign: ids[1],
        }
    }

    async fn request(&self, builder: Builder, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let response = self
            .app
            .clone()
            .oneshot(
                builder
                    .method(method)
                    .uri(path)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        let json = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        (status, json)
    }
}

fn session(account: i64) -> Builder {
    let cookie = format!("fixture-session-{account}");
    Request::builder()
        .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
        .header(header::ORIGIN, ORIGIN)
        .header(ORGANISATION_HEADER, "default")
        .header(CSRF_HEADER, csrf_token(&cookie).expose())
}

fn configuration(selectors: Value, include_addresses: bool) -> Value {
    json!({"enabled": true, "selectors": selectors, "include_addresses": include_addresses})
}

#[tokio::test]
async fn domain_settings_configuration_is_opt_in_and_validates_selector_names() {
    let fixture = Fixture::new().await;
    let path = format!("/api/v1/monitors/{}/domain-settings", fixture.own);
    let (_, state) = fixture.request(session(1), Method::GET, &path, Value::Null).await;
    assert_eq!(state, json!({"settings": null, "can_configure": true}));

    let too_many = ["mail"; 11];
    let long_selector = ["x".repeat(62).as_str(); 4].join(".");
    for selectors in [json!(too_many), json!(["mail._invalid"]), json!([long_selector])] {
        let (status, body) = fixture
            .request(session(1), Method::PUT, &path, configuration(selectors, false))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body["errors"][0]["field"], "selectors");
    }
    let draft = configuration(json!([" Mail.Fall ", "mail.fall", "a-1"]), true);
    let (status, _) = fixture.request(session(2), Method::PUT, &path, draft.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = fixture.request(session(1), Method::PUT, &path, draft).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, state) = fixture.request(session(3), Method::GET, &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state["can_configure"], false);
    assert_eq!(
        state["settings"]["config"],
        json!({"selectors": ["a-1", "mail.fall"], "include_addresses": true})
    );
    assert_eq!(state["settings"]["reference"], Value::Null);

    let (status, _) = fixture
        .request(
            session(1),
            Method::PUT,
            &path,
            json!({
                "enabled": false, "selectors": [], "include_addresses": false
            }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, state) = fixture.request(session(1), Method::GET, &path, Value::Null).await;
    assert_eq!(state["settings"], Value::Null);
}

#[tokio::test]
async fn domain_settings_acceptance_is_scoped_and_audited_once_for_a_signed_in_manager() {
    let fixture = Fixture::new().await;
    let id = fixture.own;
    let path = format!("/api/v1/monitors/{id}/domain-settings");
    let accept = format!("{path}/accept");
    let draft = configuration(json!([]), false);
    let confirmation = json!({"change_id": NOW});
    let foreign = format!("/api/v1/monitors/{}/domain-settings", fixture.foreign);
    for (method, path, body) in [
        (Method::GET, foreign.clone(), Value::Null),
        (Method::PUT, foreign.clone(), draft.clone()),
        (Method::POST, format!("{foreign}/accept"), confirmation.clone()),
    ] {
        let (status, _) = fixture.request(session(1), method, &path, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let (status, _) = fixture.request(session(1), Method::PUT, &path, draft).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let prior = json!({"NS": ["ns1.example.test."]});
    let updated = json!({"NS": ["ns2.example.test."]});
    let (reference, pending) = (prior.to_string(), updated.to_string());
    fixture
        .store
        .write(move |tx| {
            tx.execute(
                "UPDATE monitor_domain_settings SET reference = ?1, pending = ?2, pending_at = ?3,
             last_checked_at = ?3, dns_read = 1 WHERE org_id = 1 AND monitor_id = ?4",
                params![reference, pending, NOW, id],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let (_, state) = fixture.request(session(1), Method::GET, &path, Value::Null).await;
    assert_eq!(
        state["settings"]["change"],
        json!({"id": NOW, "before": prior, "after": updated})
    );
    let bearer = format!("Bearer {BEARER}");
    let token = Request::builder().header(header::AUTHORIZATION, &bearer);
    let (status, state) = fixture.request(token, Method::GET, &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(state["can_configure"], true);
    let token = Request::builder().header(header::AUTHORIZATION, bearer);
    let mut without_csrf = session(1);
    without_csrf.headers_mut().unwrap().remove(CSRF_HEADER);
    for builder in [session(2), session(3), token, without_csrf] {
        let (status, _) = fixture
            .request(builder, Method::POST, &accept, confirmation.clone())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, stale) = fixture
        .request(session(1), Method::POST, &accept, json!({"change_id": NOW - 1}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(stale["code"], "settings_changed");

    for _ in 0..2 {
        let builder = session(1).header("idempotency-key", "accept-fixture-change");
        let (status, _) = fixture
            .request(builder, Method::POST, &accept, confirmation.clone())
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    let (_, state) = fixture.request(session(1), Method::GET, &path, Value::Null).await;
    assert_eq!(state["settings"]["reference"], updated);
    assert_eq!(state["settings"]["change"], Value::Null);
    let (status, _) = fixture.request(session(1), Method::POST, &accept, confirmation).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let accepted: i64 = fixture
        .store
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT count(*) FROM audit_event WHERE org_id = 1 AND actor_kind = 'account' AND actor_id = 1
             AND resource = 'monitor' AND resource_id = ?1 AND action = 'accepted'",
                [id],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(accepted, 1);
}
