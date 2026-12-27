use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use rusqlite::params;
use serde_json::{json, Value};
use status_page::crypto::Key;
use status_page::http::admin::access::Access;
use status_page::http::admin::contract::{AccessLookup, Role};
use status_page::http::admin::identity::Identity;
use status_page::http::admin::{
    credential_digest, csrf_token, AdminState, Permission, Permissions, CSRF_HEADER, ORGANISATION_HEADER,
    SESSION_COOKIE,
};
use status_page::http::{router_with_phase3, AppState};
use status_page::phase3::Phase3;
use status_page::store::Store;
use std::sync::Arc;
use tower::ServiceExt;

const NOW: i64 = 1_800_000_000;
const ORIGIN: &str = "https://example.test";
const GROUPS: &str = "/api/v1/platform/groups";
/// A list any member may read, with no parameter.
const PAGES: &str = "/api/v1/pages";

/// Platform administrators. Account 4 confirmed its identity more than five minutes ago.
const ADMINS: [i64; 4] = [1, 2, 4, 6];

fn cookie(account: i64) -> String {
    format!("group-fixture-session-{account}")
}

fn email(account: i64) -> String {
    format!("member{account}@example.test")
}

struct Fixture {
    _directory: tempfile::TempDir,
    store: Store,
    app: Router,
}

impl Fixture {
    /// Organisation 1: owner 1, admins 2 and 4, viewer 3. Organisation 2: owner 1.
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("data")).await.unwrap();
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other workspace', 1)",
                    [],
                )?;
                for id in 1..=6 {
                    tx.execute(
                        "INSERT INTO account (id, email, password_hash, platform_admin, created_at, email_verified_at)
                         VALUES (?1, ?2, '', ?3, ?4, ?4)",
                        params![id, email(id), ADMINS.contains(&id), NOW],
                    )?;
                    let reauthenticated_at = if id == 4 { NOW - 301 } else { NOW };
                    tx.execute(
                        "INSERT INTO account_session
                          (account_id, token_hash, authenticated_at, created_at, last_seen_at, reauthenticated_at)
                         VALUES (?1, ?2, ?3, ?3, ?3, ?4)",
                        params![id, credential_digest(&cookie(id)), NOW, reauthenticated_at],
                    )?;
                }
                tx.execute_batch(
                    "INSERT INTO membership (org_id, account_id, role, created_at) VALUES
                     (1, 1, 'owner', 1), (1, 2, 'admin', 1), (1, 3, 'viewer', 1), (1, 4, 'admin', 1),
                     (2, 1, 'owner', 1);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let key = Key::from_bytes(&[7; 32]);
        let origin = ORIGIN.parse().unwrap();
        let phase3 = Phase3::new(store.clone(), &key, origin, vec![], None, Arc::new(|| NOW)).unwrap();
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), ORIGIN.parse().unwrap())
            .with_status_admin(&phase3)
            .with_clock(|| NOW);
        state.identity = Arc::new(Identity::new(store.clone(), key, vec![]));
        state.access = Arc::new(Access::new(store.clone()));
        let app = router_with_phase3(AppState { store: store.clone() }, state, &phase3);
        Self {
            _directory: directory,
            store,
            app,
        }
    }

    async fn session(&self, id: i64, scope: &str, method: Method, path: &str, input: Value) -> Response {
        let cookie = cookie(id);
        self.app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
                    .header(header::ORIGIN, ORIGIN)
                    .header(CSRF_HEADER, csrf_token(&cookie).expose())
                    .header(ORGANISATION_HEADER, scope)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(if input.is_null() {
                        Body::empty()
                    } else {
                        Body::from(input.to_string())
                    })
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn form(&self, id: i64, path: &str, fields: &[(&str, &str)]) -> Response {
        let cookie = cookie(id);
        let csrf = csrf_token(&cookie);
        let body = serde_urlencoded::to_string(
            fields
                .iter()
                .copied()
                .chain([("csrf_token", csrf.expose())])
                .collect::<Vec<_>>(),
        )
        .unwrap();
        self.app
            .clone()
            .oneshot(
                Request::post(path)
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
                    .header(header::ORIGIN, ORIGIN)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn page(&self, id: i64, path: &str) -> (StatusCode, String) {
        let response = self.session(id, "default", Method::GET, path, Value::Null).await;
        (response.status(), text(response).await)
    }

    async fn bearer(&self, token: &str) -> StatusCode {
        self.app
            .clone()
            .oneshot(
                Request::get(PAGES)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(ORGANISATION_HEADER, "default")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
    }

    async fn status(&self, id: i64, method: Method, path: &str, input: Value) -> StatusCode {
        self.session(id, "default", method, path, input).await.status()
    }

    async fn group(&self, actor: i64, name: &str) -> i64 {
        let response = self
            .session(actor, "default", Method::POST, GROUPS, json!({"name": name}))
            .await;
        body(response, StatusCode::CREATED).await["id"].as_i64().unwrap()
    }

    async fn add(&self, actor: i64, group: i64, account: i64) -> StatusCode {
        let path = format!("{GROUPS}/{group}/members/{account}");
        self.status(actor, Method::PUT, &path, Value::Null).await
    }

    async fn remove(&self, actor: i64, group: i64, account: i64) -> StatusCode {
        let path = format!("{GROUPS}/{group}/members/{account}");
        self.status(actor, Method::DELETE, &path, Value::Null).await
    }

    async fn give(&self, actor: i64, group: i64, organisation: i64, role: &str) -> StatusCode {
        let path = format!("{GROUPS}/{group}/organisations/{organisation}");
        self.status(actor, Method::PUT, &path, json!({"role": role})).await
    }

    async fn permissions(&self, account: i64, slug: &str) -> Option<Permissions> {
        Access::new(self.store.clone())
            .membership(account, slug, NOW)
            .await
            .unwrap()
            .map(|membership| membership.permissions)
    }

    /// A change of rights signs the account out; this stands for signing in again.
    async fn sign_in_again(&self, account: i64) {
        self.store
            .write(move |tx| {
                tx.execute(
                    "UPDATE account_session SET revoked_at = NULL WHERE account_id = ?1",
                    [account],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    /// Gives an account a custom role holding Manage members alone.
    async fn desk(&self, account: i64) {
        let response = self
            .session(
                1,
                "default",
                Method::POST,
                "/api/v1/roles",
                json!({"name": "Desk", "permissions": ["manage_members"]}),
            )
            .await;
        let key = body(response, StatusCode::CREATED).await["key"]
            .as_str()
            .unwrap()
            .to_owned();
        self.store
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO membership (org_id, account_id, role, created_at) VALUES (1, ?1, ?2, 1)",
                    params![account, key],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }
}

async fn text(response: Response) -> String {
    String::from_utf8(to_bytes(response.into_body(), 1024 * 1024).await.unwrap().to_vec()).unwrap()
}

async fn body(response: Response, expected: StatusCode) -> Value {
    let status = response.status();
    let text = text(response).await;
    assert_eq!(status, expected, "{text}");
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn group_roles_add_to_direct_roles_with_one_role_per_organisation() {
    let f = Fixture::new().await;
    let group = f.group(1, "Support").await;
    assert_eq!(f.add(1, group, 3).await, StatusCode::NO_CONTENT);
    assert_eq!(f.add(1, group, 5).await, StatusCode::NO_CONTENT);
    assert_eq!(f.permissions(5, "default").await, None);

    assert_eq!(f.give(1, group, 1, "viewer").await, StatusCode::NO_CONTENT);
    assert_eq!(f.permissions(5, "default").await, Some(Role::Viewer.permissions()));
    // Gaining access signs the account out, like any change of role.
    assert_eq!(
        f.status(5, Method::GET, PAGES, Value::Null).await,
        StatusCode::UNAUTHORIZED
    );
    f.sign_in_again(5).await;
    assert_eq!(f.status(5, Method::GET, PAGES, Value::Null).await, StatusCode::OK);
    let (status, chooser) = f.page(5, "/app/organisations").await;
    assert_eq!(status, StatusCode::OK);
    assert!(chooser.contains(r#"name="slug" value="default""#), "{chooser}");
    assert!(!chooser.contains(r#"name="slug" value="other""#), "{chooser}");

    assert_eq!(f.give(1, group, 1, "editor").await, StatusCode::NO_CONTENT);
    assert_eq!(f.permissions(5, "default").await, Some(Role::Editor.permissions()));
    assert_eq!(f.permissions(3, "default").await, Some(Role::Editor.permissions()));

    let detail = body(
        f.session(1, "default", Method::GET, &format!("{GROUPS}/{group}"), Value::Null)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(detail["organisations"].as_array().unwrap().len(), 1);
    assert_eq!(detail["organisations"][0]["role"], "editor");

    // The direct role stays when the group is deleted.
    assert_eq!(
        f.status(1, Method::DELETE, &format!("{GROUPS}/{group}"), Value::Null)
            .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(f.permissions(3, "default").await, Some(Role::Viewer.permissions()));
    assert_eq!(f.permissions(5, "default").await, None);
}

#[tokio::test]
async fn nobody_gives_more_through_a_group_than_they_hold() {
    let f = Fixture::new().await;
    f.desk(6).await;
    let ops = f.group(1, "Operations").await;
    assert_eq!(f.give(1, ops, 1, "editor").await, StatusCode::NO_CONTENT);
    assert_eq!(f.give(1, ops, 2, "editor").await, StatusCode::NO_CONTENT);
    assert_eq!(f.give(1, ops, 1, "owner").await, StatusCode::UNPROCESSABLE_ENTITY);

    // Account 2 administers the first organisation only.
    assert_eq!(f.give(2, ops, 2, "viewer").await, StatusCode::FORBIDDEN);
    assert_eq!(f.add(2, ops, 5).await, StatusCode::FORBIDDEN);

    // Manage members alone does not cover the Editor role, to give it or to take it away.
    assert_eq!(f.give(6, ops, 1, "viewer").await, StatusCode::FORBIDDEN);
    assert_eq!(f.add(6, ops, 6).await, StatusCode::FORBIDDEN);
    let path = format!("{GROUPS}/{ops}");
    assert_eq!(
        f.status(6, Method::DELETE, &path, Value::Null).await,
        StatusCode::FORBIDDEN
    );
    let detail = body(
        f.session(6, "default", Method::GET, &path, Value::Null).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(detail["manageable"], false);
    assert_eq!(detail["assignable"], json!([]));

    let readers = f.group(6, "Readers").await;
    assert_eq!(f.give(6, readers, 1, "admin").await, StatusCode::FORBIDDEN);
    assert_eq!(f.give(6, readers, 1, "viewer").await, StatusCode::NO_CONTENT);
    let before = f.permissions(6, "default").await;
    assert_eq!(f.add(6, readers, 6).await, StatusCode::NO_CONTENT);
    assert_eq!(f.permissions(6, "default").await, before);

    // Only platform administrators manage groups, with a recent confirmation for access changes.
    assert_eq!(
        f.status(3, Method::GET, GROUPS, Value::Null).await,
        StatusCode::FORBIDDEN
    );
    let stale = f.group(4, "Created without confirmation").await;
    assert_eq!(f.add(4, stale, 5).await, StatusCode::FORBIDDEN);
    assert_eq!(f.permissions(5, "default").await, None);
}

#[tokio::test]
async fn losing_the_last_role_revokes_sessions_and_tokens() {
    let f = Fixture::new().await;
    let group = f.group(1, "Automation").await;
    assert_eq!(f.give(1, group, 1, "admin").await, StatusCode::NO_CONTENT);
    assert_eq!(f.add(1, group, 5).await, StatusCode::NO_CONTENT);
    f.sign_in_again(5).await;
    let issued = body(
        f.session(
            5,
            "default",
            Method::POST,
            "/api/v1/tokens",
            json!({"name": "Automation", "scope": "read"}),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let token = issued["secret"].as_str().unwrap();
    assert_eq!(f.bearer(token).await, StatusCode::OK);

    assert_eq!(f.remove(1, group, 5).await, StatusCode::NO_CONTENT);
    assert_eq!(f.permissions(5, "default").await, None);
    assert_eq!(f.bearer(token).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        f.status(5, Method::GET, PAGES, Value::Null).await,
        StatusCode::UNAUTHORIZED
    );
    // Coming back does not revive what was revoked.
    assert_eq!(f.add(1, group, 5).await, StatusCode::NO_CONTENT);
    assert_eq!(f.bearer(token).await, StatusCode::UNAUTHORIZED);
    assert_eq!(f.remove(1, group, 2).await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn organisation_managers_see_groups_and_can_withdraw_them() {
    let f = Fixture::new().await;
    f.desk(6).await;
    let group = f.group(1, "Support").await;
    let custom = body(
        f.session(
            1,
            "default",
            Method::POST,
            "/api/v1/roles",
            json!({"name": "Incidents", "permissions": ["manage_incidents"]}),
        )
        .await,
        StatusCode::CREATED,
    )
    .await["key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(f.give(1, group, 1, &custom).await, StatusCode::NO_CONTENT);
    assert_eq!(f.add(1, group, 5).await, StatusCode::NO_CONTENT);
    assert_eq!(
        f.permissions(5, "default").await,
        Some(Permissions::from_permissions([
            Permission::Read,
            Permission::ManageIncidents
        ]))
    );

    let role = format!("/api/v1/roles/{custom}");
    let refused = body(
        f.session(1, "default", Method::DELETE, &role, Value::Null).await,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(refused["code"], "role_in_use");
    assert_eq!(refused["groups"], 1);

    let listed = body(
        f.session(2, "default", Method::GET, "/api/v1/groups", Value::Null)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        listed,
        json!([{
            "id": group, "name": "Support", "role": custom, "role_name": "Incidents",
            "members": [email(5)]
        }])
    );
    let (status, members) = f.page(2, "/app/o/default/members").await;
    assert_eq!(status, StatusCode::OK);
    assert!(members.contains("Support") && members.contains(&email(5)), "{members}");

    let path = format!("/api/v1/groups/{group}");
    // Viewers cannot list members; Manage members alone does not cover the group's role.
    assert_eq!(
        f.status(3, Method::DELETE, &path, Value::Null).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.status(6, Method::DELETE, &path, Value::Null).await,
        StatusCode::FORBIDDEN
    );
    let withdrawn = f.form(2, &format!("/app/o/default/groups/{group}/remove"), &[]).await;
    assert_eq!(withdrawn.status(), StatusCode::SEE_OTHER);
    assert_eq!(f.permissions(5, "default").await, None);
    assert_eq!(
        f.status(1, Method::DELETE, &role, Value::Null).await,
        StatusCode::NO_CONTENT
    );

    let audit = body(
        f.session(1, "default", Method::GET, "/api/v1/audit", Value::Null).await,
        StatusCode::OK,
    )
    .await;
    let items = audit["items"].as_array().unwrap();
    let recorded = |resource: &str, action: &str| {
        items.iter().any(|entry| {
            entry["resource"] == resource
                && entry["action"] == action
                && entry["detail"]["kind"] == "group_access"
                && entry["detail"]["name"] == "Support"
        })
    };
    assert!(recorded("user_group", "created"), "{audit}");
    assert!(recorded("membership", "created"), "{audit}");
    assert!(recorded("user_group", "deleted"), "{audit}");
    let (status, journal) = f.page(1, "/app/o/default/audit").await;
    assert_eq!(status, StatusCode::OK);
    assert!(journal.contains("User group"), "{journal}");
}

#[tokio::test]
async fn platform_screens_manage_a_group_with_forms() {
    let f = Fixture::new().await;
    let created = f.form(1, "/platform/groups", &[("name", "Support")]).await;
    assert_eq!(created.status(), StatusCode::SEE_OTHER);
    assert_eq!(created.headers()[header::LOCATION], "/platform/groups/1?notice=created");

    let duplicate = f.form(1, "/platform/groups", &[("name", "support")]).await;
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);
    let unknown = f
        .form(1, "/platform/groups/1/members", &[("email", "nobody@example.test")])
        .await;
    assert_eq!(unknown.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(text(unknown).await.contains(r#"aria-invalid="true""#));

    for (path, fields, notice) in [
        ("/platform/groups/1/members", ("email", email(5)), "member_added"),
        (
            "/platform/groups/1/organisations",
            ("grant", "2:viewer".into()),
            "role_saved",
        ),
        ("/platform/groups/1/name", ("name", "Help desk".into()), "renamed"),
    ] {
        let response = f.form(1, path, &[(fields.0, fields.1.as_str())]).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{path}");
        assert_eq!(
            response.headers()[header::LOCATION],
            format!("/platform/groups/1?notice={notice}"),
        );
    }
    let (status, page) = f.page(1, "/platform/groups/1").await;
    assert_eq!(status, StatusCode::OK);
    let member = email(5);
    for expected in ["Help desk", "Other workspace", member.as_str(), r#"value="1:editor""#] {
        assert!(page.contains(expected), "{expected}: {page}");
    }
    assert!(!page.contains(r#"value="1:owner""#), "{page}");
    let (status, list) = f.page(1, "/platform/groups").await;
    assert_eq!(status, StatusCode::OK);
    assert!(list.contains(r#"href="/platform/groups/1""#), "{list}");
    assert_eq!(f.page(3, "/platform/groups").await.0, StatusCode::FORBIDDEN);
    let (status, stale) = f.page(4, "/platform/groups/1").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        stale.contains("/app/account/reauthenticate?return_to=/platform/groups/1"),
        "{stale}"
    );

    let users = body(
        f.session(1, "default", Method::GET, "/api/v1/platform/users", Value::Null)
            .await,
        StatusCode::OK,
    )
    .await;
    let member = users["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|user| user["id"] == 5)
        .unwrap();
    assert_eq!(member["groups"], json!([{"id": 1, "name": "Help desk"}]));

    for path in [
        "/platform/groups/1/organisations/2/remove",
        "/platform/groups/1/members/5/remove",
        "/platform/groups/1/delete",
    ] {
        assert_eq!(f.form(1, path, &[]).await.status(), StatusCode::SEE_OTHER, "{path}");
    }
    let empty = body(
        f.session(1, "default", Method::GET, GROUPS, Value::Null).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(empty, json!([]));

    let document = body(
        f.session(1, "default", Method::GET, "/api/v1/openapi.json", Value::Null)
            .await,
        StatusCode::OK,
    )
    .await;
    assert!(document["paths"]["/api/v1/groups/{id}"]["delete"].is_object());
    assert!(document["paths"]["/api/v1/platform/groups/{id}/members/{account_id}"]["put"].is_object());
}
