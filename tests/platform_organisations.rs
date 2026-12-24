use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use rusqlite::params;
use serde_json::{json, Value};
use status_page::crypto::Key;
use status_page::http::admin::access::Access;
use status_page::http::admin::identity::Identity;
use status_page::http::admin::{self, credential_digest, csrf_token, AdminState, CSRF_HEADER, SESSION_COOKIE};
use status_page::store::Store;
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

const NOW: i64 = 1_800_000_000;
const ORIGIN: &str = "https://status.example.test";
const CHOOSER: &str = "/app/organisations";
const NEW: &str = "/app/organisations/new";
const API: &str = "/api/v1/organisations";

struct Fixture {
    _dir: TempDir,
    store: Store,
    app: Router,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        store
            .write(|tx| {
                for id in 1..=5 {
                    tx.execute(
                        "INSERT INTO account
                           (id, email, password_hash, created_at, email_verified_at, platform_admin, can_create_organisations)
                         VALUES (?1, ?2, '', ?3, ?3, ?4, ?5)",
                        params![id, format!("account{id}@example.test"), NOW, id == 1, id == 4],
                    )?;
                    tx.execute(
                        "INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at)
                         VALUES (?1, ?2, ?3, ?3, ?3)",
                        params![id, credential_digest(&format!("session-{id}")), NOW],
                    )?;
                }
                tx.execute_batch(
                    "INSERT INTO membership VALUES (1, 2, 'owner', 1), (1, 3, 'viewer', 1), (1, 5, 'editor', 1);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let key = Key::from_bytes(&[29; 32]);
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), ORIGIN.parse().unwrap())
            .with_clock(|| NOW);
        state.identity = Arc::new(Identity::new(store.clone(), key, Vec::new()));
        state.access = Arc::new(Access::new(store.clone()));
        Self {
            _dir: dir,
            store,
            app: admin::router(state),
        }
    }

    async fn request(
        &self,
        account: i64,
        method: Method,
        path: &str,
        data: Option<(&str, String)>,
        csrf: bool,
    ) -> Response {
        let session = format!("session-{account}");
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, format!("{SESSION_COOKIE}={session}"));
        if csrf {
            request = request
                .header(header::ORIGIN, ORIGIN)
                .header(CSRF_HEADER, csrf_token(&session).expose());
        }
        let body = if let Some((content_type, body)) = data {
            request = request.header(header::CONTENT_TYPE, content_type);
            Body::from(body)
        } else {
            Body::empty()
        };
        self.app.clone().oneshot(request.body(body).unwrap()).await.unwrap()
    }

    async fn api_create(&self, account: i64, slug: &str, time_zone: &str, csrf: bool) -> Response {
        let data = json!({"name": "Operations", "slug": slug, "time_zone": time_zone}).to_string();
        self.request(account, Method::POST, API, Some(("application/json", data)), csrf)
            .await
    }
}

async fn body(response: Response) -> String {
    String::from_utf8(to_bytes(response.into_body(), 1024 * 1024).await.unwrap().to_vec()).unwrap()
}

#[tokio::test]
async fn organisation_membership_does_not_grant_creation() {
    let f = Fixture::new().await;
    for account in [2, 3, 5] {
        let chooser = f.request(account, Method::GET, CHOOSER, None, false).await;
        assert_eq!(chooser.status(), StatusCode::OK);
        let chooser = body(chooser).await;
        assert!(!chooser.contains(NEW));
        assert!(chooser.contains("contact a platform administrator"));
        assert_eq!(
            f.request(account, Method::GET, NEW, None, false).await.status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            f.api_create(account, "operations", "Europe/Paris", true).await.status(),
            StatusCode::FORBIDDEN
        );
        let data = (
            "application/x-www-form-urlencoded",
            "name=Operations&slug=operations&time_zone=UTC".into(),
        );
        assert_eq!(
            f.request(account, Method::POST, NEW, Some(data), true).await.status(),
            StatusCode::FORBIDDEN
        );
    }
    assert!(f.store.organization("operations").await.is_err());
}

#[tokio::test]
async fn a_creator_without_memberships_can_create_and_keep_ownership_after_revocation() {
    let f = Fixture::new().await;
    assert_eq!(
        f.request(4, Method::GET, "/app", None, false).await.headers()[header::LOCATION],
        CHOOSER
    );
    assert!(body(f.request(4, Method::GET, CHOOSER, None, false).await)
        .await
        .contains(NEW));
    let form = f.request(4, Method::GET, NEW, None, false).await;
    assert_eq!(form.status(), StatusCode::OK);
    assert!(body(form).await.contains("name=\"time_zone\" value=\"UTC\""));
    let data = (
        "application/x-www-form-urlencoded",
        "name=Operations&slug=operations&time_zone=Europe%2FParis".into(),
    );
    let created = f.request(4, Method::POST, NEW, Some(data), true).await;
    assert_eq!(created.status(), StatusCode::SEE_OTHER);
    assert_eq!(created.headers()[header::LOCATION], "/app/o/operations");

    f.store
        .write(|tx| {
            tx.execute("UPDATE account SET can_create_organisations = 0 WHERE id = 4", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let chooser = body(f.request(4, Method::GET, CHOOSER, None, false).await).await;
    assert!(!chooser.contains(NEW));
    assert!(chooser.contains("Operations") && chooser.contains("Owner"));
    assert_eq!(
        f.request(4, Method::GET, "/app/o/operations/settings", None, false)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        f.api_create(4, "another", "UTC", true).await.status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn platform_admin_creation_is_session_scoped_and_audited() {
    let f = Fixture::new().await;
    assert_ne!(
        f.request(1, Method::GET, "/app/o/default/settings", None, false)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        f.api_create(1, "operations", "Europe/Paris", false).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.api_create(1, "operations", "invalid-zone", true).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        f.api_create(1, "Default", "UTC", true).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let created = f.api_create(1, "operations", "Europe/Paris", true).await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let settings: Value = serde_json::from_str(&body(created).await).unwrap();
    assert_eq!(settings["time_zone"], "Europe/Paris");
    let org_id = settings["id"].as_i64().unwrap();
    assert_eq!(
        f.api_create(4, "operations", "UTC", true).await.status(),
        StatusCode::CONFLICT
    );

    f.store
        .read(move |conn| {
            let members = conn.query_row("SELECT count(*) FROM membership WHERE org_id = ?1", [org_id], |row| {
                row.get::<_, i64>(0)
            })?;
            assert_eq!(members, 1);
            let owner = conn.query_row(
                "SELECT account_id FROM membership WHERE org_id = ?1 AND role = 'owner'",
                [org_id],
                |row| row.get::<_, i64>(0),
            )?;
            assert_eq!(owner, 1);
            for (resource, resource_id) in [("organisation", org_id), ("membership", owner)] {
                let count = conn.query_row(
                    "SELECT count(*) FROM audit_event WHERE org_id = ?1 AND actor_kind = 'account' AND actor_id = 1
                 AND resource = ?2 AND resource_id = ?3 AND action = 'created' AND occurred_at = ?4",
                    params![org_id, resource, resource_id, NOW],
                    |row| row.get::<_, i64>(0),
                )?;
                assert_eq!(count, 1);
            }
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn openapi_creation_omits_organisation_scope_and_requires_session_auth() {
    let f = Fixture::new().await;
    let document = body(f.request(1, Method::GET, "/api/v1/openapi.json", None, false).await).await;
    let document: Value = serde_json::from_str(&document).unwrap();
    let operation = &document["paths"][API]["post"];
    assert_eq!(operation["security"], json!([{"sessionAuth": []}]));
    assert_eq!(
        operation["parameters"],
        json!([{"$ref": "#/components/parameters/CsrfToken"}])
    );
    assert!(operation["responses"]["201"]["content"]["application/json"].is_object());
}
