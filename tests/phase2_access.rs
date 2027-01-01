use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::{Extension, Router};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rusqlite::{params, Transaction};
use serde_json::{json, Value};
use std::io::Write;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;
use twt_status::crypto::{Key, Secret};
use twt_status::engine::Registry;
use twt_status::error::Result;
use twt_status::http::admin::access::{accept_invitation, Access};
use twt_status::http::admin::contract::{
    AccessLookup, AccountMail, AdapterFuture, Confirmation, IdentityLookup, MailKind, MailQueue, Role, SessionIdentity,
};
use twt_status::http::admin::{
    credential_digest, csrf_token, AdminState, ApiProblem, Locale, OrgRequest, Permission, Permissions, SESSION_COOKIE,
};
use twt_status::http::{router_with_admin, AppState};
use twt_status::probe::ProbeCtx;
use twt_status::store::{OrgScope, Store, StoreSink};
use url::Url;

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;
const DEFAULT: OrgScope = OrgScope { org_id: 1 };
const OTHER: OrgScope = OrgScope { org_id: 2 };
const ORIGIN: &str = "https://example.com";

fn session_cookie(account: i64) -> String {
    format!("fixture-session-{account}")
}

struct Identity;

impl IdentityLookup for Identity {
    fn session(&self, digest: [u8; 32], now: i64) -> AdapterFuture<'_, Option<SessionIdentity>> {
        Box::pin(async move {
            let identity = (1..=7)
                .find(|id| credential_digest(&session_cookie(*id)) == digest)
                .map(|account_id| SessionIdentity {
                    account_id,
                    locale: if account_id == 1 { Locale::Fr } else { Locale::En },
                    time_zone: "UTC".into(),
                    platform_admin: false,
                    verified_email: (account_id != 7).then(|| Secret::new(email(account_id))),
                    confirmation: Default::default(),
                    reauthenticated_at: (account_id != 5).then_some(now),
                });
            Ok(identity)
        })
    }

    fn pre_session(&self, _: [u8; 32], _: i64) -> AdapterFuture<'_, bool> {
        Box::pin(async { Ok(false) })
    }
}

fn email(account: i64) -> String {
    format!("member{account}@example.com")
}

#[derive(Default)]
struct Mail(Mutex<Vec<Secret>>);

impl MailQueue for Mail {
    fn enqueue(&self, tx: &Transaction<'_>, mail: AccountMail<'_>) -> Result<i64> {
        assert_eq!(mail.kind, MailKind::Invitation);
        assert_eq!(mail.expires_at - mail.created_at, 7 * DAY);
        tx.execute(
            "INSERT INTO mail_job (org_id, kind, payload, created_at, expires_at, next_attempt_at)
             VALUES (?1, 'invitation', X'01', ?2, ?3, ?2)",
            params![mail.scope.unwrap().org_id, mail.created_at, mail.expires_at],
        )?;
        self.0.lock().unwrap().push(mail.code.clone());
        Ok(tx.last_insert_rowid())
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    access: Arc<Access>,
    mail: Arc<Mail>,
    now: Arc<AtomicI64>,
    app: Router,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        store
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO organization VALUES (2, 'other', 'Other', 1, NULL);
                     INSERT INTO organization VALUES (3, 'foreign', 'Foreign', 1, NULL);
                     INSERT INTO monitor
                       (id, org_id, name, active, location_id, kind, spec, interval, retry_interval,
                        max_retries, timeout, resend_interval, upside_down, expiry_notification)
                     VALUES (1, 1, 'Daily backup', 1, 1, 'push', '{}', 60, 30, 0, 10, 0, 0, 0),
                            (2, 1, 'Daily report', 1, 1, 'push', '{}', 60, 30, 0, 10, 0, 0, 0),
                            (3, 2, 'Other report', 1, 1, 'push', '{}', 60, 30, 0, 10, 0, 0, 0);",
                )?;
                for id in 1..=7 {
                    tx.execute(
                        "INSERT INTO account (id, email, password_hash, created_at, email_verified_at)
                         VALUES (?1, ?2, 'fixture', ?3, ?4)",
                        params![id, email(id), NOW, (id != 7).then_some(NOW)],
                    )?;
                    let digest = credential_digest(&session_cookie(id));
                    tx.execute(
                        "INSERT INTO account_session
                           (account_id, token_hash, authenticated_at, created_at, last_seen_at, reauthenticated_at)
                         VALUES (?1, ?2, ?3, ?3, ?3, ?4)",
                        params![id, digest.as_slice(), NOW, (id != 5).then_some(NOW)],
                    )?;
                }
                tx.execute_batch(
                    "INSERT INTO membership VALUES
                       (1, 1, 'owner', 1), (1, 2, 'admin', 1), (1, 3, 'editor', 1),
                       (1, 4, 'viewer', 1), (1, 5, 'admin', 1), (2, 1, 'owner', 1),
                       (2, 6, 'admin', 1), (3, 6, 'owner', 1);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let now = Arc::new(AtomicI64::new(NOW));
        let access = Arc::new(Access::new(store.clone()));
        let mail = Arc::new(Mail::default());
        let key = Key::from_bytes(&[17; 32]);
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), Url::parse(ORIGIN).unwrap())
            .with_clock({
                let now = now.clone();
                move || now.load(Ordering::Relaxed)
            });
        state.identity = Arc::new(Identity);
        state.access = access.clone();
        state.mail_queue = mail.clone();
        let registry = Arc::new(Registry::new(
            StoreSink::new(store.clone()),
            4,
            ProbeCtx::new(key).unwrap(),
        ));
        // Mount an operational guard in the test while A3 and A4 are in flight.
        let guard = Router::new()
            .route(
                "/fixture/permissions",
                get(|request: OrgRequest| async move {
                    let actor = request.actor();
                    axum::Json(
                        [
                            Permission::Read,
                            Permission::OperateMonitors,
                            Permission::ManageMonitors,
                            Permission::ManageMaintenance,
                            Permission::ManageIncidents,
                            Permission::ManageMembers,
                            Permission::ReadTokens,
                            Permission::ManageOrganisation,
                            Permission::GrantOwner,
                            Permission::DeleteOrganisation,
                        ]
                        .map(|permission| actor.allows(permission)),
                    )
                }),
            )
            .route(
                "/fixture/read",
                get(|request: OrgRequest| async move {
                    request.actor().require(Permission::Read)?;
                    Ok::<_, ApiProblem>(StatusCode::NO_CONTENT)
                }),
            )
            .with_state(state.clone());
        let app = router_with_admin(AppState { store: store.clone() }, state)
            .merge(guard)
            .layer(Extension(registry));
        Self {
            _dir: dir,
            store,
            access,
            mail,
            now,
            app,
        }
    }

    async fn request(&self, request: Request<Body>) -> Response {
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn session(&self, account: i64, slug: &str, method: Method, path: &str, body: Value) -> Response {
        let cookie = session_cookie(account);
        self.request(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
                .header(header::ORIGIN, ORIGIN)
                .header("x-csrf-token", csrf_token(&cookie).expose())
                .header("x-organisation", slug)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
    }

    async fn bearer(&self, token: &str, slug: Option<&str>, method: Method, path: &str, body: Value) -> Response {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(slug) = slug {
            request = request.header("x-organisation", slug);
        }
        self.request(request.body(Body::from(body.to_string())).unwrap()).await
    }

    async fn browser(&self, account: i64, method: Method, path: &str, fields: &[(&str, &str)], csrf: bool) -> Response {
        let cookie = session_cookie(account);
        let mut form = fields.to_vec();
        let token = csrf_token(&cookie);
        if csrf {
            form.push(("csrf_token", token.expose()));
        }
        self.request(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
                .header(header::ORIGIN, ORIGIN)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(serde_urlencoded::to_string(form).unwrap()))
                .unwrap(),
        )
        .await
    }

    async fn issue(&self, scope: &str, extras: Value) -> (i64, String) {
        let mut body = json!({"name": "Fixture key", "scope": scope});
        body.as_object_mut()
            .unwrap()
            .extend(extras.as_object().unwrap().clone());
        let response = self.session(1, "default", Method::POST, "/api/v1/tokens", body).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let body = json_body(response).await;
        (body["id"].as_i64().unwrap(), body["secret"].as_str().unwrap().into())
    }

    async fn confirm_owner_session(&self) {
        self.store
            .write(|tx| {
                tx.execute(
                    "UPDATE account_session SET reauthenticated_at = ?1 WHERE account_id = 1",
                    [NOW],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn set_role(&self, target: i64, role: Role) {
        assert_eq!(
            self.session(
                1,
                "default",
                Method::PATCH,
                &format!("/api/v1/members/{target}"),
                json!({"role": role}),
            )
            .await
            .status(),
            StatusCode::OK,
        );
    }

    async fn invite(&self, account_id: i64) -> Secret {
        let response = self
            .session(
                1,
                "default",
                Method::POST,
                "/api/v1/invitations",
                json!({"email": email(account_id), "role": "viewer"}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let code = self.mail.0.lock().unwrap().last().unwrap().clone();
        assert!(!body_text(response).await.contains(code.expose()));
        code
    }

    async fn accept(&self, account: i64, claimed_email: String, code: Secret, now: i64) -> bool {
        self.store
            .write(move |tx| {
                accept_invitation(
                    tx,
                    account,
                    &Secret::new(claimed_email),
                    credential_digest(code.expose()),
                    now,
                )
            })
            .await
            .unwrap()
    }
}

async fn body_text(response: Response) -> String {
    String::from_utf8(to_bytes(response.into_body(), 128 * 1024).await.unwrap().to_vec()).unwrap()
}

async fn json_body(response: Response) -> Value {
    serde_json::from_str(&body_text(response).await).unwrap()
}

#[tokio::test]
async fn cannot_drop_last_owner_concurrently() {
    let f = Fixture::new().await;
    f.set_role(2, Role::Owner).await;
    let (a, b) = tokio::join!(
        f.session(
            1,
            "default",
            Method::PATCH,
            "/api/v1/members/1",
            json!({"role": "admin"})
        ),
        f.session(2, "default", Method::DELETE, "/api/v1/members/2", Value::Null),
    );
    let statuses = [a.status(), b.status()];
    assert_eq!(statuses.iter().filter(|s| s.is_success()).count(), 1);
    assert!(statuses.contains(&StatusCode::CONFLICT));
    let owners = f
        .store
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT count(*) FROM membership WHERE org_id = 1 AND role = 'owner'",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(owners, 1);
    let response = f
        .session(
            5,
            "default",
            Method::PATCH,
            "/api/v1/members/3",
            json!({"role": "owner"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn invite_requires_matching_verified_address() {
    let f = Fixture::new().await;
    let code = f.invite(6).await;
    assert!(!f.accept(4, email(6), code.clone(), NOW).await);
    assert!(!f.accept(6, email(7), code.clone(), NOW).await);
    assert!(
        f.accept(6, email(6).to_ascii_uppercase(), code.clone(), NOW + 7 * DAY - 1)
            .await
    );
    assert!(!f.accept(6, email(6), code, NOW + 7 * DAY - 1).await);
    assert_eq!(
        f.access
            .membership(6, "default", NOW)
            .await
            .unwrap()
            .unwrap()
            .permissions,
        Role::Viewer.permissions()
    );
    let unverified = f.invite(7).await;
    assert!(!f.accept(7, email(7), unverified.clone(), NOW + 1).await);
    f.store
        .write(|tx| {
            tx.execute("UPDATE account SET email_verified_at = ?1 WHERE id = 7", [NOW])?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(!f.accept(7, email(7), unverified, NOW + 7 * DAY).await);
}

#[tokio::test]
async fn org_selection_is_membership_scoped() {
    let f = Fixture::new().await;
    let path = "/app/organisations";
    let select = |slug| {
        let f = &f;
        async move { f.browser(1, Method::POST, path, &[("slug", slug)], true).await }
    };
    let list = f.browser(1, Method::GET, path, &[], false).await;
    assert_eq!(list.status(), StatusCode::OK);
    let html = body_text(list).await;
    assert!(html.contains("Default") && html.contains("Other") && !html.contains("Foreign"));
    assert_eq!(
        f.browser(1, Method::POST, path, &[("slug", "default")], false)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let foreign = select("foreign").await;
    let missing = select("absent").await;
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_text(foreign).await, body_text(missing).await);
    assert_eq!(select("other").await.headers()[header::LOCATION], "/app/o/other");
    assert_eq!(select("default").await.headers()[header::LOCATION], "/app/o/default");
    let other_tab = f.browser(1, Method::GET, "/app/o/other/settings", &[], false).await;
    let default_tab = f.browser(1, Method::GET, "/app/o/default/settings", &[], false).await;
    assert_eq!(other_tab.status(), StatusCode::OK);
    assert_eq!(default_tab.status(), StatusCode::OK);
    assert!(body_text(other_tab).await.contains("value=\"Other\""));
    assert!(body_text(default_tab).await.contains("value=\"Default\""));
}

#[tokio::test]
async fn bearer_scope_and_binding_are_enforced() {
    let f = Fixture::new().await;
    let (read_id, read) = f.issue("read", json!({"expires_at": NOW + 1})).await;
    let (_, admin) = f.issue("admin", json!({})).await;
    let (push_id, push) = f.issue("push", json!({"monitor_id": 1})).await;
    let legacy = format!("sp_{}", "a".repeat(43));
    let legacy_hash = credential_digest(&legacy);
    f.store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO api_token (org_id, hash, name, scope, monitor_id) VALUES (1, ?1, 'Imported', 'push', 2)",
                [legacy_hash.as_slice()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let headers = |id| format!("/api/v1/monitors/{id}/heartbeats");
    assert_eq!(
        f.bearer(&push, None, Method::GET, "/api/v1/tokens", Value::Null)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    // Without a running monitor task, the ingest adapter rejects an authorised grant downstream.
    assert_eq!(
        f.bearer(&push, None, Method::POST, &headers(2), json!({}))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        f.bearer(&push, None, Method::POST, &headers(3), json!({}))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        f.bearer(&push, None, Method::POST, &headers(999), json!({}))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    for (token, monitor) in [(&push, 1), (&legacy, 2)] {
        let result = f
            .bearer(
                token,
                None,
                Method::POST,
                &headers(monitor),
                json!({"ping_ms": "invalid"}),
            )
            .await;
        assert!(matches!(
            result.status(),
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
        ));
    }
    assert_eq!(
        f.bearer(&read, None, Method::GET, "/fixture/read", Value::Null)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    for slug in ["other", "absent"] {
        assert_eq!(
            f.bearer(&read, Some(slug), Method::GET, "/fixture/read", Value::Null)
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    f.now.store(NOW + 1, Ordering::Relaxed);
    assert_eq!(
        f.bearer(&read, None, Method::GET, "/fixture/read", Value::Null)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        f.bearer(&admin, None, Method::GET, "/api/v1/members", Value::Null)
            .await
            .status(),
        StatusCode::OK
    );
    for (method, path, body) in [
        (
            Method::POST,
            "/api/v1/tokens",
            json!({"name": "Forbidden", "scope": "read"}),
        ),
        (Method::DELETE, "/api/v1/organisation", json!({"confirm": "Default"})),
        (Method::PATCH, "/api/v1/members/4", json!({"role": "owner"})),
        (Method::DELETE, "/api/v1/members/1", Value::Null),
    ] {
        assert_eq!(
            f.bearer(&admin, None, method, path, body).await.status(),
            StatusCode::FORBIDDEN
        );
    }
    let foreign = f
        .bearer(&admin, None, Method::DELETE, "/api/v1/members/6", Value::Null)
        .await;
    let missing = f
        .bearer(&admin, None, Method::DELETE, "/api/v1/members/99", Value::Null)
        .await;
    assert_eq!(foreign.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_text(foreign).await, body_text(missing).await);
    f.set_role(2, Role::Owner).await;
    assert_eq!(
        f.session(
            1,
            "default",
            Method::PATCH,
            "/api/v1/members/1",
            json!({"role": "editor"})
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        f.bearer(&admin, None, Method::GET, "/api/v1/members", Value::Null)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.bearer(&admin, None, Method::GET, "/fixture/read", Value::Null)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        f.bearer(&push, None, Method::POST, &headers(1), json!({}))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        f.session(
            2,
            "default",
            Method::DELETE,
            &format!("/api/v1/tokens/{push_id}"),
            Value::Null
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        f.session(
            2,
            "default",
            Method::DELETE,
            &format!("/api/v1/tokens/{read_id}"),
            Value::Null
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        f.session(
            2,
            "default",
            Method::PATCH,
            "/api/v1/members/1",
            json!({"role": "admin"})
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        f.bearer(&push, None, Method::POST, &headers(1), json!({}))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(f.access.bearer(credential_digest(&read), NOW).await.unwrap().is_none());
    let import = |token: &str| {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        write!(
            file,
            "{}",
            json!({"monitors": [
                {"name": "Imported heartbeat", "kind": {"type": "push"}, "token": token}
            ]})
        )
        .unwrap();
        file
    };
    let key = Key::from_bytes(&[17; 32]);
    let first = format!("sp_{}", "b".repeat(43));
    let replacement = format!("sp_{}", "c".repeat(43));
    twt_status::import::import(&f.store, &key, import(&first).path())
        .await
        .unwrap();
    let identity = f.access.bearer(credential_digest(&first), NOW).await.unwrap().unwrap();
    assert!(identity.issuer_permissions.is_none());
    assert_eq!(
        f.session(
            2,
            "default",
            Method::DELETE,
            &format!("/api/v1/tokens/{}", identity.id),
            Value::Null
        )
        .await
        .status(),
        StatusCode::NO_CONTENT,
    );
    twt_status::import::import(&f.store, &key, import(&replacement).path())
        .await
        .unwrap();
    assert!(f.access.bearer(credential_digest(&first), NOW).await.unwrap().is_none());
    assert!(f
        .access
        .bearer(credential_digest(&replacement), NOW)
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn write_scope_matches_editor() {
    let f = Fixture::new().await;
    let (_, token) = f.issue("write", json!({})).await;
    let path = "/fixture/permissions";
    let editor = f.session(3, "default", Method::GET, path, Value::Null).await;
    let bearer = f.bearer(&token, None, Method::GET, path, Value::Null).await;
    let expected = json!([true, true, false, true, true, false, false, false, false, false]);
    assert_eq!(json_body(editor).await, expected);
    assert_eq!(json_body(bearer).await, expected);
    for path in ["/api/v1/members", "/api/v1/tokens", "/api/v1/organisation"] {
        assert_eq!(
            f.bearer(&token, None, Method::GET, path, Value::Null).await.status(),
            StatusCode::FORBIDDEN
        );
    }
}

#[tokio::test]
async fn audit_screen_names_every_action_and_its_author() {
    let f = Fixture::new().await;
    // The stores write their own codes, so a new one is found here without a list to update.
    let quoted = |source: &'static str, families: &'static [&'static str]| {
        source.split('"').filter(move |text| {
            families.iter().any(|family| text.starts_with(family))
                && text.bytes().all(|b| b.is_ascii_lowercase() || b"._".contains(&b))
        })
    };
    let mut codes: Vec<_> = [
        include_str!("../src/store/pages/repo.rs"),
        include_str!("../src/store/pages/domains.rs"),
        include_str!("../src/store/pages/subscribers.rs"),
        include_str!("../src/store/incidents/repo.rs"),
        include_str!("../src/store/incidents/automation.rs"),
    ]
    .into_iter()
    .flat_map(|source| quoted(source, &["page.", "incident.", "maintenance."]))
    .collect();
    codes.sort_unstable();
    codes.dedup();
    assert!(codes.len() > 20, "{codes:?}");
    let (token, _) = f.issue("read", json!({})).await;
    let written = codes.clone();
    f.store
        .write(move |tx| {
            for code in written {
                tx.execute(
                    "INSERT INTO audit_event (org_id, actor_kind, actor_id, resource, resource_id, action, occurred_at)
                     VALUES (1, 'account', 2, 'incident', 1, ?1, ?2)",
                    params![code, NOW],
                )?;
            }
            tx.execute(
                "INSERT INTO audit_event (org_id, actor_kind, actor_id, resource, resource_id, action, occurred_at)
                 VALUES (1, 'token', ?1, 'monitor', 1, 'paused', ?2), (1, 'account', 99, 'page', 1, 'page.delete', ?2),
                        (1, 'token', 99, 'monitor', 1, 'resumed', ?2)",
                params![token, NOW],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let page = body_text(f.browser(1, Method::GET, "/app/o/default/audit", &[], false).await).await;
    assert!(!page.contains("Inconnu"), "a code has no label among {codes:?}");
    assert_eq!(page.matches("member2@example.com").count(), codes.len());
    for text in [
        "member1@example.com",
        "Jeton · Fixture key",
        "Compte supprimé",
        "Jeton supprimé",
        "Publication d’une annonce",
    ] {
        assert!(page.contains(text), "{text}");
    }
    // An announcement is stored as an incident and shown as maintenance.
    let (_, announcement) = page.split_once("Publication d’une annonce").unwrap();
    let (announcement, _) = announcement.split_once("</tr>").unwrap();
    assert!(
        announcement.contains("Maintenance") && !announcement.contains("Incident"),
        "{announcement}"
    );
}

#[tokio::test]
async fn audit_author_names_require_the_matching_permission_and_organisation() {
    let f = Fixture::new().await;
    let (token, _) = f.issue("read", json!({"name": "Audit test key"})).await;
    let foreign = f
        .session(
            1,
            "other",
            Method::POST,
            "/api/v1/tokens",
            json!({"name": "Other organisation key", "scope": "read"}),
        )
        .await;
    assert_eq!(foreign.status(), StatusCode::CREATED);
    let foreign_token = json_body(foreign).await["id"].as_i64().unwrap();
    let detail = json!({"kind": "role_assigned", "before": "viewer", "after": "editor"});
    let detail_json = detail.to_string();
    f.store
        .write(move |tx| {
            for (account, extra) in [
                (3, None),
                (4, Some(Permission::ManageMembers)),
                (5, Some(Permission::ReadTokens)),
            ] {
                let permissions =
                    Permissions::from_permissions([Permission::Read, Permission::ReadAudit].into_iter().chain(extra));
                let name = format!("Audit reader {account}");
                let id: i64 = tx.query_row(
                    "INSERT INTO organization_role (org_id, name, name_key, permissions)
                     VALUES (1, ?1, ?1, ?2) RETURNING id",
                    params![name, permissions.mask()],
                    |row| row.get(0),
                )?;
                tx.execute(
                    "UPDATE membership SET role = ?1 WHERE org_id = 1 AND account_id = ?2",
                    params![format!("role-{id}"), account],
                )?;
            }
            // A historical event can refer to an account no longer in this organisation.
            tx.execute(
                "INSERT INTO audit_event (org_id, actor_kind, actor_id, resource, resource_id, action, occurred_at, detail)
                 VALUES (1, 'account', 2, 'membership', 3, 'updated', ?3, ?4),
                        (1, 'token', ?1, 'monitor', 1, 'paused', ?3, NULL),
                        (1, 'account', 6, 'monitor', 1, 'resumed', ?3, NULL),
                        (1, 'token', ?2, 'monitor', 1, 'resumed', ?3, NULL),
                        (1, 'automation', 0, 'incident', 1, 'incident.publish.automatic', ?3, NULL)",
                params![token, foreign_token, NOW, detail_json],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let baseline = f.session(1, "default", Method::GET, "/api/v1/audit", Value::Null).await;
    assert_eq!(baseline.status(), StatusCode::OK);
    let baseline = json_body(baseline).await;
    assert!(baseline["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry.get("actor_name").is_none()));
    for (account, accounts_visible, tokens_visible) in
        [(1, true, true), (3, false, false), (4, true, false), (5, false, true)]
    {
        let response = f
            .session(
                account,
                "default",
                Method::GET,
                "/api/v1/audit?include_actor_names=true",
                Value::Null,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut audit = json_body(response).await;
        let entries = audit["items"].as_array_mut().unwrap();
        assert_eq!(entries.len(), 6);
        for entry in entries {
            let expected = match (
                entry["actor_kind"].as_str().unwrap(),
                entry["actor_id"].as_i64().unwrap(),
            ) {
                ("account", 1) if accounts_visible => Some(email(1)),
                ("account", 2) if accounts_visible => Some(email(2)),
                ("token", id) if id == token && tokens_visible => Some("Audit test key".into()),
                _ => None,
            };
            assert_eq!(entry.get("actor_name"), expected.map(Value::String).as_ref());
            if entry["resource"] == "membership" {
                assert_eq!(entry["detail"], detail);
            }
            entry.as_object_mut().unwrap().remove("actor_name");
        }
        assert_eq!(audit, baseline, "only the optional author name should differ");

        let page = f
            .browser(account, Method::GET, "/app/o/default/audit", &[], false)
            .await;
        assert_eq!(page.status(), StatusCode::OK);
        let page = body_text(page).await;
        assert_eq!(page.contains(&email(2)), accounts_visible);
        assert_eq!(page.contains("Audit test key"), tokens_visible);
        assert!(!page.contains(&email(6)) && !page.contains("Other organisation key"));
        if !accounts_visible {
            assert!(page.contains("Account no. 2"));
        }
        if !tokens_visible {
            assert!(page.contains(&format!("Token no. {token}")));
        }
    }
}

#[tokio::test]
async fn audit_retention_is_configurable() {
    let f = Fixture::new().await;
    let path = "/api/v1/organisation";
    let initial = f.session(1, "default", Method::GET, path, Value::Null).await;
    let initial = json_body(initial).await;
    assert_eq!(initial["audit_retention_days"], 365);
    assert_eq!(initial["time_zone"], "UTC");
    f.store
        .write(|tx| {
            for org in [DEFAULT, OTHER] {
                for days in [365, 366, 45, 10] {
                    tx.execute(
                        "INSERT INTO audit_event (org_id, actor_kind, actor_id, resource, action, occurred_at)
                     VALUES (?1, 'account', 1, 'organisation', 'updated', ?2)",
                        params![org.org_id, NOW - days * DAY],
                    )?;
                }
            }
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(f.access.prune_audit(DEFAULT, NOW).await.unwrap(), 1);
    let updated = f
        .session(
            1,
            "default",
            Method::PATCH,
            path,
            json!({"audit_retention_days": 30, "time_zone": "Europe/Paris"}),
        )
        .await;
    assert_eq!(updated.status(), StatusCode::OK);
    assert_eq!(json_body(updated).await["time_zone"], "Europe/Paris");
    assert_eq!(f.access.prune_audit(DEFAULT, NOW).await.unwrap(), 2);
    assert_eq!(f.access.prune_audit(OTHER, NOW).await.unwrap(), 1);
    let a = json_body(f.session(1, "default", Method::GET, "/api/v1/audit", Value::Null).await).await;
    let b = json_body(f.session(1, "other", Method::GET, "/api/v1/audit", Value::Null).await).await;
    assert_eq!(a["items"].as_array().unwrap().len(), 2);
    assert_eq!(b["items"].as_array().unwrap().len(), 3);
    let first = json_body(
        f.session(1, "default", Method::GET, "/api/v1/audit?limit=1", Value::Null)
            .await,
    )
    .await;
    let cursor = first["next_cursor"].as_str().unwrap();
    let next = format!("/api/v1/audit?limit=1&cursor={cursor}");
    assert_eq!(
        f.session(1, "default", Method::GET, &next, Value::Null).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        f.session(1, "other", Method::GET, &next, Value::Null).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn token_issuance_checks_the_current_session_and_confirmation() {
    let f = Fixture::new().await;
    let issue = || {
        f.session(
            1,
            "default",
            Method::POST,
            "/api/v1/tokens",
            json!({"name": "Fixture key", "scope": "read"}),
        )
    };

    // The test identity adapter still supplies the earlier confirmation.
    f.store.write(|tx| Confirmation::Code.save(tx, 1, NOW)).await.unwrap();
    let response = issue().await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(json_body(response).await["code"], "reauthentication_required");

    f.store
        .write(|tx| Confirmation::Nothing.save(tx, 1, NOW))
        .await
        .unwrap();
    assert_eq!(issue().await.status(), StatusCode::CREATED);

    let digest = credential_digest(&session_cookie(1));
    f.store
        .write(move |tx| {
            tx.execute(
                "UPDATE account_session SET revoked_at = ?2 WHERE token_hash = ?1",
                params![digest, NOW],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(issue().await.status(), StatusCode::UNAUTHORIZED);
    let count = f
        .store
        .read(|conn| Ok(conn.query_row("SELECT count(*) FROM api_token", [], |row| row.get::<_, i64>(0))?))
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn issued_secret_is_only_returned_once() {
    let f = Fixture::new().await;
    let request = |name| {
        let cookie = session_cookie(1);
        Request::post("/api/v1/tokens")
            .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
            .header(header::ORIGIN, ORIGIN)
            .header("x-csrf-token", csrf_token(&cookie).expose())
            .header("x-organisation", "default")
            .header("idempotency-key", "fixture-once")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"name": name, "scope": "read"}).to_string()))
            .unwrap()
    };
    let (a, b) = tokio::join!(f.request(request("Fixture")), f.request(request("Fixture")));
    let (issued, replay) = if a.status().is_success() { (a, b) } else { (b, a) };
    assert_eq!(issued.status(), StatusCode::CREATED);
    assert_eq!(issued.headers()[header::CACHE_CONTROL], "no-store");
    let issued = json_body(issued).await;
    let secret = issued["secret"].as_str().unwrap();
    assert_eq!(
        URL_SAFE_NO_PAD
            .decode(secret.strip_prefix("sp_").unwrap())
            .unwrap()
            .len(),
        32
    );
    assert_eq!(replay.status(), StatusCode::CONFLICT);
    assert_eq!(json_body(replay).await["code"], "already_issued");
    let conflict = f.request(request("Changed")).await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert_eq!(json_body(conflict).await["code"], "idempotency_conflict");
    let digest = credential_digest(secret);
    f.store
        .read(move |conn| {
            let stored: Vec<u8> =
                conn.query_row("SELECT hash FROM api_token WHERE org_id = 1", [], |row| row.get(0))?;
            assert_eq!(stored, digest);
            let count: i64 = conn.query_row(
                "SELECT count(*) FROM idempotency_record WHERE org_id = 1
            AND response_json IS NULL AND one_time = 1",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(count, 1);
            Ok(())
        })
        .await
        .unwrap();
    for path in ["/api/v1/tokens", "/api/v1/audit"] {
        let response = f.session(1, "default", Method::GET, path, Value::Null).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        assert!(!body.contains(secret) && !body.contains("fixture-once"));
    }
    let stale = f
        .session(
            5,
            "default",
            Method::POST,
            "/api/v1/tokens",
            json!({"name": "Denied", "scope": "read"}),
        )
        .await;
    assert_eq!(stale.status(), StatusCode::FORBIDDEN);
    assert_eq!(json_body(stale).await["code"], "reauthentication_required");
    let form = [
        ("name", "Browser fixture"),
        ("scope", "read"),
        ("expires_on", ""),
        ("request_key", "fixture-form-once"),
    ];
    let path = "/app/o/default/tokens";
    let issued = f.browser(1, Method::POST, path, &form, true).await;
    assert_eq!(issued.status(), StatusCode::CREATED);
    assert_eq!(issued.headers()[header::CACHE_CONTROL], "no-store");
    let issued = body_text(issued).await;
    let (_, tail) = issued.split_once("<code>").unwrap();
    let (secret, _) = tail.split_once("</code>").unwrap();
    assert!(secret.starts_with("sp_"));
    let replay = f.browser(1, Method::POST, path, &form, true).await;
    assert_eq!(replay.status(), StatusCode::CONFLICT);
    assert!(!body_text(replay).await.contains(secret));
    let listing = f.browser(1, Method::GET, path, &[], false).await;
    let listing = body_text(listing).await;
    let stale = body_text(f.browser(5, Method::GET, path, &[], false).await).await;
    assert!(stale.contains("href=\"/app/account/reauthenticate?return_to=/app/o/default/tokens\""));
    assert!(listing.contains("Jetons d’API") && listing.contains("Browser fixture"));
    assert!(!listing.contains(secret));
}

#[tokio::test]
async fn removals_ask_for_confirmation() {
    let f = Fixture::new().await;
    f.invite(6).await;
    let (token, _) = f.issue("read", json!({})).await;
    for (path, forms) in [
        (
            "/app/o/default/members",
            vec!["/members/2/remove".to_owned(), "/invitations/1/revoke".to_owned()],
        ),
        ("/app/o/default/tokens", vec![format!("/tokens/{token}/revoke")]),
    ] {
        let html = body_text(f.browser(1, Method::GET, path, &[], false).await).await;
        for form in forms {
            let (before, _) = html
                .split_once(&format!("action=\"/app/o/default{form}\""))
                .expect(&form);
            assert!(
                before.rfind("<details") > before.rfind("</details>"),
                "{form} runs on one click"
            );
        }
    }
}

/// The control carries the error and points to its message.
fn assert_marked(page: &str, control: &str, field: &str, message: &str) {
    let (_, tag) = page.split_once(&format!("id=\"{control}\"")).expect(control);
    let (tag, _) = tag.split_once('>').unwrap();
    assert!(
        tag.contains(&format!("aria-invalid=\"true\" aria-describedby=\"{field}-error\"")),
        "{control}: {tag}"
    );
    assert!(
        page.contains(&format!(
            "<small class=\"field-error\" id=\"{field}-error\">{message}</small>"
        )),
        "{message}"
    );
    assert_eq!(page.matches("aria-invalid").count(), 1, "only {control} is at fault");
}

#[tokio::test]
async fn refused_access_forms_keep_their_values_and_mark_the_field() {
    let f = Fixture::new().await;
    f.confirm_owner_session().await;
    f.invite(6).await;
    let owner = email(1);
    let pending = email(6);
    let settings = |changed: (&'static str, &'static str)| {
        [
            ("name", "Renamed"),
            ("slug", "renamed"),
            ("time_zone", "Europe/Paris"),
            ("audit_retention_days", "45"),
            ("default_channel_id", ""),
        ]
        .map(|field| if field.0 == changed.0 { changed } else { field })
        .to_vec()
    };
    for (path, fields, status, control, field, message, kept) in [
        (
            "/invitations",
            vec![("email", "not-an-address"), ("role", "editor")],
            StatusCode::UNPROCESSABLE_ENTITY,
            "invite-email",
            "email",
            "Saisissez une adresse e-mail valide.",
            vec!["value=\"not-an-address\"", "<option value=\"editor\" selected>"],
        ),
        (
            "/invitations",
            vec![("email", owner.as_str()), ("role", "admin")],
            StatusCode::CONFLICT,
            "invite-email",
            "email",
            "Cette adresse appartient déjà à un membre.",
            vec!["<option value=\"admin\" selected>"],
        ),
        (
            "/invitations",
            vec![("email", pending.as_str()), ("role", "viewer")],
            StatusCode::CONFLICT,
            "invite-email",
            "email",
            "Une invitation est déjà en attente pour cette adresse.",
            vec!["value=\"member6@example.com\""],
        ),
        (
            "/members/role",
            vec![("account_id", "1"), ("role", "viewer")],
            StatusCode::CONFLICT,
            "member-account",
            "account_id",
            "Attribuez le rôle de propriétaire à un autre membre avant de retirer celui-ci.",
            vec!["<option value=\"1\" selected>", "<option value=\"viewer\" selected>"],
        ),
        (
            "/settings",
            settings(("time_zone", "Mars/Olympus")),
            StatusCode::UNPROCESSABLE_ENTITY,
            "org-zone",
            "time_zone",
            "Choisissez un fuseau horaire dans la liste, par exemple Europe/Paris.",
            vec!["value=\"Mars/Olympus\"", "value=\"Renamed\"", "value=\"45\""],
        ),
        (
            "/settings",
            settings(("audit_retention_days", "many")),
            StatusCode::UNPROCESSABLE_ENTITY,
            "org-audit",
            "audit_retention_days",
            "Saisissez un nombre entier de jours, 1 au minimum.",
            vec!["value=\"many\"", "value=\"renamed\"", "<option value=\"\" selected>"],
        ),
        (
            "/settings",
            settings(("slug", "other")),
            StatusCode::CONFLICT,
            "org-slug",
            "slug",
            "Cet identifiant d’URL est déjà utilisé.",
            vec!["value=\"other\"", "value=\"Renamed\""],
        ),
        (
            "/settings/delete",
            vec![("confirm", "Wrong name")],
            StatusCode::UNPROCESSABLE_ENTITY,
            "org-confirm",
            "confirm",
            "Saisissez le nom exact de l’organisation.",
            vec!["value=\"Wrong name\"", "<details open>"],
        ),
    ] {
        let response = f
            .browser(1, Method::POST, &format!("/app/o/default{path}"), &fields, true)
            .await;
        assert_eq!(response.status(), status, "{path} {fields:?}");
        let page = body_text(response).await;
        assert_marked(&page, control, field, message);
        for value in kept {
            assert!(page.contains(value), "{path} loses {value}");
        }
    }
}

#[tokio::test]
async fn invitations_stop_at_the_email_quota_of_the_organisation() {
    let f = Fixture::new().await;
    f.store
        .write(|tx| {
            tx.execute(
                r#"INSERT INTO setting (key, value) VALUES ('quota.organisation.1', '{"max_emails_per_day":1}')"#,
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    f.invite(6).await;
    for (path, body) in [
        (
            "/api/v1/invitations",
            json!({"email": "new@example.com", "role": "viewer"}),
        ),
        ("/api/v1/invitations/1/resend", Value::Null),
    ] {
        let response = f.session(1, "default", Method::POST, path, body).await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY, "{path}");
        let error = json_body(response).await["errors"][0].clone();
        assert_eq!(error, json!({"field": "quota", "code": "emails_reached"}));
    }
    assert_eq!(f.mail.0.lock().unwrap().len(), 1);

    let message = "Votre organisation a envoyé tous les e-mails autorisés pour aujourd’hui. Réessayez demain.";
    let fields = [("email", "new@example.com"), ("role", "viewer")];
    let page = f
        .browser(1, Method::POST, "/app/o/default/invitations", &fields, true)
        .await;
    assert_eq!(page.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let page = body_text(page).await;
    assert_marked(&page, "invite-email", "email", message);
    assert!(page.contains("value=\"new@example.com\""));
    let page = f
        .browser(1, Method::POST, "/app/o/default/invitations/1/resend", &[], true)
        .await;
    assert_eq!(page.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body_text(page).await.contains(message));
}

#[tokio::test]
async fn access_changes_are_confirmed() {
    let f = Fixture::new().await;
    let (token, _) = f.issue("read", json!({})).await;
    for (path, fields, next, message) in [
        (
            "/invitations".to_owned(),
            vec![("email", "new@example.com"), ("role", "viewer")],
            "/app/o/default/members?notice=invited",
            "L’invitation a été créée.",
        ),
        (
            "/invitations/1/resend".to_owned(),
            vec![],
            "/app/o/default/members?notice=resent",
            "L’e-mail d’invitation est de nouveau en cours d’envoi.",
        ),
        (
            "/invitations/1/revoke".to_owned(),
            vec![],
            "/app/o/default/members?notice=invitation_revoked",
            "L’invitation a été révoquée.",
        ),
        (
            "/members/role".to_owned(),
            vec![("account_id", "3"), ("role", "viewer")],
            "/app/o/default/members?notice=role_changed",
            "Le rôle a été modifié.",
        ),
        (
            "/members/3/remove".to_owned(),
            vec![],
            "/app/o/default/members?notice=member_removed",
            "Le membre a été retiré.",
        ),
        (
            format!("/tokens/{token}/revoke"),
            vec![],
            "/app/o/default/tokens?notice=token_revoked",
            "Le jeton a été révoqué.",
        ),
        (
            "/settings".to_owned(),
            vec![
                ("name", "Renamed"),
                ("slug", "renamed"),
                ("time_zone", "Europe/Paris"),
                ("audit_retention_days", "45"),
                ("default_channel_id", ""),
            ],
            "/app/o/renamed/settings?notice=saved",
            "Les paramètres ont été enregistrés.",
        ),
    ] {
        let done = f
            .browser(1, Method::POST, &format!("/app/o/default{path}"), &fields, true)
            .await;
        assert_eq!(done.status(), StatusCode::SEE_OTHER, "{path}");
        assert_eq!(done.headers()[header::LOCATION], next, "{path}");
        let page = body_text(f.browser(1, Method::GET, next, &[], false).await).await;
        assert!(
            page.contains(&format!("<p class=\"callout\" role=\"status\">{message}")),
            "{path} is not confirmed"
        );
    }
}

#[tokio::test]
async fn browsers_read_errors_as_pages_and_api_clients_as_problems() {
    let f = Fixture::new().await;
    let open = |account: Option<i64>, path: &str, accept: &str| {
        let mut request = Request::get(path)
            .header(header::ACCEPT, accept)
            .header(header::ACCEPT_LANGUAGE, "en");
        if let Some(account) = account {
            request = request.header(header::COOKIE, format!("{SESSION_COOKIE}={}", session_cookie(account)));
        }
        f.request(request.body(Body::empty()).unwrap())
    };
    let html = "text/html,application/xhtml+xml,*/*;q=0.8";
    // Account 1 reads French while its browser asks for English.
    for (account, path, status, title, link) in [
        (
            None,
            "/app/o/default/members",
            StatusCode::UNAUTHORIZED,
            "Sign in to continue",
            "/app/sign-in",
        ),
        (
            Some(4),
            "/app/o/default/members",
            StatusCode::FORBIDDEN,
            "Action not allowed",
            "/app/organisations",
        ),
        (
            Some(1),
            "/app/o/default/unknown",
            StatusCode::NOT_FOUND,
            "Page not found",
            "/app/organisations",
        ),
        (
            Some(1),
            "/app/o/default/monitors/999",
            StatusCode::NOT_FOUND,
            "Page introuvable",
            "/app/organisations",
        ),
        (
            Some(1),
            "/app/o/default/members?access_token=fixture",
            StatusCode::BAD_REQUEST,
            "Invalid request",
            "/app/organisations",
        ),
    ] {
        let page = open(account, path, html).await;
        assert_eq!(page.status(), status, "{path}");
        assert_eq!(page.headers()[header::CONTENT_TYPE], "text/html; charset=utf-8");
        assert_eq!(page.headers()[header::CACHE_CONTROL], "no-store");
        let body = body_text(page).await;
        assert!(body.contains(&format!("<h1>{title}</h1>")), "{path}: {body}");
        assert!(
            body.contains(&format!("class=\"btn primary\" href=\"{link}\"")),
            "{path}"
        );

        let problem = open(account, path, "*/*").await;
        assert_eq!(problem.status(), status, "{path}");
        assert_eq!(problem.headers()[header::CONTENT_TYPE], "application/problem+json");
    }
    let api = open(None, "/api/v1/tokens", html).await;
    assert_eq!(api.headers()[header::CONTENT_TYPE], "application/problem+json");
    for (account, destination) in [(None, "/app/sign-in"), (Some(1), "/app/organisations")] {
        let home = open(account, "/app", html).await;
        assert_eq!(home.status(), StatusCode::SEE_OTHER);
        assert_eq!(home.headers()[header::LOCATION], destination);
    }
}

#[tokio::test]
async fn token_form_limits_expiry_to_four_digit_civil_years() {
    let f = Fixture::new().await;
    let path = "/app/o/default/tokens";
    for (date, key) in [
        ("10000-01-01", "plain-out-of-range"),
        ("+10000-01-01", "signed-out-of-range"),
    ] {
        let response = f
            .browser(
                1,
                Method::POST,
                path,
                &[
                    ("name", key),
                    ("scope", "read"),
                    ("expires_on", date),
                    ("request_key", key),
                ],
                true,
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY, "{date}");
        let page = body_text(response).await;
        assert_marked(&page, "token-expiry", "expires_at", "Choisissez une date future.");
        assert!(page.contains(&format!("value=\"{key}\"")), "the name is kept");
    }

    let response = f
        .browser(
            1,
            Method::POST,
            path,
            &[
                ("name", "Final day"),
                ("scope", "read"),
                ("expires_on", "9999-12-31"),
                ("request_key", "final-day"),
            ],
            true,
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn token_api_limits_expiry_to_the_last_civil_second_in_utc() {
    let f = Fixture::new().await;
    let response = f
        .session(
            1,
            "default",
            Method::POST,
            "/api/v1/tokens",
            json!({"name": "Beyond final second", "scope": "read", "expires_at": 253_402_300_800_i64}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        json_body(response).await["errors"],
        json!([{"field": "expires_at", "code": "invalid"}])
    );

    let (id, _) = f.issue("read", json!({"expires_at": 253_402_300_799_i64})).await;
    let listing = f
        .session(1, "default", Method::GET, "/api/v1/tokens", Value::Null)
        .await;
    assert_eq!(listing.status(), StatusCode::OK);
    let listing = json_body(listing).await;
    assert_eq!(listing["items"][0]["id"], id);
    assert_eq!(listing["items"][0]["expires_at"], 253_402_300_799_i64);
}

#[tokio::test]
async fn legacy_token_expiry_still_authenticates_and_the_list_keeps_its_row() {
    let f = Fixture::new().await;
    let token = "fixture-legacy-expiry";
    f.store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO api_token (org_id, hash, name, scope, expires_at, issued_by, created_at)
                 VALUES (1, ?1, 'Legacy expiry', 'read', 8210266876799, 1, ?2)",
                params![credential_digest(token).as_slice(), NOW],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        f.bearer(token, None, Method::GET, "/fixture/read", Value::Null)
            .await
            .status(),
        StatusCode::NO_CONTENT,
    );
    let listing = f.browser(1, Method::GET, "/app/o/default/tokens", &[], false).await;
    assert_eq!(listing.status(), StatusCode::OK);
    let listing = body_text(listing).await;
    let row = listing
        .split_once("Legacy expiry")
        .unwrap()
        .1
        .split_once("</tr>")
        .unwrap()
        .0;
    assert!(row.contains("Expiration</span>Inconnue</td>"), "{row}");
}

#[tokio::test]
async fn query_credentials_are_refused() {
    let f = Fixture::new().await;
    let (_, admin) = f.issue("admin", json!({})).await;
    let value = "fixture-secret-in-query";
    for key in ["token", "%61ccess_token", "code", "Password", "secret"] {
        let api = format!("/api/v1/tokens?{key}={value}");
        let web = format!("/app/o/default/tokens?{key}={value}");
        let push = format!("/api/v1/monitors/1/heartbeats?{key}={value}");
        for response in [
            f.bearer(&admin, None, Method::GET, &api, Value::Null).await,
            f.browser(1, Method::GET, &web, &[], false).await,
            f.bearer(&admin, None, Method::POST, &push, json!({})).await,
        ] {
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert!(!body_text(response).await.contains(value));
        }
    }
}

#[tokio::test]
async fn warnings_are_told_only_to_those_who_can_act_on_them() {
    let f = Fixture::new().await;
    f.store
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO status_page
                   (id, org_id, slug, lifecycle, visibility, title, description, locale, footer_links)
                   VALUES (1, 1, 'main', 'published', 'public', 'Main', '', 'en', '[]'),
                          (2, 2, 'other', 'published', 'public', 'Other', '', 'en', '[]');
                 INSERT INTO incident
                   (org_id, page_id, name, impact, status, automatic, created_at, updated_at, published_at)
                   VALUES (1, 1, 'Published', 'minor', 'investigating', 0, 1, 1, 1),
                          (1, 1, 'Draft', 'minor', 'investigating', 0, 1, 1, NULL),
                          (2, 2, 'Elsewhere', 'minor', 'investigating', 0, 1, 1, 1);
                 INSERT INTO user_group (id, name, name_key, created_at) VALUES (1, 'Support', 'support', 1);
                 INSERT INTO user_group_member (group_id, account_id, created_at) VALUES (1, 2, 1), (1, 7, 1);
                 INSERT INTO user_group_role (group_id, org_id, role, created_at) VALUES (1, 1, 'viewer', 1);",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let read = |account, path| f.session(account, "default", Method::GET, path, Value::Null);

    let deletion = "/api/v1/organisation/deletion";
    // Account 2 is also a direct member: it counts once.
    assert_eq!(
        json_body(read(1, deletion).await).await,
        json!({"monitors": 2, "pages": 1, "members": 6, "incidents": 2})
    );
    for account in [2, 3, 4] {
        assert_eq!(read(account, deletion).await.status(), StatusCode::FORBIDDEN);
    }

    let delivery = "/api/v1/invitations/delivery";
    // The fixture has no mail server. The answer says so and nothing else.
    assert_eq!(json_body(read(2, delivery).await).await, json!({"email": false}));
    for account in [3, 4] {
        assert_eq!(read(account, delivery).await.status(), StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn organisation_deletion_requires_the_current_session_confirmation() {
    let f = Fixture::new().await;
    f.store
        .write(|tx| twt_status::http::admin::contract::Confirmation::Code.save(tx, 1, NOW))
        .await
        .unwrap();
    let path = "/api/v1/organisation";
    let refusal = f
        .session(1, "default", Method::DELETE, path, json!({"confirm": "Default"}))
        .await;
    assert_eq!(refusal.status(), StatusCode::FORBIDDEN);
    assert_eq!(json_body(refusal).await["code"], "reauthentication_required");
    let settings = f.session(1, "default", Method::GET, path, Value::Null).await;
    assert_eq!(settings.status(), StatusCode::OK);
    assert_eq!(json_body(settings).await["name"], "Default");
}

#[tokio::test]
async fn deleting_org_preserves_other_memberships() {
    let f = Fixture::new().await;
    f.confirm_owner_session().await;
    f.invite(7).await;
    f.issue("read", json!({})).await;
    f.store
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO notification (id, org_id, name, kind, config)
               VALUES (1, 1, 'Ops', 'email', X'01'), (2, 2, 'Ops', 'email', X'01');
             INSERT INTO notification_outbox
               (org_id, notification_id, payload, created_at, next_attempt_at)
               VALUES (1, 1, '{}', 1, 1), (2, 2, '{}', 1, 1);
             UPDATE account_session SET preferred_org_id = 1 WHERE account_id = 1;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let path = "/api/v1/organisation";
    let input = json!({"confirm": "Default"});
    assert_eq!(
        f.session(2, "default", Method::DELETE, path, input.clone())
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    f.set_role(5, Role::Owner).await;
    let revoked = f.session(5, "default", Method::DELETE, path, input.clone()).await;
    assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        f.session(1, "default", Method::DELETE, path, input).await.status(),
        StatusCode::NO_CONTENT
    );
    f.store
        .read(|conn| {
            let orgs: i64 = conn.query_row("SELECT count(*) FROM organization WHERE id = 1", [], |r| r.get(0))?;
            assert_eq!(orgs, 0);
            for table in [
                "monitor",
                "membership",
                "mail_job",
                "notification_outbox",
                "invitation",
                "api_token",
            ] {
                let count: i64 =
                    conn.query_row(&format!("SELECT count(*) FROM {table} WHERE org_id = 1"), [], |r| {
                        r.get(0)
                    })?;
                assert_eq!(count, 0, "{table}");
            }
            let other: i64 = conn.query_row("SELECT count(*) FROM notification_outbox WHERE org_id = 2", [], |r| {
                r.get(0)
            })?;
            assert_eq!(other, 1);
            let pref: Option<i64> = conn.query_row(
                "SELECT preferred_org_id FROM account_session WHERE account_id = 1",
                [],
                |r| r.get(0),
            )?;
            assert!(pref.is_none());
            Ok(())
        })
        .await
        .unwrap();
    assert!(f.access.membership(1, "default", NOW).await.unwrap().is_none());
    assert_eq!(
        f.access.membership(1, "other", NOW).await.unwrap().unwrap().permissions,
        Role::Owner.permissions()
    );
}
