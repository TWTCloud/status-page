use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::{Extension, Router};
use futures_util::stream;
use rusqlite::params;
use serde_json::{json, Value};
use status_page::collector_contract::AgentAuthorization;
use status_page::crypto::Key;
use status_page::http::admin::access::Access;
use status_page::http::admin::identity::Identity;
use status_page::http::admin::{
    self, credential_digest, csrf_token, AdminState, OrgRequest, SessionRequest, SESSION_COOKIE,
};
use status_page::platform_control::PlatformControl;
use status_page::settings::SettingsSource;
use status_page::store::collectors::CollectorStore;
use status_page::store::Store;
use std::convert::Infallible;
use std::sync::Arc;
use tokio::sync::oneshot;
use tower::ServiceExt;

const NOW: i64 = 1_800_000_000;
const ORIGIN: &str = "https://example.test";
const USERS: &str = "/api/v1/platform/users";
const RIGHTS: &str = "/api/v1/platform/users/1/rights";
const STATUS: &str = "/api/v1/platform/users/2/status";
const INVITATIONS: &str = "/api/v1/platform/users/invitations";
const TOKEN: &str = "fixture-user-two-api-token";
const COLLECTOR_TOKEN: &str = "fixture-user-two-collector-token";

fn cookie(id: i64) -> String {
    format!("fixture-session-{id}")
}

struct Fixture {
    _directory: tempfile::TempDir,
    store: Store,
    app: Router,
}

impl Fixture {
    async fn new(second_admin: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("data")).await.unwrap();
        store
            .write(move |tx| {
                for (id, admin, reauthenticated_at) in [
                    (1, true, Some(NOW)),
                    (2, second_admin, Some(NOW)),
                    (3, false, Some(NOW)),
                    (4, true, Some(NOW - 301)),
                ] {
                    tx.execute(
                        "INSERT INTO account (id, email, password_hash, platform_admin, created_at, email_verified_at)
                     VALUES (?1, ?2, '', ?3, ?4, ?4)",
                        params![id, format!("user{id}@example.test"), admin, NOW],
                    )?;
                    tx.execute(
                        "INSERT INTO account_session
                         (account_id, token_hash, authenticated_at, created_at, last_seen_at, reauthenticated_at)
                     VALUES (?1, ?2, ?3, ?3, ?3, ?4)",
                        params![id, credential_digest(&cookie(id)), NOW, reauthenticated_at],
                    )?;
                }
                tx.execute_batch(
                    "INSERT INTO membership VALUES (1, 1, 'owner', 1), (1, 2, 'viewer', 1), (1, 3, 'viewer', 1);
                 UPDATE account SET can_create_organisations = 1 WHERE id = 2;",
                )?;
                tx.execute(
                    "INSERT INTO api_token (org_id, hash, name, scope, issued_by, created_at)
                 VALUES (1, ?1, 'Example read token', 'read', 2, ?2)",
                    params![credential_digest(TOKEN), NOW],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let settings_key = key.clone();
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), ORIGIN.parse().unwrap())
            .with_clock(|| NOW);
        state.identity = Arc::new(Identity::new(store.clone(), key, Vec::new()));
        state.access = Arc::new(Access::new(store.clone()));
        let guards = Router::new()
            .route(
                "/fixture/session",
                get(|_: SessionRequest| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/fixture/organisation",
                get(|_: OrgRequest| async { StatusCode::NO_CONTENT }),
            )
            .with_state(state.clone());
        let (platform, mut changes) =
            PlatformControl::new(SettingsSource::default(), store.clone(), settings_key.clone());
        let settings_store = store.clone();
        tokio::spawn(async move {
            while let Some(mut change) = changes.recv().await {
                let saved = change.commit(&settings_store, &settings_key).await;
                let _ = change.reply.send(saved);
            }
        });
        Self {
            _directory: directory,
            store,
            app: admin::router(state).merge(guards).layer(Extension(platform)),
        }
    }

    async fn form(&self, path: &str, id: i64, fields: &str) -> Response {
        let cookie = cookie(id);
        let fields = format!("csrf_token={}&{fields}", csrf_token(&cookie).expose());
        self.app
            .clone()
            .oneshot(
                Request::post(path)
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(fields))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn request(&self, method: Method, path: &str, id: i64, data: Option<Value>) -> Response {
        let cookie = cookie(id);
        self.app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
                    .header(header::ORIGIN, ORIGIN)
                    .header("x-csrf-token", csrf_token(&cookie).expose())
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(data.map_or_else(Body::empty, |data| Body::from(data.to_string())))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn token_status(&self) -> StatusCode {
        self.app
            .clone()
            .oneshot(
                Request::get("/fixture/organisation")
                    .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                    .header("x-organisation", "default")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
    }

    async fn audit(&self) -> Vec<(i64, String, i64, String)> {
        self.store
            .read(|conn| {
                let mut query = conn
                    .prepare("SELECT actor_id, resource, resource_id, action FROM platform_audit_event ORDER BY id")?;
                let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .await
            .unwrap()
    }
}

async fn body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap()
}

fn rights(admin: bool, create: bool) -> Value {
    json!({"platform_admin": admin, "can_create_organisations": create})
}

async fn page(response: Response) -> String {
    String::from_utf8(to_bytes(response.into_body(), 256 * 1024).await.unwrap().to_vec()).unwrap()
}

#[tokio::test]
async fn an_administrator_chooses_what_sensitive_actions_ask_for() {
    const SETTINGS: &str = "/platform/settings";
    const SAVE: &str = "/platform/settings/confirmation";
    const OTHER: &str = "/api/v1/platform/users/3/rights";
    let fixture = Fixture::new(false).await;
    let shown = page(fixture.request(Method::GET, SETTINGS, 1, None).await).await;
    assert!(shown.contains("<option value=\"password\" selected>"), "{shown}");

    // User 3 is not an administrator, and session 4 confirmed more than five minutes ago.
    assert_eq!(fixture.form(SAVE, 3, "mode=none").await.status(), StatusCode::FORBIDDEN);
    let stale = fixture.form(SAVE, 4, "mode=none").await;
    assert_eq!(stale.status(), StatusCode::FORBIDDEN);
    let refused = page(stale).await;
    assert!(
        refused.contains("href=\"/app/account/reauthenticate?return_to=/platform/settings\""),
        "{refused}"
    );
    assert_eq!(
        fixture.form(SAVE, 1, "mode=sometimes").await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );

    let saved = fixture.form(SAVE, 1, "mode=none").await;
    assert_eq!(saved.status(), StatusCode::OK);
    assert!(page(saved).await.contains("<option value=\"none\" selected>"));
    let change = fixture.request(Method::PUT, OTHER, 4, Some(rights(false, true))).await;
    assert_eq!(change.status(), StatusCode::OK);

    // A new rule ends the confirmations given under the old one.
    assert_eq!(
        fixture.form(SAVE, 1, "mode=password_and_code").await.status(),
        StatusCode::OK
    );
    for id in [1, 4] {
        let refused = fixture
            .request(Method::PUT, OTHER, id, Some(rights(false, false)))
            .await;
        assert_eq!(body(refused).await["code"], "reauthentication_required");
    }
}

#[tokio::test]
async fn a_saved_relay_password_stays_with_its_relay() {
    const SMTP: &str = "/api/v1/platform/settings/smtp";
    const TEST: &str = "/api/v1/platform/settings/smtp/test";
    let fixture = Fixture::new(false).await;
    let relay = |revision: &Value, changes: Value| {
        let mut form = json!({
            "revision": revision, "host": "127.0.0.1", "port": "2525", "tls": "starttls",
            "from": "status@example.org", "username": "relay", "recipient": "owner@example.org"
        });
        form.as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        Some(form)
    };
    let read = body(fixture.request(Method::GET, "/api/v1/platform/settings", 1, None).await).await;
    let first = relay(&read["revision"], json!({"password": "fixture-password"}));
    let saved = fixture.request(Method::PUT, SMTP, 1, first).await;
    assert_eq!(saved.status(), StatusCode::OK);
    let revision = body(saved).await["revision"].clone();

    for change in [
        json!({"host": "127.0.0.2"}),
        json!({"port": "2526"}),
        json!({"tls": "implicit"}),
        json!({"username": "other"}),
    ] {
        for (method, path) in [(Method::PUT, SMTP), (Method::POST, TEST)] {
            let refused = fixture.request(method, path, 1, relay(&revision, change.clone())).await;
            assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY, "{path} {change}");
        }
    }
    let kept = fixture
        .request(
            Method::PUT,
            SMTP,
            1,
            relay(&revision, json!({"from": "alerts@example.org"})),
        )
        .await;
    assert_eq!(kept.status(), StatusCode::OK);
    let kept = body(kept).await;
    assert_eq!(kept["smtp"]["password_set"], true);
    let moved = json!({"host": "127.0.0.2", "password": "fixture-other"});
    let moved = fixture
        .request(Method::PUT, SMTP, 1, relay(&kept["revision"], moved))
        .await;
    assert_eq!(moved.status(), StatusCode::OK);
}

#[tokio::test]
async fn the_console_only_offers_the_telegram_service() {
    const CONNECTION: &str = "/api/v1/platform/settings/connection";
    let fixture = Fixture::new(false).await;
    let mut revision =
        body(fixture.request(Method::GET, "/api/v1/platform/settings", 1, None).await).await["revision"].clone();
    for (address, status) in [
        ("https://telegram.example.org", StatusCode::UNPROCESSABLE_ENTITY),
        ("https://api.telegram.org", StatusCode::OK),
        ("https://api.telegram.org.example.org", StatusCode::UNPROCESSABLE_ENTITY),
        ("", StatusCode::OK),
    ] {
        let form = json!({"revision": revision, "telegram_api": address});
        let response = fixture.request(Method::PUT, CONNECTION, 1, Some(form)).await;
        assert_eq!(response.status(), status, "{address}");
        if status == StatusCode::OK {
            revision = body(response).await["revision"].clone();
        }
    }
}

#[tokio::test]
async fn an_administrator_revoked_while_the_form_is_sent_cannot_change_the_rule() {
    let fixture = Fixture::new(false).await;
    let cookie = cookie(1);
    let fields = format!("csrf_token={}&mode=none", csrf_token(&cookie).expose());
    let (reading, read) = oneshot::channel();
    let (release, released) = oneshot::channel::<()>();
    let body = Body::from_stream(stream::once(async move {
        reading.send(()).unwrap();
        released.await.unwrap();
        Ok::<_, Infallible>(fields)
    }));
    let request = Request::post("/platform/settings/confirmation")
        .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(body)
        .unwrap();
    let pending = tokio::spawn(fixture.app.clone().oneshot(request));
    read.await.unwrap();
    fixture
        .store
        .write(|tx| {
            tx.execute("UPDATE account SET platform_admin = 0 WHERE id = 1", [])?;
            Ok(())
        })
        .await
        .unwrap();
    release.send(()).unwrap();
    assert_eq!(pending.await.unwrap().unwrap().status(), StatusCode::FORBIDDEN);
    let stored: i64 = fixture
        .store
        .read(|db| {
            Ok(db.query_row(
                "SELECT COUNT(*) FROM setting WHERE key = 'sensitive_confirmation'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(stored, 0);
}

#[tokio::test]
async fn platform_users_are_session_admin_only_and_rights_require_recent_reauthentication() {
    let fixture = Fixture::new(false).await;
    for id in [2, 3] {
        for (method, path, input) in [
            (Method::GET, USERS, None),
            (
                Method::POST,
                INVITATIONS,
                Some(json!({"email": "invited@example.test"})),
            ),
            (Method::PUT, RIGHTS, Some(rights(true, true))),
            (Method::PUT, STATUS, Some(json!({"enabled": false}))),
        ] {
            assert_eq!(
                fixture.request(method, path, id, input).await.status(),
                StatusCode::FORBIDDEN
            );
        }
    }
    let stale = fixture
        .request(Method::PUT, RIGHTS, 4, Some(rights(false, false)))
        .await;
    assert_eq!(stale.status(), StatusCode::FORBIDDEN);
    assert_eq!(body(stale).await["code"], "reauthentication_required");

    let without_csrf = fixture
        .app
        .clone()
        .oneshot(
            Request::put(RIGHTS)
                .header(header::COOKIE, format!("{SESSION_COOKIE}={}", cookie(1)))
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(rights(false, false).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(without_csrf.status(), StatusCode::FORBIDDEN);
    assert!(fixture.audit().await.is_empty());
}

#[tokio::test]
async fn concurrent_demotions_preserve_one_active_admin_and_ignore_disabled_admins() {
    let fixture = Fixture::new(true).await;
    fixture
        .store
        .write(|tx| {
            tx.execute("UPDATE account SET disabled_at = ?1 WHERE id = 4", [NOW])?;
            Ok(())
        })
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        fixture.request(Method::PUT, RIGHTS, 1, Some(rights(false, true))),
        fixture.request(
            Method::PUT,
            "/api/v1/platform/users/2/rights",
            2,
            Some(rights(false, true))
        ),
    );
    let mut statuses = [a.status(), b.status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    let refused = if a.status() == StatusCode::CONFLICT { a } else { b };
    assert_eq!(body(refused).await["code"], "last_platform_admin");
    let events = fixture.audit().await;
    assert_eq!(
        events
            .iter()
            .filter(|event| event.3 == "platform_admin_revoked")
            .count(),
        1
    );

    let last = fixture
        .store
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT id FROM account WHERE platform_admin = 1 AND disabled_at IS NULL",
                [],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    let response = fixture
        .request(
            Method::PUT,
            &format!("{USERS}/{last}/status"),
            last,
            Some(json!({"enabled": false})),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(body(response).await["code"], "cannot_disable_self");
}

#[tokio::test]
async fn disable_revokes_credentials_and_reactivation_keeps_rights_without_reviving_credentials() {
    let fixture = Fixture::new(true).await;
    let collector_digest = credential_digest(COLLECTOR_TOKEN);
    fixture
        .store
        .write(move |tx| {
            tx.execute(
            "INSERT INTO location (id, name, kind, region) VALUES (10, 'Example collector', 'agent', 'test-region')",
            [],
        )?;
            tx.execute(
                "INSERT INTO platform_agent_token (collector_id, hash, issued_by, created_at) VALUES (10, ?1, 2, ?2)",
                params![collector_digest, NOW],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let collectors = CollectorStore::new(fixture.store.clone(), Key::from_bytes(&[7; 32]));
    assert!(collectors.authorize(collector_digest, NOW).await.is_ok());
    assert_eq!(fixture.token_status().await, StatusCode::NO_CONTENT);
    assert_eq!(
        fixture.request(Method::GET, "/fixture/session", 2, None).await.status(),
        StatusCode::NO_CONTENT
    );
    for (enabled, status) in [(false, "disabled"), (true, "active")] {
        let response = fixture
            .request(Method::PUT, STATUS, 1, Some(json!({"enabled": enabled})))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let user = body(response).await;
        assert_eq!(user["status"], status);
        assert_eq!(user["rights"], rights(true, true));
        assert_eq!(user["organisations"][0]["role"], "viewer");
        assert_eq!(fixture.token_status().await, StatusCode::UNAUTHORIZED);
        assert!(collectors.authorize(collector_digest, NOW).await.is_err());
        assert_eq!(
            fixture.request(Method::GET, "/fixture/session", 2, None).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        fixture.audit().await,
        [
            (1, "account".into(), 2, "disabled".into()),
            (1, "account".into(), 2, "reactivated".into()),
        ]
    );
}

#[tokio::test]
async fn invitation_is_listed_without_membership_or_code_and_grants_are_audited() {
    let fixture = Fixture::new(false).await;
    let input = json!({"email": " Invited@Example.Test "});
    let invitation = fixture.request(Method::POST, INVITATIONS, 1, Some(input.clone())).await;
    assert_eq!(invitation.status(), StatusCode::CREATED);
    assert_eq!(invitation.headers()[header::CACHE_CONTROL], "no-store");
    let delivered = body(invitation).await;
    assert_eq!(delivered["email"], "invited@example.test");
    assert!(delivered["code"].as_str().is_some_and(|code| !code.is_empty()));
    assert_eq!(
        fixture
            .request(Method::POST, INVITATIONS, 1, Some(input))
            .await
            .status(),
        StatusCode::CONFLICT
    );

    let first = body(fixture.request(Method::GET, &format!("{USERS}?limit=1"), 1, None).await).await;
    assert_eq!(
        first["items"],
        json!([{
            "email": "invited@example.test", "id": null, "status": "pending", "rights": rights(false, false),
            "organisations": [], "groups": []
        }])
    );
    let cursor = first["next_cursor"].as_i64().unwrap();
    let next = body(
        fixture
            .request(Method::GET, &format!("{USERS}?cursor={cursor}"), 1, None)
            .await,
    )
    .await;
    assert_eq!(next["items"][0]["email"], "user1@example.test");

    let path = "/api/v1/platform/users/3/rights";
    let change = fixture.request(Method::PUT, path, 1, Some(rights(true, true))).await;
    assert_eq!(change.status(), StatusCode::OK);
    assert_eq!(body(change).await["rights"], rights(true, true));
    assert_eq!(
        fixture.request(Method::GET, USERS, 3, None).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        fixture
            .request(Method::PUT, path, 1, Some(rights(false, false)))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        fixture.request(Method::GET, USERS, 3, None).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        fixture.audit().await,
        [
            (1, "invitation".into(), 1, "created".into()),
            (1, "account".into(), 3, "platform_admin_granted".into()),
            (1, "account".into(), 3, "create_organisations_granted".into()),
            (1, "account".into(), 3, "platform_admin_revoked".into()),
            (1, "account".into(), 3, "create_organisations_revoked".into()),
        ]
    );
}
