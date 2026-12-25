use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use rusqlite::{params, Transaction};
use serde_json::{json, Value};
use status_page::crypto::{Key, Secret};
use status_page::error::Result;
use status_page::http::admin::access::{accept_invitation, Access};
use status_page::http::admin::contract::{AccountMail, MailKind, MailQueue};
use status_page::http::admin::identity::Identity;
use status_page::http::admin::{
    credential_digest, csrf_token, AdminState, CSRF_HEADER, ORGANISATION_HEADER, SESSION_COOKIE,
};
use status_page::http::{router_with_phase3, AppState};
use status_page::phase3::Phase3;
use status_page::store::Store;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const NOW: i64 = 1_800_000_000;
const ORIGIN: &str = "https://example.test";
const ROLES: &str = "/api/v1/roles";
const MEMBERS: &str = "/api/v1/members";
const INVITATIONS: &str = "/api/v1/invitations";
const TOKENS: &str = "/api/v1/tokens";
const INCIDENTS: &str = "/api/v1/incidents";

fn cookie(account: i64) -> String {
    format!("role-fixture-session-{account}")
}

fn email(account: i64) -> String {
    format!("member{account}@example.test")
}

#[derive(Default)]
struct InvitationMail(Mutex<Vec<Secret>>);

impl MailQueue for InvitationMail {
    fn enqueue(&self, _: &Transaction<'_>, mail: AccountMail<'_>) -> Result<i64> {
        assert_eq!(mail.kind, MailKind::Invitation);
        let mut codes = self.0.lock().unwrap();
        codes.push(mail.code.clone());
        Ok(codes.len() as i64)
    }
}

struct Fixture {
    _directory: tempfile::TempDir,
    store: Store,
    app: Router,
    mail: Arc<InvitationMail>,
}

impl Fixture {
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
                        "INSERT INTO account (id, email, password_hash, created_at, email_verified_at)
                         VALUES (?1, ?2, '', ?3, ?3)",
                        params![id, email(id), NOW],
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
        let mail = Arc::new(InvitationMail::default());
        state.mail_queue = mail.clone();
        let app = router_with_phase3(AppState { store: store.clone() }, state, &phase3);
        Self {
            _directory: directory,
            store,
            app,
            mail,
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

    async fn bearer(&self, token: &str, method: Method, path: &str, input: Value) -> StatusCode {
        self.app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(ORGANISATION_HEADER, "default")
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
            .status()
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

    async fn create(&self, name: &str, permissions: &[&str]) -> String {
        let value = response_json(
            self.session(1, "default", Method::POST, ROLES, role(name, permissions))
                .await,
            StatusCode::CREATED,
        )
        .await;
        value["key"].as_str().unwrap().to_owned()
    }

    async fn invite(&self, account: i64, key: &str) -> i64 {
        let value = response_json(
            self.session(
                1,
                "default",
                Method::POST,
                INVITATIONS,
                json!({"email": email(account), "role": key}),
            )
            .await,
            StatusCode::CREATED,
        )
        .await;
        assert_eq!(value["role"], key);
        value["id"].as_i64().unwrap()
    }

    async fn accept_latest(&self, account: i64) {
        let code = self.mail.0.lock().unwrap().last().unwrap().clone();
        assert!(self
            .store
            .write(move |tx| {
                accept_invitation(
                    tx,
                    account,
                    &Secret::new(email(account)),
                    credential_digest(code.expose()),
                    NOW,
                )
            })
            .await
            .unwrap());
    }
}

fn role(name: &str, permissions: &[&str]) -> Value {
    json!({"name": name, "permissions": permissions})
}

async fn response_text(response: Response) -> String {
    String::from_utf8(to_bytes(response.into_body(), 1024 * 1024).await.unwrap().to_vec()).unwrap()
}

async fn response_json(response: Response, expected: StatusCode) -> Value {
    let status = response.status();
    let text = response_text(response).await;
    assert_eq!(status, expected, "{text}");
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn role_lifecycle_counts_assignments_and_keeps_invitation_history() {
    let f = Fixture::new().await;
    let predefined = response_json(
        f.session(2, "default", Method::GET, ROLES, Value::Null).await,
        StatusCode::OK,
    )
    .await;
    let keys: Vec<_> = predefined
        .as_array()
        .unwrap()
        .iter()
        .map(|role| role["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["owner", "admin", "editor", "viewer"]);
    assert!(predefined
        .as_array()
        .unwrap()
        .iter()
        .all(|role| role["predefined"] == true));

    let duplicated = response_json(
        f.session(
            2,
            "default",
            Method::POST,
            &format!("{ROLES}/owner/duplicate"),
            json!({"name": "Operations"}),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let permissions = duplicated["permissions"].as_array().unwrap();
    assert!(permissions.contains(&json!("manage_roles")));
    assert!(!permissions.contains(&json!("grant_owner")));
    assert!(!permissions.contains(&json!("delete_organisation")));

    for (method, input) in [(Method::PATCH, role("Replacement", &[])), (Method::DELETE, Value::Null)] {
        let rejected = response_json(
            f.session(1, "default", method, &format!("{ROLES}/viewer"), input).await,
            StatusCode::CONFLICT,
        )
        .await;
        assert_eq!(rejected["code"], "predefined_role");
    }
    let key = f.create("Support", &["manage_incidents"]).await;
    let path = format!("{ROLES}/{key}");
    let created = response_json(
        f.session(1, "default", Method::GET, &path, Value::Null).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(created["permissions"], json!(["read", "manage_incidents"]));
    assert_eq!(created["members"], 0);
    assert_eq!(created["invitations"], 0);

    let accepted = f.invite(5, &key).await;
    f.accept_latest(5).await;
    let pending = f.invite(6, &key).await;
    let refused = response_json(
        f.session(1, "default", Method::DELETE, &path, Value::Null).await,
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(refused["code"], "role_in_use");
    assert_eq!(refused["members"], 1);
    assert_eq!(refused["invitations"], 1);
    let counts = response_json(
        f.session(1, "default", Method::GET, &path, Value::Null).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(counts["members"], 1);
    assert_eq!(counts["invitations"], 1);

    let reassigned = response_json(
        f.session(
            1,
            "default",
            Method::PATCH,
            &format!("{MEMBERS}/5"),
            json!({"role": "viewer"}),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(reassigned["role"], "viewer");
    let revised = response_json(
        f.session(
            1,
            "default",
            Method::PATCH,
            &format!("{INVITATIONS}/{pending}"),
            json!({"role": "viewer"}),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(revised["role"], "viewer");
    assert_eq!(
        f.session(1, "default", Method::DELETE, &path, Value::Null)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    let historical = response_json(
        f.session(
            1,
            "default",
            Method::GET,
            &format!("{INVITATIONS}/{accepted}"),
            Value::Null,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(historical["role"], key);
    assert_eq!(historical["role_name"], "Support");
    let audit = response_json(
        f.session(1, "default", Method::GET, "/api/v1/audit", Value::Null).await,
        StatusCode::OK,
    )
    .await;
    let items = audit["items"].as_array().unwrap();
    assert!(items.iter().any(|entry| entry["resource"] == "role"
        && entry["action"] == "deleted"
        && entry["detail"]["name"] == "Support"));
    assert!(items.iter().any(|entry| entry["resource"] == "invitation"
        && entry["action"] == "accepted"
        && entry["detail"]["after"] == key
        && entry["detail"]["after_name"] == "Support"));
    assert!(items.iter().any(|entry| entry["resource"] == "membership"
        && entry["detail"]["before"] == key
        && entry["detail"]["before_name"] == "Support"
        && entry["detail"]["after"] == "viewer"));
}

#[tokio::test]
async fn openapi_exposes_role_actions_and_shared_role_keys() {
    let f = Fixture::new().await;
    let document = response_json(
        f.session(1, "default", Method::GET, "/api/v1/openapi.json", Value::Null)
            .await,
        StatusCode::OK,
    )
    .await;
    let paths = &document["paths"];
    let resolve = |component: &Value| {
        let pointer = component["$ref"].as_str().unwrap().strip_prefix('#').unwrap();
        document.pointer(pointer).unwrap()
    };
    let input = resolve(&paths[ROLES]["post"]["requestBody"]["content"]["application/json"]["schema"]);
    let permissions = &input["properties"]["permissions"]["items"]["enum"];
    let choices = permissions.as_array().unwrap();
    assert!(choices.contains(&json!("manage_roles")));
    assert!(!choices.contains(&json!("grant_owner")));
    assert!(!choices.contains(&json!("delete_organisation")));
    let role_key = "#/components/schemas/OrganisationRoleKey";
    for (path, method) in [
        ("/api/v1/members/{id}", "patch"),
        (INVITATIONS, "post"),
        ("/api/v1/invitations/{id}", "patch"),
    ] {
        assert_eq!(
            paths[path][method]["requestBody"]["content"]["application/json"]["schema"]["properties"]["role"]["$ref"],
            role_key
        );
    }
    let role = &paths["/api/v1/roles/{role}"];
    for method in ["patch", "delete"] {
        assert_eq!(role[method]["security"], json!([{"sessionAuth": []}]));
        assert!(role[method]["description"]
            .as_str()
            .unwrap()
            .contains("recent reauthentication"));
        assert!(resolve(&role[method]["responses"]["403"])["content"]["application/problem+json"].is_object());
    }
    let duplicated =
        &paths["/api/v1/roles/{role}/duplicate"]["post"]["responses"]["201"]["content"]["application/json"]["schema"];
    assert_eq!(resolve(duplicated)["properties"]["key"]["$ref"], role_key);
    assert!(
        role["delete"]["responses"]["409"]["content"]["application/problem+json"]["schema"]["properties"]["members"]
            .is_object()
    );
}

#[tokio::test]
async fn live_role_controls_browser_actions_and_existing_api_tokens() {
    let f = Fixture::new().await;
    let page = response_json(
        f.session(
            1,
            "default",
            Method::POST,
            "/api/v1/pages",
            json!({"slug": "services", "title": "Services", "visibility": "unlisted"}),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let key = f.create("Support", &["manage_incidents", "issue_tokens"]).await;
    let path = format!("{ROLES}/{key}");
    f.invite(5, &key).await;
    f.accept_latest(5).await;
    let incident_form = "/app/o/default/incidents/new";
    let response = f.session(5, "default", Method::GET, incident_form, Value::Null).await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = response_text(response).await;
    assert!(html.contains("href=\"/app/o/default/incidents\""));
    assert!(!html.contains("href=\"/app/o/default/roles\""));
    assert!(!html.contains("href=\"/app/o/default/members\""));
    assert_eq!(
        f.session(5, "default", Method::GET, MEMBERS, Value::Null)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let issued = response_json(
        f.session(
            5,
            "default",
            Method::POST,
            TOKENS,
            json!({"name": "Support automation", "scope": "write"}),
        )
        .await,
        StatusCode::CREATED,
    )
    .await;
    let token = issued["secret"].as_str().unwrap();
    let incident = json!({
        "page_id": page["id"], "name": "Example incident", "impact": "minor", "body_markdown": "Example update",
    });
    assert_eq!(
        f.bearer(token, Method::POST, INCIDENTS, incident.clone()).await,
        StatusCode::CREATED
    );

    let reduced = role("Support", &["issue_tokens"]);
    for (method, body) in [(Method::PATCH, reduced.clone()), (Method::DELETE, Value::Null)] {
        let refused = response_json(
            f.session(4, "default", method, &path, body).await,
            StatusCode::FORBIDDEN,
        )
        .await;
        assert_eq!(refused["code"], "reauthentication_required");
    }
    let updated = response_json(
        f.session(1, "default", Method::PATCH, &path, reduced).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(updated["permissions"], json!(["read", "issue_tokens"]));
    assert_eq!(
        f.session(5, "default", Method::GET, incident_form, Value::Null)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.session(5, "default", Method::GET, "/app/o/default/incidents", Value::Null)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        f.bearer(token, Method::POST, INCIDENTS, incident).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.bearer(
            token,
            Method::GET,
            &format!("{INCIDENTS}?page_id={}", page["id"]),
            Value::Null
        )
        .await,
        StatusCode::OK
    );

    let audit = response_json(
        f.session(1, "default", Method::GET, "/api/v1/audit", Value::Null).await,
        StatusCode::OK,
    )
    .await;
    let update = audit["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["resource"] == "role" && entry["action"] == "updated")
        .unwrap();
    assert_eq!(
        update["detail"]["before"],
        json!(["read", "manage_incidents", "issue_tokens"])
    );
    assert_eq!(update["detail"]["after"], json!(["read", "issue_tokens"]));
}

#[tokio::test]
async fn delegation_checks_both_roles_and_organisation_scope() {
    let f = Fixture::new().await;
    let manager = f
        .create("Support lead", &["manage_roles", "manage_members", "manage_incidents"])
        .await;
    let powerful = f
        .create("Pager administrator", &["manage_incidents", "manage_channels"])
        .await;
    let viewer = f.create("Observer", &[]).await;
    f.invite(5, &manager).await;
    f.accept_latest(5).await;

    let safe_update = response_json(
        f.session(
            5,
            "default",
            Method::PATCH,
            &format!("{ROLES}/{viewer}"),
            role("Observer", &["manage_incidents"]),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(safe_update["permissions"], json!(["read", "manage_incidents"]));
    assert_eq!(
        f.session(5, "default", Method::GET, "/app/o/default/roles", Value::Null)
            .await
            .status(),
        StatusCode::OK
    );
    let options = response_json(
        f.session(5, "default", Method::GET, "/api/v1/roles/assignable", Value::Null)
            .await,
        StatusCode::OK,
    )
    .await;
    assert!(options.as_array().unwrap().iter().any(|option| option["key"] == viewer));
    assert!(!options
        .as_array()
        .unwrap()
        .iter()
        .any(|option| option["key"] == powerful || option["key"] == "owner"));

    let forbidden_form = &[("name", "Escalated"), ("permissions", "manage_channels")];
    for path in [
        "/app/o/default/roles/new".to_owned(),
        format!("/app/o/default/roles/{viewer}/edit"),
    ] {
        let denied = f.form(5, &path, forbidden_form).await;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN, "{path}");
    }
    let denied = f
        .form(
            5,
            "/app/o/default/members/role",
            &[("account_id", "3"), ("role", &powerful)],
        )
        .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    for (method, path, input) in [
        (Method::POST, ROLES.to_owned(), role("Escalated", &["manage_channels"])),
        (
            Method::PATCH,
            format!("{ROLES}/{viewer}"),
            role("Observer", &["manage_channels"]),
        ),
        (
            Method::PATCH,
            format!("{ROLES}/{powerful}"),
            role("Pager administrator", &[]),
        ),
        (Method::DELETE, format!("{ROLES}/{powerful}"), Value::Null),
        (
            Method::POST,
            format!("{ROLES}/{powerful}/duplicate"),
            json!({"name": "Duplicate"}),
        ),
        (
            Method::POST,
            INVITATIONS.to_owned(),
            json!({"email": email(6), "role": powerful}),
        ),
        (
            Method::POST,
            INVITATIONS.to_owned(),
            json!({"email": email(6), "role": "owner"}),
        ),
        (Method::PATCH, format!("{MEMBERS}/3"), json!({"role": powerful})),
        (Method::PATCH, format!("{MEMBERS}/2"), json!({"role": "viewer"})),
        (Method::DELETE, format!("{MEMBERS}/2"), Value::Null),
    ] {
        let response = f.session(5, "default", method, &path, input).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
    let role_input = role("Owner privileges", &["delete_organisation", "grant_owner"]);
    let response = f.session(1, "default", Method::POST, ROLES, role_input).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let invalid_name = f
        .session(1, "default", Method::POST, ROLES, role(" administrateur ", &[]))
        .await;
    assert_eq!(invalid_name.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let same_name = f
        .session(1, "default", Method::POST, ROLES, role(" observer ", &[]))
        .await;
    assert_eq!(same_name.status(), StatusCode::CONFLICT);
    let foreign = response_json(
        f.session(1, "other", Method::POST, ROLES, role("Observer", &[])).await,
        StatusCode::CREATED,
    )
    .await;
    let foreign_key = foreign["key"].as_str().unwrap();
    for (method, path, input) in [
        (Method::GET, format!("{ROLES}/{foreign_key}"), Value::Null),
        (
            Method::PATCH,
            format!("{ROLES}/{foreign_key}"),
            role("Foreign update", &[]),
        ),
        (
            Method::POST,
            INVITATIONS.to_owned(),
            json!({"email": email(6), "role": foreign_key}),
        ),
        (Method::PATCH, format!("{MEMBERS}/3"), json!({"role": foreign_key})),
    ] {
        let response = f.session(1, "default", method, &path, input).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let offered = f.invite(6, &powerful).await;
    for (method, input, caller, expected) in [
        (Method::PATCH, json!({"role": "viewer"}), 5, StatusCode::FORBIDDEN),
        (Method::DELETE, Value::Null, 5, StatusCode::FORBIDDEN),
        (Method::PATCH, json!({"role": foreign_key}), 1, StatusCode::NOT_FOUND),
    ] {
        let response = f
            .session(caller, "default", method, &format!("{INVITATIONS}/{offered}"), input)
            .await;
        assert_eq!(response.status(), expected);
    }
}
