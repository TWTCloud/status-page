use askama::Template;
use aws_lc_rs::digest::{digest, SHA256};
use axum::body::{to_bytes, Body};
use axum::extract::FromRequestParts;
use axum::http::{header, HeaderMap, Method, Request, StatusCode, Uri};
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;
use twt_status::crypto::Key;
use twt_status::http::admin::contract::{
    AccessLookup, AdapterFuture, IdentityLookup, Membership, Organisation, Role, SessionIdentity, TokenIdentity,
    TokenScope,
};
use twt_status::http::admin::status_admin::{StatusNavigation, StatusSection};
use twt_status::http::admin::{
    self, append_audit, list_audit, write_once, AdminState, ApiProblem, AppShell, AuditAction, AuditFilter,
    AuditResource, BrowserForm, CursorCodec, IdempotencyRequest, Locale, MutationResponse, NavigationLink, OrgRequest,
    PageSize, Shell, CSRF_HEADER, ORGANISATION_HEADER, PRE_SESSION_COOKIE, SESSION_COOKIE,
};
use twt_status::http::{router, AppState};
use twt_status::import::{export, import};
use twt_status::store::{OrgScope, Store};
use url::Url;

#[test]
fn product_copy_uses_words_instead_of_dashes() {
    let forbidden = regex_automata::meta::Regex::new(concat!(
        r"(?i)[\x{2013}-\x{2015}]|&(?:[mn]dash|horbar|HorizontalLine);|&#(?:0*821[123]|x0*201[345]);?",
        r"|\\(?:u(?:201[345]|0000201[345]|\{0*201[345]\})|x(?:e2\\x80\\x9[345]|\{0*201[345]\})",
        r"|0{0,2}201[345](?:[^a-f0-9]|$)|342\\200\\22[345])|%e2%80%9[345]|%u201[345]",
    ))
    .unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut directories = ["templates", "src", "console/src", "web"]
        .map(|dir| root.join(dir))
        .to_vec();
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                if !matches!(name.as_ref(), "docs" | "migrations" | "node_modules")
                    && !path.ends_with("web/public-status/dist")
                    && !path.ends_with("web/public-status/src/generated")
                {
                    directories.push(path);
                }
            } else if kind.is_file()
                && !name.ends_with(".md")
                && !name.ends_with(".lock")
                && name != "package-lock.json"
            {
                let bytes = std::fs::read(&path).unwrap();
                let Ok(source) = std::str::from_utf8(&bytes) else {
                    continue;
                };
                for (line_number, line) in source.lines().enumerate() {
                    // These email separators are punctuation outside a date or time range.
                    if path.ends_with("src/subscribers/message.rs")
                        && matches!(
                            line.trim(),
                            "subject: one_line(&format!(\"[{}] {} \u{2013} {status}\", news.page, news.incident)),"
                                | "\"{} \u{2013} {}\\r\\n\\r\\n{}\\r\\n\","
                                | "subject: one_line(&format!(\"[{page}] {name} \u{2013} {status}\")),"
                        )
                    {
                        continue;
                    }
                    assert!(
                        !forbidden.is_match(line),
                        "{}:{}: {line}",
                        path.strip_prefix(root).unwrap().display(),
                        line_number + 1
                    );
                }
            }
        }
    }
}

const DEFAULT: OrgScope = OrgScope { org_id: 1 };
const OTHER: OrgScope = OrgScope { org_id: 2 };

fn key() -> Key {
    Key::from_bytes(&[7; 32])
}

fn version(conn: &Connection) -> i64 {
    conn.pragma_query_value(None, "user_version", |row| row.get(0)).unwrap()
}

fn snapshot(dir: &Path, name: &str) -> Connection {
    Connection::open_with_flags(dir.join(name), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

fn private_dir() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

async fn phase_one_fixture() -> (TempDir, Value, Vec<u8>) {
    let dir = private_dir();
    let store = Store::open_phase_one_fixture(dir.path()).await.unwrap();
    let mut input = tempfile::NamedTempFile::new().unwrap();
    let push = format!("sp_{}", "z".repeat(43));
    write!(
        input,
        "{}",
        json!({
            "notifications": [{"name": "Alerts", "type": "webhook", "url": "https://example.org/hook"}],
            "monitors": [
                {"name": "Push", "kind": {"type": "push"}, "token": push, "notifications": ["Alerts"]},
                {"name": "Site", "kind": {"type": "http", "spec": {"url": "https://example.com"}}}
            ]
        })
    )
    .unwrap();
    import(&store, &key(), input.path()).await.unwrap();
    store
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO heartbeat VALUES ('fixture-beat', 1, 1, 42, 1, 'Up', 7, 0, 0, 0);
                 INSERT INTO stat_minutely (org_id, monitor_id, timestamp, up) VALUES (1, 1, 0, 1);
                 INSERT INTO notification_outbox
                    (org_id, notification_id, monitor_id, payload, created_at, next_attempt_at)
                 VALUES (1, 1, 1, '{}', 42, 43);
                 UPDATE api_token SET expires_at = 3600, last_used_at = 42 WHERE scope = 'push';
                 INSERT INTO cert_notice (org_id, monitor_id, fingerprint, days)
                 VALUES (1, 2, 'fixture-fingerprint', 7);",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let document = export(&DEFAULT, &store, &key()).await.unwrap();
    let hash = digest(&SHA256, push.as_bytes()).as_ref().to_vec();
    (dir, document, hash)
}

#[tokio::test]
async fn upgrade_preserves_phase_one_data_and_push_hashes() {
    let (dir, before, expected_hash) = phase_one_fixture().await;
    let store = Store::open(dir.path()).await.unwrap();
    assert_eq!(export(&DEFAULT, &store, &key()).await.unwrap(), before);
    store
        .read(move |conn| {
            assert_eq!(version(conn), i64::from(Store::SCHEMA_VERSION));
            let binding = conn.query_row(
                "SELECT org_id, monitor_id, hash, expires_at, last_used_at, revoked_at
                 FROM api_token WHERE scope = 'push'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get::<_, Option<i64>>(5)?,
                    ))
                },
            )?;
            assert_eq!(binding, (1_i64, 1_i64, expected_hash, 3600_i64, 42_i64, None));
            let counts = conn.query_row(
                "SELECT (SELECT count(*) FROM heartbeat WHERE uuid = 'fixture-beat'),
                        (SELECT up FROM stat_minutely WHERE monitor_id = 1),
                        (SELECT count(*) FROM notification_outbox WHERE monitor_id = 1),
                        (SELECT count(*) FROM monitor_notification WHERE monitor_id = 1),
                        (SELECT days FROM cert_notice WHERE fingerprint = 'fixture-fingerprint')",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )?;
            assert_eq!(counts, (1_i64, 1_i64, 1_i64, 1_i64, 7_i64));
            assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
            Ok(())
        })
        .await
        .unwrap();
    let backup = dir.path().join("backup.sqlite3");
    store.backup(&backup).await.unwrap();
    assert_eq!(
        version(&Connection::open(&backup).unwrap()),
        i64::from(Store::SCHEMA_VERSION)
    );

    let before_upgrade = dir.path().join("before-0003.sqlite3");
    let original = std::fs::read(&before_upgrade).unwrap();
    // An application row added after the upgrade must never get into the snapshot.
    store
        .write(|tx| {
            tx.execute("INSERT INTO setting VALUES ('fixture-setting', 'after')", [])?;
            Ok(())
        })
        .await
        .unwrap();
    drop(store);
    let reopened = Store::open(dir.path()).await.unwrap();
    reopened.check().await.unwrap();
    assert_eq!(std::fs::read(before_upgrade).unwrap(), original);
}

#[tokio::test]
async fn bootstrap_schema_snapshots_before_upgrade() {
    let dir = private_dir();
    let store = Store::open(dir.path()).await.unwrap();
    for (name, expected_version, table) in [
        ("before-0001.sqlite3", 0, "organization"),
        ("before-0002.sqlite3", 1, "cert_notice"),
        ("before-0003.sqlite3", 2, "account"),
        ("before-0004.sqlite3", 3, "monitor_tls"),
        ("before-0005.sqlite3", 4, "status_page"),
        ("before-0006.sqlite3", 5, "incident"),
        ("before-0007.sqlite3", 6, "collector_revision"),
        ("before-0008.sqlite3", 7, "collector_receipt"),
    ] {
        let conn = snapshot(dir.path(), name);
        assert_eq!(version(&conn), expected_version);
        let integrity: String = conn.pragma_query_value(None, "quick_check", |row| row.get(0)).unwrap();
        assert_eq!(integrity, "ok");
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = ?1)",
                [table],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!exists);
    }
    store
        .read(|conn| {
            assert_eq!(version(conn), i64::from(Store::SCHEMA_VERSION));
            assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
            Ok(())
        })
        .await
        .unwrap();
}

#[test]
fn cursor_is_bound_to_org_and_query() {
    let codec = CursorCodec::new(key());
    let cursor = codec
        .encode(DEFAULT, "monitors", b"active=true", &(42_i64, 7_i64))
        .unwrap();
    assert_eq!(
        codec
            .decode::<(i64, i64)>(DEFAULT, "monitors", b"active=true", &cursor)
            .unwrap(),
        (42, 7)
    );
    for (scope, resource, filter) in [
        (OTHER, "monitors", b"active=true".as_slice()),
        (DEFAULT, "audit", b"active=true".as_slice()),
        (DEFAULT, "monitors", b"active=false".as_slice()),
    ] {
        assert_eq!(
            codec
                .decode::<(i64, i64)>(scope, resource, filter, &cursor)
                .unwrap_err(),
            ApiProblem::not_found()
        );
    }
    let corrupt = format!("{}{}", if cursor.starts_with('A') { 'B' } else { 'A' }, &cursor[1..]);
    assert_eq!(
        codec
            .decode::<(i64, i64)>(DEFAULT, "monitors", b"active=true", &corrupt)
            .unwrap_err(),
        ApiProblem::not_found()
    );
    assert!(PageSize::new(Some(0)).is_err());
    assert!(PageSize::new(Some(101)).is_err());
}

struct FixtureAccess;

fn organisation(slug: &str) -> Option<Organisation> {
    let scope = match slug {
        "default" => DEFAULT,
        "other" => OTHER,
        _ => return None,
    };
    Some(Organisation {
        scope,
        slug: slug.into(),
        name: "<org>".into(),
    })
}

fn hash(value: &str) -> [u8; 32] {
    digest(&SHA256, value.as_bytes()).as_ref().try_into().unwrap()
}

impl IdentityLookup for FixtureAccess {
    fn session(&self, digest: [u8; 32], _now: i64) -> AdapterFuture<'_, Option<SessionIdentity>> {
        Box::pin(async move {
            Ok((digest == hash("fixture-session")).then(|| SessionIdentity {
                account_id: 7,
                locale: Locale::Fr,
                time_zone: "UTC".into(),
                platform_admin: false,
                verified_email: None,
                confirmation: Default::default(),
                reauthenticated_at: None,
            }))
        })
    }

    fn pre_session(&self, digest: [u8; 32], _now: i64) -> AdapterFuture<'_, bool> {
        Box::pin(async move { Ok(digest == hash("fixture-pre-session")) })
    }
}

impl AccessLookup for FixtureAccess {
    fn membership(&self, account_id: i64, slug: &str, _now: i64) -> AdapterFuture<'_, Option<Membership>> {
        let membership = (account_id == 7 && slug == "default").then(|| Membership {
            organisation: organisation(slug).unwrap(),
            permissions: Role::Owner.permissions(),
        });
        Box::pin(async move { Ok(membership) })
    }

    fn bearer(&self, digest: [u8; 32], _now: i64) -> AdapterFuture<'_, Option<TokenIdentity>> {
        Box::pin(async move {
            Ok((digest == hash("sp_fixture")).then(|| TokenIdentity {
                id: 8,
                organisation: organisation("default").unwrap(),
                scope: TokenScope::Write,
                issuer_permissions: Some(Role::Owner.permissions()),
            }))
        })
    }
}

fn state(store: Store) -> AdminState {
    let mut state = AdminState::new(store).with_security(key(), Url::parse("https://example.com").unwrap());
    state.identity = Arc::new(FixtureAccess);
    state.access = Arc::new(FixtureAccess);
    state
}

fn mutation_request(request: &OrgRequest, body: &[u8], path: &'static str) -> IdempotencyRequest {
    let mut headers = HeaderMap::new();
    headers.insert("idempotency-key", "fixture-key".parse().unwrap());
    IdempotencyRequest::from_request(request.actor(), &Method::POST, &Uri::from_static(path), &headers, body)
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn idempotent_writes_commit_at_most_once() {
    let dir = private_dir();
    let store = Store::open(dir.path()).await.unwrap();
    let app = Router::new()
        .route("/api/v1/fixture", post(mutate_fixture))
        .route("/api/v1/once", post(issue_fixture))
        .with_state(state(store.clone()));
    let write = |path, body: &'static str| {
        app.clone().oneshot(
            Request::post(path)
                .header(header::AUTHORIZATION, "Bearer sp_fixture")
                .body(Body::from(body))
                .unwrap(),
        )
    };
    let (first, second) = tokio::join!(
        write("/api/v1/fixture", "matching"),
        write("/api/v1/fixture", "matching")
    );
    for response in [first.unwrap(), second.unwrap()] {
        assert_eq!(response.status(), StatusCode::CREATED);
        assert_eq!(json_body(response).await, json!({"accepted": true}));
    }
    let conflict = write("/api/v1/fixture", "different").await.unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert_eq!(conflict.headers()[header::CONTENT_TYPE], "application/problem+json");
    assert_eq!(
        write("/api/v1/once", "matching").await.unwrap().status(),
        StatusCode::CREATED
    );
    let replay = write("/api/v1/once", "matching").await.unwrap();
    assert_eq!(replay.status(), StatusCode::CONFLICT);
    assert_eq!(json_body(replay).await["code"], "already_issued");

    let events = list_audit(&store, DEFAULT, AuditFilter::default(), None, PageSize::default())
        .await
        .unwrap();
    assert_eq!(events.entries.len(), 1);
    assert!(
        list_audit(&store, OTHER, AuditFilter::default(), None, PageSize::default())
            .await
            .unwrap()
            .entries
            .is_empty()
    );
    store
        .read(|conn| {
            let notes: i64 = conn.query_row(
                "SELECT count(*) FROM setting WHERE key = 'fixture-mutation'",
                [],
                |row| row.get(0),
            )?;
            let completion_only: i64 = conn.query_row(
                "SELECT count(*) FROM idempotency_record WHERE path = '/api/v1/once' AND response_json IS NULL",
                [],
                |row| row.get(0),
            )?;
            assert_eq!((notes, completion_only), (1, 1));
            Ok(())
        })
        .await
        .unwrap();
}

async fn mutate_fixture(
    axum::extract::State(state): axum::extract::State<AdminState>,
    request: OrgRequest,
    body: String,
) -> Result<axum::response::Response, ApiProblem> {
    let key = mutation_request(&request, body.as_bytes(), "/api/v1/fixture");
    let actor = request.actor().clone();
    let outcome = write_once(&state.store, Some(key), state.now(), move |tx| {
        tx.execute("INSERT INTO setting VALUES ('fixture-mutation', 'yes')", [])
            .map_err(twt_status::error::Error::from)?;
        append_audit(tx, &actor, AuditResource::Monitor, Some(1), AuditAction::Paused, 42)?;
        Ok(MutationResponse::json(StatusCode::CREATED, json!({"accepted": true})))
    })
    .await?;
    Ok(outcome.response)
}

async fn issue_fixture(
    axum::extract::State(state): axum::extract::State<AdminState>,
    request: OrgRequest,
    body: String,
) -> Result<axum::response::Response, ApiProblem> {
    use axum::response::IntoResponse;
    let key = mutation_request(&request, body.as_bytes(), "/api/v1/once");
    let outcome = write_once(&state.store, Some(key), state.now(), move |_| {
        Ok(MutationResponse::OneTime(
            (StatusCode::CREATED, "fixture-response").into_response(),
        ))
    })
    .await?;
    Ok(outcome.response)
}

#[derive(Template)]
#[template(path = "admin/base.html")]
struct AppPage<'a> {
    shell: AppShell<'a>,
}

#[derive(Template)]
#[template(path = "admin/auth_base.html")]
struct AuthPage<'a> {
    shell: Shell<'a>,
}

#[tokio::test]
async fn catalogues_cover_the_same_keys() {
    assert!(Locale::En.messages().keys().eq(Locale::Fr.messages().keys()));
    assert_eq!(Locale::from_language_tag("fr-CA"), Locale::Fr);
    assert_eq!(Locale::from_language_tag("es"), Locale::En);
    assert_eq!(Locale::Fr.format_count(1234), "1\u{202f}234");
    assert_eq!(Locale::En.format_count(1234), "1,234");
    let zone = "Europe/Paris".parse().unwrap();
    assert_eq!(
        Locale::Fr.format_datetime(0, zone).as_deref(),
        Some("01/01/1970 01:00 +01:00")
    );
    assert_eq!(
        Locale::En.format_datetime(0, zone).as_deref(),
        Some("Jan 01, 1970, 01:00 +01:00")
    );
    let dir = private_dir();
    let state = state(Store::open(dir.path()).await.unwrap());
    let (mut parts, ()) = Request::get("/api/v1/monitors")
        .header(header::COOKIE, format!("{SESSION_COOKIE}=fixture-session"))
        .header(ORGANISATION_HEADER, "default")
        .body(())
        .unwrap()
        .into_parts();
    let request = OrgRequest::from_request_parts(&mut parts, &state).await.unwrap();
    for locale in [Locale::En, Locale::Fr] {
        let shell = Shell {
            locale,
            title: "<fixture>",
            home_href: "/app",
            csrf_token: Some("fixture-csrf"),
        };
        let auth = AuthPage { shell }.render().unwrap();
        let item = NavigationLink {
            href: "/app/o/default/monitors",
            label: locale.text("nav.monitors"),
            current: true,
        };
        let navigation = StatusNavigation::new(&state, request.actor(), locale, Some(StatusSection::Monitors));
        let app = AppPage {
            shell: AppShell {
                page: shell,
                navigation: &navigation,
                breadcrumbs: &[item],
                account: None,
                sign_out: Some("/app/sign-out"),
            },
        }
        .render()
        .unwrap();
        for html in [&auth, &app] {
            assert!(html.contains(&format!("lang=\"{}\"", locale.code())));
            assert!(html.contains(locale.text("shell.skip_link")));
            assert!(html.contains("&#60;fixture&#62;"));
            assert!(html.contains("/assets/admin/admin.css"));
            assert!(!html.contains("shell."));
        }
        assert!(app.contains("&#60;org&#62;"));
        assert!(app.contains(locale.text("nav.monitors")));
        assert!(app.contains("name=\"csrf_token\" value=\"fixture-csrf\""));
    }
}

async fn json_body(response: axum::response::Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}

#[tokio::test]
async fn partial_router_preserves_health_and_push() {
    let dir = private_dir();
    let store = Store::open(dir.path()).await.unwrap();
    let app = router(AppState { store: store.clone() });
    let request = |method: Method, path| {
        app.clone()
            .oneshot(Request::builder().method(method).uri(path).body(Body::empty()).unwrap())
    };
    let health = request(Method::GET, "/healthz").await.unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    assert_eq!(json_body(health).await, json!({"database": "ok"}));

    let doc = request(Method::GET, "/api/v1/openapi.json").await.unwrap();
    assert_eq!(doc.status(), StatusCode::OK);
    assert_eq!(json_body(doc).await["openapi"], "3.1.0");
    let css = request(Method::GET, "/assets/admin/admin.css").await.unwrap();
    assert_eq!(css.status(), StatusCode::OK);
    assert_eq!(
        &to_bytes(css.into_body(), 64 * 1024).await.unwrap()[..],
        include_bytes!("../assets/admin/admin.css")
    );
    let tokens = request(Method::GET, "/assets/admin/ui-tokens.css").await.unwrap();
    assert_eq!(tokens.status(), StatusCode::OK);
    assert_eq!(tokens.headers()[header::CONTENT_TYPE], "text/css; charset=utf-8");
    assert_eq!(
        &to_bytes(tokens.into_body(), 64 * 1024).await.unwrap()[..],
        include_bytes!("../web/public-status/ui-tokens.css")
    );
    for css in [
        include_str!("../assets/admin/admin.css"),
        include_str!("../assets/admin/pages.css"),
        include_str!("../assets/admin/page_layout.css"),
    ] {
        assert!(
            !css.contains("data:"),
            "the content security policy blocks data: images"
        );
    }

    // A3 may add GET at this path, but the POST belongs to the Phase 1 engine.
    let push = request(Method::POST, "/api/v1/monitors/1/heartbeats").await.unwrap();
    if Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/engine/push.rs")
        .is_file()
    {
        assert_eq!(push.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(push.headers()[header::CONTENT_TYPE], "application/problem+json");
    } else {
        assert!(matches!(
            push.status(),
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
        ));
        let push_fixture = Router::new()
            .route(
                "/api/v1/monitors/{id}/heartbeats",
                post(|headers: HeaderMap| async move {
                    if headers
                        .get(header::AUTHORIZATION)
                        .is_some_and(|value| value == "Bearer sp_fixture")
                    {
                        StatusCode::NO_CONTENT
                    } else {
                        StatusCode::UNAUTHORIZED
                    }
                }),
            )
            .merge(admin::router(AdminState::new(store)));
        let response = push_fixture
            .oneshot(
                Request::post("/api/v1/monitors/1/heartbeats")
                    .header(header::AUTHORIZATION, "Bearer sp_fixture")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }
    if !admin::REGISTERED_FEATURES.contains(&"access") {
        assert_eq!(
            request(Method::GET, "/api/v1/members").await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
    }
}

#[derive(Deserialize)]
struct Change {
    enabled: bool,
}

#[tokio::test]
async fn request_guards_bind_scope_and_check_browser_mutations() {
    async fn scoped(request: OrgRequest) -> Json<i64> {
        Json(request.actor().scope().org_id)
    }
    async fn change(BrowserForm { form, .. }: BrowserForm<OrgRequest, Change>) -> Json<bool> {
        Json(form.enabled)
    }
    async fn pre_auth(_: admin::PreSessionRequest) -> StatusCode {
        StatusCode::NO_CONTENT
    }
    let dir = private_dir();
    let store = Store::open(dir.path()).await.unwrap();
    let app = Router::new()
        .route("/api/v1/fixture", get(scoped).post(scoped))
        .route("/app/o/{slug}/fixture", get(scoped).post(change))
        .route("/app/sign-in", post(pre_auth))
        .with_state(state(store));
    let cookie = format!("{SESSION_COOKIE}=fixture-session");
    let bearer = "Bearer sp_fixture";
    let csrf = admin::csrf_token("fixture-session");
    let request = |method, path: &str, headers: &[(&str, &str)], body: Body| {
        let mut req = Request::builder().method(method).uri(path);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        app.clone().oneshot(req.body(body).unwrap())
    };
    let bearer_headers = [("authorization", bearer)];
    let cookie_headers = [("cookie", cookie.as_str())];
    assert_eq!(
        request(Method::GET, "/api/v1/fixture", &bearer_headers, Body::empty())
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    for headers in [
        [("authorization", bearer), ("x-organisation", "other")],
        [("cookie", cookie.as_str()), ("x-organisation", "missing")],
    ] {
        let response = request(Method::GET, "/api/v1/fixture", &headers, Body::empty())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(json_body(response).await["code"], "not_found");
    }
    assert_eq!(
        request(
            Method::GET,
            "/api/v1/fixture",
            &[("cookie", cookie.as_str()), ("authorization", bearer)],
            Body::empty()
        )
        .await
        .unwrap()
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            Method::GET,
            "/api/v1/fixture?access_token=fixture",
            &bearer_headers,
            Body::empty()
        )
        .await
        .unwrap()
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(Method::GET, "/app/o/default/fixture", &cookie_headers, Body::empty())
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        request(Method::GET, "/app/o/other/fixture", &cookie_headers, Body::empty())
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let api_headers = [
        ("cookie", cookie.as_str()),
        ("x-organisation", "default"),
        (CSRF_HEADER, csrf.expose()),
    ];
    assert_eq!(
        request(Method::POST, "/api/v1/fixture", &api_headers, Body::empty())
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let form_headers = [
        ("cookie", cookie.as_str()),
        ("origin", "https://example.com"),
        ("content-type", "application/x-www-form-urlencoded"),
    ];
    let form = format!("csrf_token={}&enabled=true", csrf.expose());
    assert_eq!(
        request(Method::POST, "/app/o/default/fixture", &form_headers, Body::from(form))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let pre_cookie = format!("{PRE_SESSION_COOKIE}=fixture-pre-session");
    let pre_headers = [
        ("cookie", pre_cookie.as_str()),
        ("origin", "https://example.com"),
        (CSRF_HEADER, csrf.expose()),
    ];
    assert_eq!(
        request(Method::POST, "/app/sign-in", &pre_headers, Body::empty())
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
}
