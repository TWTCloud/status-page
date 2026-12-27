use super::*;
use std::collections::BTreeSet;

const ORG_API: &[(&str, &[&str])] = &[
    ("/organisation", &["get", "patch", "delete"]),
    ("/members", &["get"]),
    ("/members/{id}", &["get", "patch", "delete"]),
    ("/invitations", &["get", "post"]),
    ("/invitations/{id}", &["get", "patch", "delete"]),
    ("/invitations/{id}/resend", &["post"]),
    ("/tokens", &["get", "post"]),
    ("/tokens/{id}", &["get", "delete"]),
    ("/audit", &["get"]),
    ("/monitors", &["get", "post"]),
    ("/monitors/events", &["get"]),
    ("/monitors/bulk/pause", &["post"]),
    ("/monitors/bulk/resume", &["post"]),
    ("/monitors/{id}", &["get", "put", "delete"]),
    ("/monitors/{id}/pause", &["post"]),
    ("/monitors/{id}/resume", &["post"]),
    ("/monitors/{id}/clone", &["post"]),
    ("/monitors/{id}/test", &["post"]),
    ("/monitors/{id}/heartbeats", &["get"]),
    ("/monitors/{id}/stats", &["get"]),
    ("/maintenances", &["get", "post"]),
    ("/maintenances/{id}", &["get", "put", "delete"]),
    ("/maintenances/{id}/start", &["post"]),
    ("/maintenances/{id}/end", &["post"]),
    ("/maintenances/now", &["post"]),
    ("/maintenances/calendar", &["get"]),
    ("/notifications", &["get", "post"]),
    ("/notifications/{id}", &["get", "patch", "delete"]),
    ("/notifications/{id}/test", &["post"]),
];

const ACCOUNT: &[(&str, &[&str])] = &[
    ("/auth/pre-session", &["get"]),
    ("/auth/sign-in", &["post"]),
    ("/auth/second-factor", &["post"]),
    ("/auth/recover", &["post"]),
    ("/auth/recover/confirm", &["post"]),
    ("/auth/email-sign-in", &["post"]),
    ("/auth/email-sign-in/confirm", &["post"]),
    ("/auth/invitations/accept", &["post"]),
    ("/auth/sign-up", &["post"]),
    ("/auth/sign-up/confirm", &["post"]),
    ("/auth/sign-out", &["post"]),
    ("/account", &["get"]),
    ("/account/invitations/accept", &["post"]),
    ("/account/preferences", &["post"]),
    ("/account/verification", &["post"]),
    ("/account/verification/send", &["post"]),
    ("/account/reauthenticate", &["post"]),
    ("/account/totp/start", &["post"]),
    ("/account/totp/confirm", &["post"]),
    ("/account/totp/disable", &["post"]),
    ("/auth/sign-in/oidc/{provider}", &["post"]),
    ("/auth/invitations/accept/oidc/{provider}", &["post"]),
    ("/account/identities", &["get"]),
    ("/account/identities/oidc/{provider}", &["post"]),
    ("/account/identities/unlink", &["post"]),
    ("/account/reauthenticate/oidc/{provider}", &["post"]),
];

const ORG_WEB: &[(&str, &[&str])] = &[
    ("", &["get"]),
    ("/settings", &["get", "post"]),
    ("/settings/delete", &["post"]),
    ("/members", &["get"]),
    ("/members/role", &["post"]),
    ("/members/{id}/remove", &["post"]),
    ("/invitations", &["post"]),
    ("/invitations/{id}/resend", &["post"]),
    ("/invitations/{id}/revoke", &["post"]),
    ("/tokens", &["get", "post"]),
    ("/tokens/{id}/revoke", &["post"]),
    ("/audit", &["get"]),
    ("/monitors", &["get"]),
    ("/monitors/events", &["get"]),
    ("/monitors/new", &["get", "post"]),
    ("/monitors/bulk", &["post"]),
    ("/monitors/{id}", &["get"]),
    ("/monitors/{id}/edit", &["get", "post"]),
    ("/monitors/{id}/clone", &["get"]),
    ("/monitors/{id}/pause", &["post"]),
    ("/monitors/{id}/resume", &["post"]),
    ("/monitors/{id}/delete", &["post"]),
    ("/monitors/{id}/test", &["post"]),
    ("/maintenances", &["get", "post"]),
    ("/maintenances/{id}/edit", &["get", "post"]),
    ("/maintenances/now", &["post"]),
    ("/maintenances/{id}/start", &["post"]),
    ("/maintenances/{id}/end", &["post"]),
    ("/maintenances/{id}/delete", &["post"]),
    ("/notifications", &["get", "post"]),
    ("/notifications/{id}", &["get", "post"]),
    ("/notifications/{id}/test", &["post"]),
    ("/notifications/{id}/delete", &["post"]),
];

const PRE_FORMS: &[&str] = &[
    "/sign-in",
    "/sign-in/second-factor",
    "/recover",
    "/recover/confirm",
    "/email-sign-in",
    "/email-sign-in/confirm",
    "/invitations/accept",
    "/sign-up",
    "/sign-up/confirm",
];
const SESSION_FORMS: &[&str] = &[
    "/sign-out",
    "/invitations/accept-existing",
    "/organisations",
    "/account/verification",
    "/account/verification/send",
    "/account/preferences",
    "/account/reauthenticate",
    "/account/totp/start",
    "/account/totp/confirm",
    "/account/totp/disable",
];

fn methods(set: &'static [(&'static str, &'static [&'static str])]) -> impl Iterator<Item = (Method, &'static str)> {
    set.iter().flat_map(|(path, methods)| {
        methods.iter().map(|method| {
            (
                Method::from_bytes(method.to_ascii_uppercase().as_bytes()).unwrap(),
                *path,
            )
        })
    })
}

#[tokio::test]
async fn every_route_enforces_scope_and_permission() {
    use futures_util::StreamExt as _;
    let fixture = Fixture::new(Value::Null).await;
    let (stop, requested) = tokio::sync::watch::channel(false);
    let app = fixture.runtime().await.with_shutdown(requested).router();
    let owner = fixture.session(Role::Owner).await;
    let viewer = fixture.session(Role::Viewer).await;
    let editor = fixture.session(Role::Editor).await;
    let admin = fixture.session(Role::Admin).await;

    let document = json_body(send(&app, request(Method::GET, "/api/v1/openapi.json"), json!({})).await).await;
    let required = methods(ORG_API)
        .chain(methods(ACCOUNT))
        .chain([(Method::POST, "/monitors/{id}/heartbeats")])
        .map(|(method, path)| (format!("/api/v1{path}"), method.as_str().to_ascii_lowercase()))
        .collect::<BTreeSet<_>>();
    for (path, method) in &required {
        assert!(
            document["paths"][path][method].is_object(),
            "OpenAPI is missing {method} {path}"
        );
        let concrete = path.replace("{id}", "1").replace("{provider}", "sso");
        let probe = send(&app, request(Method::OPTIONS, &concrete), json!({})).await;
        assert!(
            probe.headers()[header::ALLOW]
                .to_str()
                .unwrap()
                .split(',')
                .any(|value| value.trim().eq_ignore_ascii_case(method)),
            "router is missing {method} {path}"
        );
    }

    for (method, path) in methods(ORG_API) {
        let path = format!("/api/v1{}", path.replace("{id}", "1"));
        assert_eq!(
            send(&app, request(method.clone(), &path), json!({})).await.status(),
            StatusCode::UNAUTHORIZED,
            "{method} {path}"
        );
        let foreign = request(method.clone(), &path)
            .header(header::COOKIE, format!("{SESSION_COOKIE}={owner}"))
            .header("X-Organisation", "other")
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, csrf_token(&owner).expose());
        assert_eq!(
            send(&app, foreign, json!({})).await.status(),
            StatusCode::NOT_FOUND,
            "{method} {path}"
        );
    }
    for (method, path) in methods(ORG_WEB) {
        let path = format!("/app/o/other{}", path.replace("{id}", "1"));
        let response = send(
            &app,
            request(method.clone(), &path).header(header::COOKIE, format!("{SESSION_COOKIE}={owner}")),
            json!({}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {path}");
    }

    let probe = fixture.monitor(LOCAL, "Pause me", Kind::Group, None).await;
    let pause = format!("/api/v1/monitors/{}/pause", probe.id);
    for (identity, expected) in [(&viewer, 403), (&editor, 200), (&admin, 200), (&owner, 200)] {
        assert_eq!(
            send(&app, session_request(Method::POST, &pause, identity), json!({}))
                .await
                .status(),
            expected
        );
    }
    for (scope, read, operate, manage) in [
        ("read", 200, 403, 403),
        ("write", 200, 200, 403),
        ("admin", 200, 200, 200),
        ("pages", 403, 403, 403),
        ("agent", 403, 403, 403),
        ("push", 401, 401, 401),
    ] {
        let token = fixture
            .token(&owner, scope, (scope == "push").then_some(probe.id))
            .await;
        for (method, path, status) in [
            (Method::GET, "/api/v1/monitors/events", read),
            (Method::POST, pause.as_str(), operate),
            (Method::GET, "/api/v1/audit", manage),
        ] {
            let bearer = request(method, path).header(header::AUTHORIZATION, format!("Bearer {token}"));
            assert_eq!(send(&app, bearer, json!({})).await.status(), status, "{scope} {path}");
        }
    }
    let fragment = app
        .clone()
        .oneshot(
            session_request(Method::GET, "/app/o/default/monitors", &viewer)
                .header("HX-Request", "true")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(fragment.status(), StatusCode::OK);
    let stream = send(
        &app,
        session_request(Method::GET, "/app/o/default/monitors/events", &viewer),
        json!({}),
    )
    .await;
    assert_eq!(stream.headers()[header::CONTENT_TYPE], "text/event-stream");
    let mut stream = stream.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap();
    assert!(first.unwrap().unwrap().starts_with(b"event: monitors"));
    stop.send_replace(true);
    assert!(tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn foreign_resource_is_indistinguishable_from_missing() {
    let fixture = Fixture::new(Value::Null).await;
    let remote = fixture.monitor(FOREIGN, "Foreign fixture", Kind::Group, None).await;
    let app = fixture.runtime().await.router();
    let owner = fixture.session(Role::Owner).await;
    let viewer = fixture.session(Role::Viewer).await;
    let remote_owner = fixture.session(Role::Owner).await;
    let digest = credential_digest(&remote_owner);
    let (foreign_account, foreign_token) = fixture
        .store
        .write(move |tx| {
            let account = tx.query_row(
                "SELECT account_id FROM account_session WHERE token_hash = ?1",
                [digest],
                |row| row.get::<_, i64>(0),
            )?;
            tx.execute(
                "UPDATE membership SET org_id = ?1 WHERE account_id = ?2 AND org_id = ?3",
                params![FOREIGN.org_id, account, LOCAL.org_id],
            )?;
            let token = tx.query_row(
                "INSERT INTO api_token (org_id, hash, name, scope, issued_by, created_at)
             VALUES (?1, ?2, 'Fixture', 'read', ?3, ?4) RETURNING id",
                params![
                    FOREIGN.org_id,
                    credential_digest("sp_foreign-fixture"),
                    account,
                    clock::now()
                ],
                |row| row.get::<_, i64>(0),
            )?;
            Ok((account, token))
        })
        .await
        .unwrap();
    let mut families = vec![
        ("/members", foreign_account, json!({"role":"viewer"})),
        ("/tokens", foreign_token, json!({})),
    ];
    for (family, data, update) in [
        (
            "/invitations",
            json!({"email":"invited@example.org", "role":"viewer"}),
            json!({"role":"editor"}),
        ),
        (
            "/notifications",
            json!({"name":"Foreign", "type":"webhook", "secrets":{"url":"https://example.net/hook"}}),
            json!({"name":"Restricted"}),
        ),
        (
            "/maintenances",
            json!({"name":"Foreign work", "monitor_ids":[remote.id], "schedule":{"kind":"manual"}}),
            json!({"name":"Restricted", "monitor_ids":[remote.id], "schedule":{"kind":"manual"}}),
        ),
    ] {
        let response = send(
            &app,
            request(Method::POST, &format!("/api/v1{family}"))
                .header("X-Organisation", "other")
                .header(header::COOKIE, format!("{SESSION_COOKIE}={remote_owner}"))
                .header(header::ORIGIN, ORIGIN)
                .header(CSRF_HEADER, csrf_token(&remote_owner).expose()),
            data,
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED, "{family}");
        families.push((family, json_body(response).await["id"].as_i64().unwrap(), update));
    }
    for (family, foreign, update) in families {
        let pattern = format!("{family}/{{id}}");
        for (method, path) in methods(ORG_API).filter(|(_, path)| path.starts_with(&pattern)) {
            let mut observed = Vec::new();
            for id in [foreign, 9_999] {
                let path = format!("/api/v1{}", path.replace("{id}", &id.to_string()));
                let payload = if matches!(method, Method::PATCH | Method::PUT) {
                    update.clone()
                } else {
                    Value::Null
                };
                let response = send(&app, session_request(method.clone(), &path, &viewer), payload).await;
                assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {path}");
                observed.push(body(response).await);
            }
            assert_eq!(observed[0], observed[1], "{method} {path}");
        }
    }
    for (method, path) in methods(ORG_API).filter(|(_, path)| path.starts_with("/monitors/{id}")) {
        let mut results = Vec::new();
        for id in [remote.id, 9_999] {
            let path = format!("/api/v1{}", path.replace("{id}", &id.to_string()));
            let payload = if method == Method::PUT {
                json!({"name":"Invalid", "kind":{"type":"group"}})
            } else if path.ends_with("/clone") {
                json!({"name":"Invalid"})
            } else {
                json!({})
            };
            let response = send(&app, session_request(method.clone(), &path, &viewer), payload).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {path}");
            results.push(body(response).await);
        }
        assert_eq!(results[0], results[1]);
    }
    for id in [remote.id, 9_999] {
        let response = send(
            &app,
            session_request(Method::POST, "/api/v1/monitors", &owner),
            json!({"name":"Invalid", "kind":{"type":"group"}, "children":[id]}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    let codec = status_page::http::admin::CursorCodec::new(fixture.key.clone());
    let foreign = codec.encode(FOREIGN, "notifications", b"", &remote.id).unwrap();
    let tampered = format!("{foreign}a");
    let mut results = Vec::new();
    for cursor in [foreign, tampered] {
        let path = format!("/api/v1/notifications?cursor={cursor}");
        let response = send(&app, session_request(Method::GET, &path, &viewer), json!({})).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        results.push(body(response).await);
    }
    assert_eq!(results[0], results[1]);
    assert_eq!(
        repo::get(&FOREIGN, &fixture.store, &fixture.key, remote.id)
            .await
            .unwrap(),
        remote
    );
    assert!(repo::list(&LOCAL, &fixture.store, &fixture.key)
        .await
        .unwrap()
        .is_empty());
    fixture
        .store
        .read(move |db| {
            let remaining = db.query_row(
                "SELECT (SELECT count(*) FROM membership WHERE org_id = ?1 AND role = 'owner'),
                    (SELECT count(*) FROM api_token WHERE org_id = ?1 AND revoked_at IS NULL),
                    (SELECT count(*) FROM invitation WHERE org_id = ?1 AND revoked_at IS NULL AND role = 'viewer'),
                    (SELECT count(*) FROM notification WHERE org_id = ?1 AND name = 'Foreign'),
                    (SELECT count(*) FROM maintenance WHERE org_id = ?1 AND name = 'Foreign work'),
                    (SELECT count(*) FROM notification_outbox WHERE org_id = ?1)",
                [FOREIGN.org_id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                },
            )?;
            assert_eq!(remaining, (1, 1, 1, 1, 1, 0));
            Ok(())
        })
        .await
        .unwrap();
}

async fn pre_session(app: &Router) -> (String, String) {
    let response = send(app, request(Method::GET, "/api/v1/auth/pre-session"), json!({})).await;
    assert_eq!(response.status(), StatusCode::OK);
    let token = cookie(&response, PRE_SESSION_COOKIE);
    let csrf = json_body(response).await["csrf_token"].as_str().unwrap().to_owned();
    (token, csrf)
}

#[tokio::test]
async fn all_cookie_mutations_require_csrf() {
    let fixture = Fixture::new(Value::Null).await;
    let monitor = fixture.monitor(LOCAL, "Fixture", Kind::Group, None).await;
    let app = fixture.runtime().await.router();
    let owner = fixture.session(Role::Owner).await;
    let another = fixture.session(Role::Owner).await;
    let (pre, _) = pre_session(&app).await;
    let (other_pre, _) = pre_session(&app).await;

    // Seed resources so lookups intentionally performed ahead of authorization
    // cannot mask a missing CSRF check.
    let response = send(
        &app,
        session_request(Method::POST, "/api/v1/notifications", &owner),
        json!({"name":"Channel", "type":"webhook", "secrets":{"url":"https://example.net/hook"}}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let channel = json_body(response).await["id"].as_i64().unwrap();
    fixture
        .store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO maintenance (org_id, name, kind, created_at) VALUES (?1, 'Work', 'manual', ?2)",
                params![LOCAL.org_id, clock::now()],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let api = methods(ORG_API)
        .chain(methods(ACCOUNT))
        .filter(|(method, _)| !method.is_safe());
    let web = methods(ORG_WEB)
        .filter(|(method, _)| !method.is_safe())
        .map(|(method, suffix)| (method, format!("/app/o/default{suffix}")))
        .chain(
            PRE_FORMS
                .iter()
                .chain(SESSION_FORMS)
                .map(|path| (Method::POST, format!("/app{path}"))),
        );
    for (method, path) in api.map(|(method, path)| (method, format!("/api/v1{path}"))).chain(web) {
        let id = if path.contains("/monitors/") {
            monitor.id
        } else if path.contains("/notifications/") {
            channel
        } else {
            1
        };
        let path = path.replace("{id}", &id.to_string()).replace("{provider}", "sso");
        let pre_auth = (path.starts_with("/api/v1/auth/") && !path.ends_with("/sign-out"))
            || PRE_FORMS.iter().any(|suffix| path.strip_prefix("/app") == Some(suffix));
        let (cookie_name, cookie, other_cookie) = if pre_auth {
            (PRE_SESSION_COOKIE, &pre, &other_pre)
        } else {
            (SESSION_COOKIE, &owner, &another)
        };
        let other_csrf = csrf_token(other_cookie);
        let valid_csrf = csrf_token(cookie);
        for (origin, csrf) in [
            (ORIGIN, None),
            (ORIGIN, Some("invalid")),
            (ORIGIN, Some(other_csrf.expose())),
            ("https://example.org", Some(valid_csrf.expose())),
        ] {
            let mut builder = request(method.clone(), &path)
                .header(header::ORIGIN, origin)
                .header("X-Organisation", "default")
                .header(header::COOKIE, format!("{cookie_name}={cookie}"));
            let response = if path.starts_with("/app/") {
                let form = csrf.map_or_else(String::new, |value| format!("csrf_token={value}"));
                app.clone()
                    .oneshot(
                        builder
                            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                            .body(Body::from(form))
                            .unwrap(),
                    )
                    .await
                    .unwrap()
            } else {
                if let Some(csrf) = csrf {
                    builder = builder.header(CSRF_HEADER, csrf);
                }
                send(&app, builder, json!({})).await
            };
            assert_eq!(
                response.status(),
                StatusCode::FORBIDDEN,
                "{method} {path}, origin {origin}"
            );
            assert!(body(response).await.contains("invalid_csrf"), "{method} {path}");
        }
    }
}

async fn sign_in(app: &Router, password: &str) -> Response {
    let (pre, csrf) = pre_session(app).await;
    send(
        app,
        request(Method::POST, "/api/v1/auth/sign-in")
            .header(header::COOKIE, format!("{PRE_SESSION_COOKIE}={pre}"))
            .header(header::ORIGIN, ORIGIN)
            .header(CSRF_HEADER, csrf),
        json!({"email":EMAIL,"password":password}),
    )
    .await
}

#[tokio::test]
async fn sensitive_actions_require_reauthentication() {
    let fixture = Fixture::new(Value::Null).await;
    let runtime = fixture.runtime().await;
    runtime
        .identity()
        .bootstrap_admin(EMAIL, Secret::new(PASSWORD), clock::now())
        .await
        .unwrap();
    let app = runtime.router();
    let signin = sign_in(&app, PASSWORD).await;
    assert_eq!(signin.status(), StatusCode::OK);
    let session = cookie(&signin, SESSION_COOKIE);
    let start = send(
        &app,
        session_request(Method::POST, "/api/v1/account/totp/start", &session),
        json!({"password":PASSWORD}),
    )
    .await;
    assert_eq!(start.status(), StatusCode::OK);
    let seed = json_body(start).await;
    let totp = totp_rs::Builder::new()
        .with_secret(totp_rs::Secret::try_from_base32(seed["setup_key"].as_str().unwrap()).unwrap())
        .build()
        .unwrap()
        .generate(clock::now() as u64)
        .to_string();
    let confirm = send(
        &app,
        session_request(Method::POST, "/api/v1/account/totp/confirm", &session),
        json!({"totp":totp}),
    )
    .await;
    assert_eq!(confirm.status(), StatusCode::OK);
    let session = cookie(&confirm, SESSION_COOKIE);
    let recovery = json_body(confirm).await;
    let proof = recovery["recovery_codes"][0].as_str().unwrap();

    let issue = json!({"name":"Release test", "scope":"read"});
    for (method, path, value) in [
        (Method::POST, "/api/v1/tokens", issue.clone()),
        (Method::DELETE, "/api/v1/organisation", json!({"confirm":"Default"})),
    ] {
        let response = send(&app, session_request(method, path, &session), value).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(body(response).await.contains("reauthentication_required"));
    }
    // Changing the factors takes both, even though the default confirmation takes the password.
    for path in ["/api/v1/account/totp/start", "/api/v1/account/totp/disable"] {
        let response = send(
            &app,
            session_request(Method::POST, path, &session),
            json!({"password":PASSWORD}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
    let response = send(
        &app,
        session_request(Method::POST, "/api/v1/account/reauthenticate", &session),
        json!({"password":"wrong fixture password", "recovery_code":proof}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = send(
        &app,
        session_request(Method::POST, "/api/v1/account/reauthenticate", &session),
        json!({"password":PASSWORD}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let fresh = cookie(&response, SESSION_COOKIE);
    assert_eq!(
        send(&app, session_request(Method::POST, "/api/v1/tokens", &fresh), issue)
            .await
            .status(),
        StatusCode::CREATED
    );

    let m = fixture
        .monitor(LOCAL, "Deleted with organisation", Kind::Push, None)
        .await;
    runtime.start_checks().await.unwrap();
    assert_eq!(
        send(
            &app,
            session_request(Method::DELETE, "/api/v1/organisation", &fresh),
            json!({"confirm":"Default"})
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    assert!(repo::get(&LOCAL, &fixture.store, &fixture.key, m.id).await.is_err());
    assert_eq!(fixture.store.organization("other").await.unwrap(), FOREIGN);
    runtime.registry().stop_all().await;
}

#[derive(Clone, Default)]
struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn logs_and_audit_exclude_sensitive_fields() {
    use tracing::instrument::WithSubscriber;
    // While a single subscriber exists, the first thread to reach a log line decides for all whether
    // it is recorded: another test that delivers an alert would silence it here.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || writer.clone())
        .finish();
    async {
        let fixture = Fixture::new(Value::Null).await;
        let runtime = fixture.runtime().await;
        runtime
            .identity()
            .bootstrap_admin(EMAIL, Secret::new(PASSWORD), clock::now())
            .await
            .unwrap();
        let app = runtime.router();
        let wrong = "fixture-secret-wrong-password";
        let denied = sign_in(&app, wrong).await;
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        let denied = body(denied).await;
        let response = sign_in(&app, PASSWORD).await;
        let session = cookie(&response, SESSION_COOKIE);
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let open = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let failed_hook = format!("http://{}/fixture-private-failed", closed.local_addr().unwrap());
        let successful_hook = format!("http://{}/fixture-private-success", open.local_addr().unwrap());
        drop(closed);
        let receiver = tokio::spawn(async move {
            let fixture = Router::new().route(
                "/fixture-private-success",
                axum::routing::post(|| async { StatusCode::NO_CONTENT }),
            );
            axum::serve(open, fixture).await.unwrap();
        });
        let mut channel_bodies = Vec::new();
        for (hook, name) in [(&failed_hook, "Failure fixture"), (&successful_hook, "Success fixture")] {
            let channel = send(
                &app,
                session_request(Method::POST, "/api/v1/notifications", &session),
                json!({"name":name, "type":"webhook", "secrets":{"url":hook}}),
            )
            .await;
            assert_eq!(channel.status(), StatusCode::CREATED);
            let channel_text = body(channel).await;
            let channel: Value = serde_json::from_str(&channel_text).unwrap();
            channel_bodies.push(channel_text);
            let id = channel["id"].as_i64().unwrap();
            let test = send(
                &app,
                session_request(Method::POST, &format!("/api/v1/notifications/{id}/test"), &session),
                json!({}),
            )
            .await;
            assert_eq!(test.status(), StatusCode::ACCEPTED);
        }
        let code = "fixture-invalid-verification-code";
        let failure = send(
            &app,
            session_request(Method::POST, "/api/v1/account/verification", &session),
            json!({"code":code}),
        )
        .await;
        assert_eq!(failure.status(), StatusCode::UNAUTHORIZED);
        let failure = body(failure).await;
        let audit = send(&app, session_request(Method::GET, "/api/v1/audit", &session), json!({})).await;
        assert_eq!(audit.status(), StatusCode::OK);
        let audit = body(audit).await;
        assert!(audit.contains("\"channel\""));
        let (stop, requested) = tokio::sync::watch::channel(false);
        let worker = tokio::spawn(runtime.run_workers(requested).with_current_subscriber());
        eventually(async || {
            fixture
                .store
                .read(move |db| {
                    Ok(db.query_row(
                        "SELECT count(*) FROM notification WHERE org_id = ?1 AND last_delivery_at IS NOT NULL",
                        [LOCAL.org_id],
                        |row| row.get::<_, i64>(0),
                    )? == 2)
                })
                .await
                .unwrap()
        })
        .await;
        stop.send_replace(true);
        worker.await.unwrap();
        receiver.abort();
        let logs = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert!(
            logs.contains("notification delivery attempt") && logs.contains("network_error") && logs.contains("sent")
        );
        for private in [
            EMAIL,
            PASSWORD,
            wrong,
            &session,
            &failed_hook,
            &successful_hook,
            "fixture-private-",
            code,
        ] {
            for observed in [&logs, &audit, &denied, &failure].into_iter().chain(&channel_bodies) {
                assert!(
                    !observed.contains(private),
                    "sensitive fixture data in a log, audit record or error"
                );
            }
        }
    }
    .with_subscriber(subscriber)
    .await;
}

#[tokio::test]
async fn invitation_acceptance_and_audit_retention_use_the_live_access_adapter() {
    let fixture = Fixture::new(Value::Null).await;
    let runtime = fixture.runtime().await;
    let app = runtime.router();
    let recipient = "invited@example.org";
    let code = "fixture-invitation-code";
    fixture
        .store
        .write(move |tx| {
            let now = clock::now();
            tx.execute(
                "INSERT INTO invitation (org_id, email, role, code_hash, created_at, expires_at)
             VALUES (?1, ?2, 'viewer', ?3, ?4, ?5)",
                params![FOREIGN.org_id, recipient, credential_digest(code), now, now + 900],
            )?;
            tx.execute(
                "INSERT INTO audit_event (org_id, actor_kind, actor_id, resource, action, occurred_at)
             VALUES (?1, 'account', 1, 'monitor', 'created', ?2)",
                params![FOREIGN.org_id, now - 366 * 86_400],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let (pre, csrf) = pre_session(&app).await;
    for (candidate, expected) in [
        ("fixture-wrong-invitation-code", StatusCode::UNAUTHORIZED),
        (code, StatusCode::NO_CONTENT),
    ] {
        let response = send(
            &app,
            request(Method::POST, "/api/v1/auth/invitations/accept")
                .header(header::COOKIE, format!("{PRE_SESSION_COOKIE}={pre}"))
                .header(header::ORIGIN, ORIGIN)
                .header(CSRF_HEADER, &csrf),
            json!({"email":recipient, "password":PASSWORD, "code":candidate}),
        )
        .await;
        assert_eq!(response.status(), expected);
    }
    fixture
        .store
        .read(move |db| {
            let joined = db.query_row(
                "SELECT count(*) FROM account a JOIN membership m ON m.account_id = a.id
             JOIN invitation i ON i.org_id = m.org_id AND i.email = a.email
             WHERE m.org_id = ?1 AND m.role = 'viewer' AND a.email = ?2
               AND a.email_verified_at IS NOT NULL AND i.accepted_at IS NOT NULL",
                params![FOREIGN.org_id, recipient],
                |r| r.get::<_, i64>(0),
            )?;
            assert_eq!(joined, 1);
            Ok(())
        })
        .await
        .unwrap();

    let (stop, requested) = tokio::sync::watch::channel(false);
    let workers = tokio::spawn(runtime.run_workers(requested));
    eventually(async || {
        fixture
            .store
            .read(move |db| {
                Ok(db.query_row(
                    "SELECT resource FROM audit_event WHERE org_id = ?1",
                    [FOREIGN.org_id],
                    |r| r.get::<_, String>(0),
                )? == "invitation")
            })
            .await
            .unwrap()
    })
    .await;
    stop.send_replace(true);
    workers.await.unwrap();
}
