//! Quotas and suspension, seen from the platform and from an organisation. The sign-up itself is
//! tested next to its code, because only the runtime can declare a mail relay.

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use rusqlite::params;
use serde_json::{json, Value};
use status_page::crypto::Key;
use status_page::http::admin::access::Access;
use status_page::http::admin::identity::Identity;
use status_page::http::admin::{
    credential_digest, csrf_token, AdminState, CSRF_HEADER, ORGANISATION_HEADER, SESSION_COOKIE,
};
use status_page::http::{router_with_phase3, AppState};
use status_page::phase3::Phase3;
use status_page::store::collectors::CollectorStore;
use status_page::store::Store;
use std::sync::Arc;
use tower::ServiceExt;

const NOW: i64 = 1_800_000_000;
const ORIGIN: &str = "https://example.test";
const ORGANISATIONS: &str = "/api/v1/platform/organisations";
const SIGN_UP: &str = "/api/v1/platform/sign-up";
const TARGET_POLICY: &str = "/api/v1/platform/target-policy";
const MONITORS: &str = "/api/v1/monitors";
const PAGES: &str = "/api/v1/pages";
const COLLECTORS: &str = "/api/v1/collectors";

const TOKEN: &str = "sp_hosted-fixture-token";

/// A platform administrator without any organisation.
const ADMIN: i64 = 1;
const OWNER: i64 = 2;
/// A platform administrator who confirmed their identity more than five minutes ago.
const STALE: i64 = 3;

fn cookie(account: i64) -> String {
    format!("hosted-fixture-session-{account}")
}

struct Fixture {
    _directory: tempfile::TempDir,
    store: Store,
    app: Router,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("data")).await.unwrap();
        store
            .write(|tx| {
                for id in [ADMIN, OWNER, STALE] {
                    tx.execute(
                        "INSERT INTO account (id, email, password_hash, platform_admin, created_at, email_verified_at)
                         VALUES (?1, ?2, '', ?3, ?4, ?4)",
                        params![id, format!("account{id}@example.test"), id != OWNER, NOW],
                    )?;
                    let reauthenticated_at = if id == STALE { NOW - 301 } else { NOW };
                    tx.execute(
                        "INSERT INTO account_session
                          (account_id, token_hash, authenticated_at, created_at, last_seen_at, reauthenticated_at)
                         VALUES (?1, ?2, ?3, ?3, ?3, ?4)",
                        params![id, credential_digest(&cookie(id)), NOW, reauthenticated_at],
                    )?;
                }
                tx.execute(
                    "INSERT INTO membership (org_id, account_id, role, created_at) VALUES (1, ?1, 'owner', 1)",
                    [OWNER],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let phase3 = Phase3::new(
            store.clone(),
            &key,
            ORIGIN.parse().unwrap(),
            vec![],
            None,
            Arc::new(|| NOW),
        )
        .unwrap();
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), ORIGIN.parse().unwrap())
            .with_status_admin(&phase3)
            .with_clock(|| NOW);
        state.collectors = Arc::new(CollectorStore::with_clock(store.clone(), key.clone(), || NOW));
        state.identity = Arc::new(Identity::new(store.clone(), key, vec![]));
        state.access = Arc::new(Access::new(store.clone()));
        let app = router_with_phase3(AppState { store: store.clone() }, state, &phase3);
        Self {
            _directory: directory,
            store,
            app,
        }
    }

    async fn request(&self, account: i64, method: Method, path: &str, content_type: &str, body: Body) -> Response {
        let cookie = cookie(account);
        self.app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
                    .header(header::ORIGIN, ORIGIN)
                    .header(CSRF_HEADER, csrf_token(&cookie).expose())
                    .header(ORGANISATION_HEADER, "default")
                    .header(header::CONTENT_TYPE, content_type)
                    .body(body)
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn api(&self, account: i64, method: Method, path: &str, input: Value) -> (StatusCode, Value) {
        let body = if input.is_null() {
            Body::empty()
        } else {
            Body::from(input.to_string())
        };
        let response = self.request(account, method, path, "application/json", body).await;
        let status = response.status();
        (status, serde_json::from_str(&text(response).await).unwrap_or_default())
    }

    async fn page(&self, account: i64, path: &str) -> (StatusCode, String) {
        let response = self
            .request(account, Method::GET, path, "text/plain", Body::empty())
            .await;
        (response.status(), text(response).await)
    }

    async fn token(&self, path: &str) -> StatusCode {
        let request = Request::get(path)
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .body(Body::empty())
            .unwrap();
        self.app.clone().oneshot(request).await.unwrap().status()
    }

    async fn form(&self, account: i64, path: &str, fields: &[(&str, &str)]) -> (StatusCode, String) {
        let csrf = csrf_token(&cookie(account));
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields)
            .append_pair("csrf_token", csrf.expose())
            .finish();
        let response = self
            .request(
                account,
                Method::POST,
                path,
                "application/x-www-form-urlencoded",
                body.into(),
            )
            .await;
        (response.status(), text(response).await)
    }

    async fn limit(&self, quota: Value) {
        let (status, _) = self
            .api(ADMIN, Method::PUT, &format!("{ORGANISATIONS}/1/quota"), quota)
            .await;
        assert_eq!(status, StatusCode::OK);
    }

    async fn create(&self, path: &str, input: Value) -> (StatusCode, Value) {
        let (status, body) = self.api(OWNER, Method::POST, path, input).await;
        (status, body["errors"].clone())
    }

    /// The platform events, without the ones other features may add.
    async fn events(&self) -> Vec<(String, i64, String)> {
        self.store
            .read(|conn| {
                let mut query = conn.prepare(
                    "SELECT resource, resource_id, action FROM platform_audit_event
                     WHERE resource IN ('organisation', 'sign_up', 'target_policy') ORDER BY id",
                )?;
                let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .await
            .unwrap()
    }
}

async fn text(response: Response) -> String {
    String::from_utf8(to_bytes(response.into_body(), 1024 * 1024).await.unwrap().to_vec()).unwrap()
}

fn group(name: &str) -> Value {
    json!({"name": name, "kind": {"type": "group"}})
}

fn push(name: &str, interval: u32) -> Value {
    json!({"name": name, "kind": {"type": "push"}, "interval": interval})
}

#[tokio::test]
async fn only_a_platform_administrator_who_confirmed_their_identity_sets_limits() {
    let f = Fixture::new().await;
    let path = format!("{ORGANISATIONS}/1/quota");
    let quota = json!({"max_monitors": 3, "min_interval_s": 300});
    for read in [ORGANISATIONS, SIGN_UP, TARGET_POLICY, "/platform/organisations"] {
        assert_eq!(f.page(OWNER, read).await.0, StatusCode::FORBIDDEN, "{read}");
        assert_eq!(f.page(ADMIN, read).await.0, StatusCode::OK, "{read}");
    }
    assert_eq!(
        f.api(OWNER, Method::PUT, &path, quota.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.api(STALE, Method::PUT, &path, quota.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    for refused in [json!({"max_monitor": 3}), json!({"min_interval_s": 19})] {
        assert_eq!(
            f.api(ADMIN, Method::PUT, &path, refused).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    assert!(f.events().await.is_empty());

    let (status, saved) = f.api(ADMIN, Method::PUT, &path, quota).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        saved["quota"],
        json!({
            "max_monitors": 3, "max_pages": null, "max_collectors": null, "min_interval_s": 300,
            "max_emails_per_day": null
        })
    );
    assert_eq!(f.events().await, [("organisation".into(), 1, "quota_changed".into())]);
    assert_eq!(
        f.api(ADMIN, Method::PUT, &format!("{ORGANISATIONS}/99/quota"), json!({}))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_reached_limit_is_refused_by_the_api_and_explained_by_the_screens() {
    let f = Fixture::new().await;
    f.limit(json!({"max_monitors": 1, "max_pages": 1, "max_collectors": 1, "min_interval_s": 300}))
        .await;

    let (status, errors) = f.create(MONITORS, push("Fast", 60)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        errors,
        json!([
            {"field": "interval", "code": "below_quota"},
            {"field": "retry_interval", "code": "below_quota"}
        ])
    );
    let page = |slug: &str| json!({"slug": slug, "title": "Services", "visibility": "unlisted"});
    for (path, first, second, code) in [
        (MONITORS, push("Slow", 300), group("Group"), "monitors_reached"),
        (PAGES, page("services"), page("others"), "pages_reached"),
        (
            COLLECTORS,
            json!({"name": "First"}),
            json!({"name": "Second"}),
            "collectors_reached",
        ),
    ] {
        assert_eq!(f.create(path, first).await.0, StatusCode::CREATED, "{path}");
        let (status, errors) = f.create(path, second).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{path}");
        assert_eq!(errors, json!([{"field": "quota", "code": code}]), "{path}");
    }

    let (_, detail) = f
        .api(ADMIN, Method::GET, &format!("{ORGANISATIONS}/1"), Value::Null)
        .await;
    assert_eq!(
        detail["usage"],
        json!({"monitors": 1, "pages": 1, "collectors": 1, "fastest_interval_s": 300, "emails_today": 0})
    );

    let (_, new) = f.page(OWNER, "/app/o/default/monitors/new?kind=group").await;
    assert!(!new.contains("Shortest interval"));
    let (_, new) = f.page(OWNER, "/app/o/default/monitors/new").await;
    assert!(new.contains("Shortest interval and retry interval for this organisation: 300 s."));
    let (status, refused) = f
        .form(
            OWNER,
            "/app/o/default/monitors/new",
            &[
                ("kind", "group"),
                ("display_kind", "group"),
                ("name", "Group"),
                ("location_id", "1"),
                ("active", "on"),
                ("interval", "300"),
                ("timeout", "48"),
                ("retry_interval", "300"),
                ("max_retries", "0"),
                ("resend_interval", "0"),
            ],
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(refused.contains("This organisation has reached its monitor limit."));
}

#[tokio::test]
async fn a_suspended_organisation_is_closed_to_its_members_until_it_is_resumed() {
    let f = Fixture::new().await;
    let path = format!("{ORGANISATIONS}/1/status");
    f.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO api_token (org_id, hash, name, scope, issued_by, created_at)
                 VALUES (1, ?1, 'Read', 'read', ?2, ?3)",
                params![credential_digest(TOKEN).as_slice(), OWNER, NOW],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(f.page(OWNER, PAGES).await.0, StatusCode::OK);
    assert_eq!(f.token(MONITORS).await, StatusCode::OK);
    for (suspended, expected) in [(true, StatusCode::NOT_FOUND), (false, StatusCode::OK)] {
        // Twice: the second request changes nothing and leaves no event.
        for _ in 0..2 {
            let (status, organisation) = f.api(ADMIN, Method::PUT, &path, json!({"suspended": suspended})).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(organisation["suspended"], suspended);
        }
        assert_eq!(f.page(OWNER, PAGES).await.0, expected);
        let accepted = if suspended {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::OK
        };
        assert_eq!(f.token(MONITORS).await, accepted);
    }
    assert_eq!(
        f.events().await,
        [
            ("organisation".into(), 1, "suspended".into()),
            ("organisation".into(), 1, "resumed".into())
        ]
    );
}

#[tokio::test]
async fn deleting_an_organisation_forgets_its_quota() {
    let f = Fixture::new().await;
    f.limit(json!({"max_pages": 0})).await;
    let (status, _) = f
        .api(
            OWNER,
            Method::DELETE,
            "/api/v1/organisation",
            json!({"confirm": "Default"}),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let rows: i64 = f
        .store
        .read(|conn| {
            Ok(
                conn.query_row("SELECT count(*) FROM setting WHERE key LIKE 'quota.%'", [], |row| {
                    row.get(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn sign_up_is_closed_by_default_and_needs_a_mail_relay_to_open() {
    let f = Fixture::new().await;
    let (_, settings) = f.api(ADMIN, Method::GET, SIGN_UP, Value::Null).await;
    assert_eq!(settings["open"], false);
    let quota = json!({
        "max_monitors": 5, "max_pages": 1, "max_collectors": 0, "min_interval_s": 300, "max_emails_per_day": 20
    });
    let (status, _) = f
        .api(ADMIN, Method::PUT, SIGN_UP, json!({"open": true, "quota": quota}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, saved) = f
        .api(ADMIN, Method::PUT, SIGN_UP, json!({"open": false, "quota": quota}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved, json!({"open": false, "quota": quota}));
    assert_eq!(f.events().await, [("sign_up".into(), 1, "quota_changed".into())]);
}

#[tokio::test]
async fn the_target_policy_is_off_until_an_administrator_turns_it_on() {
    let f = Fixture::new().await;
    let off = json!({"enabled": false, "denied_networks": []});
    assert_eq!(
        f.api(ADMIN, Method::GET, TARGET_POLICY, Value::Null).await,
        (StatusCode::OK, off.clone())
    );
    let on = json!({"enabled": true, "denied_networks": ["198.51.100.7", "2001:db8::1/32"]});
    for account in [OWNER, STALE] {
        let (status, _) = f.api(account, Method::PUT, TARGET_POLICY, on.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, problem) = f
        .api(
            ADMIN,
            Method::PUT,
            TARGET_POLICY,
            json!({"enabled": true, "denied_networks": ["example.com"]}),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(problem["errors"][0]["field"], "denied_networks");
    assert!(f.events().await.is_empty());

    let saved = json!({"enabled": true, "denied_networks": ["198.51.100.7/32", "2001:db8::/32"]});
    for _ in 0..2 {
        assert_eq!(
            f.api(ADMIN, Method::PUT, TARGET_POLICY, on.clone()).await,
            (StatusCode::OK, saved.clone())
        );
    }
    assert_eq!(f.api(ADMIN, Method::GET, TARGET_POLICY, Value::Null).await.1, saved);
    assert_eq!(f.api(ADMIN, Method::PUT, TARGET_POLICY, off).await.0, StatusCode::OK);
    assert_eq!(
        f.events().await,
        [
            ("target_policy".into(), 1, "enabled".into()),
            ("target_policy".into(), 1, "disabled".into())
        ]
    );
}

#[tokio::test]
async fn the_sign_up_warning_lasts_until_the_target_policy_is_on() {
    const PATH: &str = "/platform/target-policy";
    let warning = "Before opening sign-up to the Internet";
    let f = Fixture::new().await;
    let (_, page) = f.page(ADMIN, "/platform/organisations").await;
    assert!(page.contains(warning));

    let typed = [("enabled", "on"), ("denied_networks", "198.51.100.7\nexample.com")];
    let (status, refused) = f.form(ADMIN, PATH, &typed).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(refused.contains("Enter at most 64 addresses or networks"));
    assert!(refused.contains("198.51.100.7\nexample.com</textarea>"));
    assert!(refused.contains("name=\"enabled\" checked"));
    assert!(refused.contains(warning), "nothing was saved");

    let typed = [
        ("enabled", "on"),
        ("denied_networks", "198.51.100.7\r\n203.0.113.0/24\r\n"),
    ];
    assert_eq!(f.form(OWNER, PATH, &typed).await.0, StatusCode::FORBIDDEN);
    assert_eq!(f.form(ADMIN, PATH, &typed).await.0, StatusCode::SEE_OTHER);
    let (_, page) = f.page(ADMIN, "/platform/organisations").await;
    assert!(page.contains("198.51.100.7/32\n203.0.113.0/24</textarea>"));
    assert!(page.contains("name=\"enabled\" checked"));
    assert!(!page.contains(warning));
}

#[tokio::test]
async fn the_screens_show_usage_and_keep_what_was_typed() {
    let f = Fixture::new().await;
    let detail = "/platform/organisations/1";
    let (_, users) = f.page(ADMIN, "/platform/users").await;
    assert!(users.contains("href=\"/platform/organisations\""));

    let typed = [
        ("max_monitors", "4"),
        ("max_pages", ""),
        ("max_collectors", ""),
        ("min_interval_s", "5"),
        ("max_emails_per_day", ""),
    ];
    let (status, refused) = f.form(ADMIN, &format!("{detail}/quota"), &typed).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(refused.contains("Enter 20 to 86,400 seconds"));
    assert!(refused.contains("value=\"5\""));

    let saved = [
        ("max_monitors", "4"),
        ("max_pages", ""),
        ("max_collectors", ""),
        ("min_interval_s", ""),
        ("max_emails_per_day", ""),
    ];
    let (status, _) = f.form(ADMIN, &format!("{detail}/quota"), &saved).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let (_, list) = f.page(ADMIN, "/platform/organisations").await;
    assert!(list.contains("0 / 4"));
    assert!(!list.contains("name=\"open\" checked"));

    let (_, stale) = f.page(STALE, detail).await;
    assert!(stale.contains("/app/account/reauthenticate?return_to=/platform/organisations/1"));
    assert_eq!(
        f.form(ADMIN, &format!("{detail}/suspend"), &[]).await.0,
        StatusCode::SEE_OTHER
    );
    let (_, suspended) = f.page(ADMIN, detail).await;
    assert!(suspended.contains("This organisation is suspended"));
    assert_eq!(
        f.form(ADMIN, &format!("{detail}/resume"), &[]).await.0,
        StatusCode::SEE_OTHER
    );
}
