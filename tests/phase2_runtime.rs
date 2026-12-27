use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{header, Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use rusqlite::params;
use serde_json::{json, Value};
use status_page::clock;
use status_page::crypto::{Key, Secret};
use status_page::http::admin::contract::Role;
use status_page::http::admin::runtime::Runtime;
use status_page::http::admin::{credential_digest, csrf_token, CSRF_HEADER, PRE_SESSION_COOKIE, SESSION_COOKIE};
use status_page::monitor::{repo, HttpSpec, Kind, Monitor, Timing};
use status_page::settings::{load_settings, Settings};
use status_page::store::{OrgScope, Store};
use std::net::SocketAddr;
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

#[path = "phase2_runtime/routes.rs"]
mod routes;

#[path = "phase2_runtime/browser.rs"]
mod browser;

const LOCAL: OrgScope = OrgScope { org_id: 1 };
const FOREIGN: OrgScope = OrgScope { org_id: 2 };
const ORIGIN: &str = "https://example.com";
const EMAIL: &str = "operator@example.com";
const PASSWORD: &str = "fixture-only administrator password";

#[test]
fn create_admin_requires_at_least_twelve_characters() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings.json");
    std::fs::write(
        &settings,
        json!({
            "public_url": ORIGIN,
            "data_dir": dir.path().join("data"),
            "secret_key_file": dir.path().join("data").join("instance.key"),
        })
        .to_string(),
    )
    .unwrap();
    let password_file = tempfile::NamedTempFile::new_in(&dir).unwrap();
    let create = |password: &str| {
        std::fs::write(password_file.path(), format!("{password}\n")).unwrap();
        std::process::Command::new(env!("CARGO_BIN_EXE_status-page"))
            .args(["create-admin", "--email", EMAIL, "--password-file"])
            .arg(password_file.path())
            .arg("--settings")
            .arg(&settings)
            .output()
            .unwrap()
    };
    let short = create("example-123");
    assert!(!short.status.success());
    assert!(String::from_utf8_lossy(&short.stderr).contains("validation"));
    let accepted = create("example-1234");
    assert!(
        accepted.status.success(),
        "{}",
        String::from_utf8_lossy(&accepted.stderr)
    );
}

struct Fixture {
    _dir: TempDir,
    store: Store,
    key: Key,
    settings: Settings,
}

impl Fixture {
    async fn new(smtp: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let settings_path = dir.path().join("settings.json");
        std::fs::write(
            &settings_path,
            json!({
                "listen": "127.0.0.1:0", "public_url": ORIGIN,
                "data_dir": data, "secret_key_file": dir.path().join("key"), "smtp": smtp,
            })
            .to_string(),
        )
        .unwrap();
        let settings = load_settings(&settings_path).unwrap();
        let store = Store::open(&data).await.unwrap();
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other', ?1)",
                    [clock::now()],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        Self {
            _dir: dir,
            store,
            key: Key::from_bytes(&[17; 32]),
            settings,
        }
    }

    async fn runtime(&self) -> Runtime {
        Runtime::new(
            self.store.clone(),
            self.key.clone(),
            &self.settings,
            self.settings.smtp_transport().unwrap(),
        )
        .await
        .unwrap()
    }

    async fn session(&self, role: Role) -> String {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let credential = format!("fixture-session-{id}");
        let digest = credential_digest(&credential);
        self.store
            .write(move |tx| {
                let now = clock::now();
                let account: i64 = tx.query_row(
                    "INSERT INTO account (email, password_hash, created_at) VALUES (?1, '', ?2) RETURNING id",
                    params![format!("{id}@example.net"), now],
                    |row| row.get(0),
                )?;
                tx.execute(
                    "INSERT INTO membership VALUES (?1, ?2, ?3, ?4)",
                    params![LOCAL.org_id, account, role.key(), now],
                )?;
                tx.execute(
                    "INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at)
                     VALUES (?1, ?2, ?3, ?3, ?3)",
                    params![account, digest, now],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        credential
    }

    async fn monitor(&self, scope: OrgScope, name: &str, kind: Kind, parent: Option<i64>) -> Monitor {
        repo::create(
            &scope,
            &self.store,
            &self.key,
            Monitor {
                id: 0,
                org_id: scope.org_id,
                name: name.into(),
                description: None,
                active: true,
                location_id: 1,
                kind,
                timing: Timing {
                    interval: 20,
                    retry_interval: 20,
                    timeout: 2,
                    ..Timing::default()
                },
                parent,
                upside_down: false,
                expiry_notification: false,
                notifications: Vec::new(),
            },
        )
        .await
        .unwrap()
    }

    async fn token(&self, session: &str, scope: &str, monitor: Option<i64>) -> String {
        let secret = format!("sp_{}", uuid::Uuid::new_v4().simple());
        self.store
            .write({
                let session_digest = credential_digest(session);
                let token_digest = credential_digest(&secret);
                let scope = scope.to_owned();
                move |tx| {
                    let agent = if scope == "agent" {
                        Some(tx.query_row(
                            "INSERT INTO location (org_id, name, kind) VALUES (?1, 'Fixture collector', 'agent') RETURNING id",
                            [LOCAL.org_id], |r| r.get::<_, i64>(0),
                        )?)
                    } else {
                        None
                    };
                    tx.execute(
                        "INSERT INTO api_token (org_id, hash, name, scope, monitor_id, agent_id, issued_by, created_at)
                         SELECT ?1, ?2, 'Fixture', ?3, ?4, ?5, account_id, ?6 FROM account_session WHERE token_hash = ?7",
                        params![LOCAL.org_id, token_digest, scope, monitor, agent, clock::now(), session_digest],
                    )?;
                    Ok(())
                }
            })
            .await
            .unwrap();
        secret
    }
}

fn request(method: Method, path: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .extension(ConnectInfo("192.0.2.1:4080".parse::<SocketAddr>().unwrap()))
}

fn session_request(method: Method, path: &str, cookie: &str) -> axum::http::request::Builder {
    request(method, path)
        .header(header::COOKIE, format!("{SESSION_COOKIE}={cookie}"))
        .header(header::ORIGIN, ORIGIN)
        .header("X-Organisation", "default")
        .header(CSRF_HEADER, csrf_token(cookie).expose())
}

async fn send(app: &Router, builder: axum::http::request::Builder, payload: Value) -> Response {
    app.clone()
        .oneshot(
            builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn body(response: Response) -> String {
    String::from_utf8(to_bytes(response.into_body(), 2_000_000).await.unwrap().to_vec()).unwrap()
}

async fn json_body(response: Response) -> Value {
    serde_json::from_str(&body(response).await).unwrap()
}

fn cookie(response: &Response, name: &str) -> String {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .find_map(|value| {
            value
                .to_str()
                .ok()?
                .strip_prefix(name)?
                .strip_prefix('=')?
                .split(';')
                .next()
                .map(str::to_owned)
        })
        .filter(|value| !value.is_empty())
        .unwrap()
}

async fn push(app: &Router, monitor: i64, token: &str) -> StatusCode {
    send(
        app,
        request(Method::POST, &format!("/api/v1/monitors/{monitor}/heartbeats"))
            .header(header::AUTHORIZATION, format!("Bearer {token}")),
        json!({"status": "down"}),
    )
    .await
    .status()
}

async fn eventually(mut condition: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(8), async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("runtime condition reached");
}

#[tokio::test]
async fn maintenance_reaches_every_beat_path() {
    let fixture = Fixture::new(Value::Null).await;
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = upstream.local_addr().unwrap();
    let group = fixture.monitor(LOCAL, "Parent", Kind::Group, None).await;
    let nested = fixture.monitor(LOCAL, "Nested", Kind::Group, Some(group.id)).await;
    let probe = fixture
        .monitor(
            LOCAL,
            "HTTP",
            Kind::Http(HttpSpec::new(format!("http://{address}").parse().unwrap())),
            Some(nested.id),
        )
        .await;
    let pushed = fixture.monitor(LOCAL, "Push", Kind::Push, Some(group.id)).await;
    let timer = fixture.monitor(LOCAL, "Push timer", Kind::Push, Some(group.id)).await;
    let ids = [group.id, nested.id, probe.id, pushed.id, timer.id];
    fixture.store.write(move |tx| {
        tx.execute(
            "INSERT INTO maintenance (org_id, name, kind, started_at, created_at) VALUES (?1, 'Work', 'manual', ?2, ?2)",
            params![LOCAL.org_id, clock::now() - 10],
        )?;
        tx.execute("INSERT INTO maintenance_monitor VALUES (?1, last_insert_rowid(), ?2)", params![LOCAL.org_id, group.id])?;
        Ok(())
    }).await.unwrap();
    let owner = fixture.session(Role::Owner).await;
    let token = fixture.token(&owner, "push", Some(pushed.id)).await;
    let runtime = fixture.runtime().await;
    let app = runtime.router();
    let channel = send(
        &app,
        session_request(Method::POST, "/api/v1/notifications", &owner),
        json!({"name":"Maintenance channel", "type":"webhook", "secrets":{"url":"https://example.net/hook"}, "monitor_ids":ids}),
    )
    .await;
    assert_eq!(channel.status(), StatusCode::CREATED);
    runtime.start_checks().await.unwrap();
    assert_eq!(push(&app, pushed.id, &token).await, StatusCode::NO_CONTENT);
    let test = send(
        &app,
        session_request(Method::POST, &format!("/api/v1/monitors/{}/test", probe.id), &owner),
        json!({}),
    )
    .await;
    assert_eq!(test.status(), StatusCode::OK);
    assert_eq!(json_body(test).await["code"], "maintenance");

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(21)).await;
    tokio::time::resume();
    eventually(async || {
        fixture
            .store
            .read(move |db| {
                Ok(ids.into_iter().all(|id| {
                    db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM heartbeat WHERE org_id = ?1 AND monitor_id = ?2)",
                        params![LOCAL.org_id, id],
                        |row| row.get::<_, bool>(0),
                    )
                    .unwrap()
                }))
            })
            .await
            .unwrap()
    })
    .await;
    fixture
        .store
        .read(|db| {
            let statuses = db.query_row(
                "SELECT count(DISTINCT status), min(status), (SELECT count(*) FROM notification_outbox)
             FROM heartbeat WHERE org_id = ?1",
                [LOCAL.org_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)),
            )?;
            assert_eq!(statuses, (1, 3, 0));
            Ok(())
        })
        .await
        .unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(100), upstream.accept())
        .await
        .is_err());
    let end = send(
        &app,
        session_request(Method::POST, "/api/v1/maintenances/1/end", &owner),
        json!({}),
    )
    .await;
    assert_eq!(end.status(), StatusCode::OK);
    assert_eq!(push(&app, pushed.id, &token).await, StatusCode::NO_CONTENT);
    fixture
        .store
        .read(move |db| {
            let changed = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM heartbeat WHERE org_id = ?1 AND monitor_id = ?2 AND status = 0)",
                params![LOCAL.org_id, pushed.id],
                |row| row.get::<_, bool>(0),
            )?;
            assert!(changed);
            Ok(())
        })
        .await
        .unwrap();
    runtime.registry().stop_all().await;
}

#[tokio::test]
async fn committed_monitor_changes_converge() {
    let fixture = Fixture::new(Value::Null).await;
    let monitor = fixture.monitor(LOCAL, "Push", Kind::Push, None).await;
    let owner = fixture.session(Role::Owner).await;
    let token = fixture.token(&owner, "push", Some(monitor.id)).await;
    let runtime = fixture.runtime().await;
    runtime.start_checks().await.unwrap();
    let app = runtime.router();
    let item = format!("/api/v1/monitors/{}", monitor.id);
    let pause = format!("{item}/pause");
    let resume = format!("{item}/resume");
    let (a, b) = tokio::join!(
        send(
            &app,
            session_request(Method::PUT, &item, &owner),
            json!({"name":"Updated", "kind":{"type":"push"}, "active": true})
        ),
        send(&app, session_request(Method::POST, &pause, &owner), json!({})),
    );
    assert_eq!((a.status(), b.status()), (StatusCode::OK, StatusCode::OK));
    let committed = repo::get(&LOCAL, &fixture.store, &fixture.key, monitor.id)
        .await
        .unwrap();
    assert_eq!(committed.name, "Updated");
    let expected = if committed.active {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    };
    assert_eq!(push(&app, monitor.id, &token).await, expected);

    let (a, b) = tokio::join!(
        send(&app, session_request(Method::POST, &resume, &owner), json!({})),
        send(&app, session_request(Method::POST, &resume, &owner), json!({})),
    );
    assert_eq!((a.status(), b.status()), (StatusCode::OK, StatusCode::OK));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(21)).await;
    tokio::time::resume();
    assert_eq!(push(&app, monitor.id, &token).await, StatusCode::NO_CONTENT);
    assert_eq!(push(&app, monitor.id, &token).await, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        send(&app, session_request(Method::DELETE, &item, &owner), json!({}))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(push(&app, monitor.id, &token).await, StatusCode::UNAUTHORIZED);
    runtime.registry().stop_all().await;
}

/// The rules reach what the server itself runs: scheduled checks, tests by hand and alerts.
#[tokio::test]
async fn the_target_policy_reaches_every_way_out_of_the_server() {
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = target.local_addr().unwrap();
    let fixture = Fixture::new(Value::Null).await;
    let url = format!("http://{address}/").parse().unwrap();
    let probe = fixture
        .monitor(LOCAL, "HTTP", Kind::Http(HttpSpec::new(url)), None)
        .await;
    let owner = fixture.session(Role::Owner).await;
    let digest = credential_digest(&owner);
    fixture
        .store
        .write(move |tx| {
            tx.execute(
                "UPDATE account SET platform_admin = 1, email_verified_at = created_at
                 WHERE id = (SELECT account_id FROM account_session WHERE token_hash = ?1)",
                [digest],
            )?;
            tx.execute(
                "UPDATE account_session SET reauthenticated_at = ?2 WHERE token_hash = ?1",
                params![digest, clock::now()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let runtime = fixture.runtime().await;
    let app = runtime.router();
    let policy = send(
        &app,
        session_request(Method::PUT, "/api/v1/platform/target-policy", &owner),
        json!({"enabled": true, "denied_networks": []}),
    )
    .await;
    assert_eq!(policy.status(), StatusCode::OK);

    let test = send(
        &app,
        session_request(Method::POST, &format!("/api/v1/monitors/{}/test", probe.id), &owner),
        json!({}),
    )
    .await;
    assert_eq!(json_body(test).await["code"], "target_not_allowed");

    let channel = send(
        &app,
        session_request(Method::POST, "/api/v1/notifications", &owner),
        json!({"name": "Webhook", "type": "webhook", "secrets": {"url": format!("http://{address}/hook")}}),
    )
    .await;
    assert_eq!(channel.status(), StatusCode::CREATED);
    let channel = json_body(channel).await["id"].as_i64().unwrap();
    let queued = send(
        &app,
        session_request(Method::POST, &format!("/api/v1/notifications/{channel}/test"), &owner),
        json!({}),
    )
    .await;
    assert_eq!(queued.status(), StatusCode::ACCEPTED);

    runtime.start_checks().await.unwrap();
    let registry = runtime.registry().clone();
    let (stop, requested) = tokio::sync::watch::channel(false);
    let workers = tokio::spawn(runtime.run_workers(requested));
    let monitor = probe.id;
    eventually(async || {
        fixture
            .store
            .read(move |db| {
                Ok(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM heartbeat WHERE monitor_id = ?1 AND msg = 'target not allowed')
                        AND EXISTS(SELECT 1 FROM notification WHERE id = ?2 AND last_delivery_outcome = 'target_refused')",
                    [monitor, channel],
                    |row| row.get::<_, bool>(0),
                )?)
            })
            .await
            .unwrap()
    })
    .await;
    stop.send_replace(true);
    workers.await.unwrap();
    registry.stop_all().await;
    let contacted = tokio::time::timeout(Duration::from_millis(100), target.accept()).await;
    assert!(contacted.is_err(), "nothing reached the private address");
}

#[tokio::test]
async fn delivery_and_mail_do_not_block_checks() {
    let relay = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let webhook = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fixture = Fixture::new(json!({
        "host":"127.0.0.1", "port":relay.local_addr().unwrap().port(), "tls":"implicit", "from":"relay@example.com",
    }))
    .await;
    let probe = fixture.monitor(LOCAL, "Scheduled", Kind::Group, None).await;
    let monitor = fixture.monitor(LOCAL, "Push", Kind::Push, None).await;
    let owner = fixture.session(Role::Owner).await;
    let token = fixture.token(&owner, "push", Some(monitor.id)).await;
    let runtime = fixture.runtime().await;
    let app = runtime.router();

    let response = send(&app, session_request(Method::POST, "/api/v1/notifications", &owner), json!({
        "name":"Webhook", "type":"webhook", "secrets":{"url":format!("http://{}/hook", webhook.local_addr().unwrap())},
    })).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = json_body(response).await["id"].as_i64().unwrap();
    assert_eq!(
        send(
            &app,
            session_request(Method::POST, &format!("/api/v1/notifications/{id}/test"), &owner),
            json!({})
        )
        .await
        .status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        send(
            &app,
            session_request(Method::POST, "/api/v1/account/verification/send", &owner),
            json!({})
        )
        .await
        .status(),
        StatusCode::ACCEPTED
    );

    let registry = runtime.registry().clone();
    let (stop, requested) = tokio::sync::watch::channel(false);
    let workers = tokio::spawn(runtime.run_workers(requested));
    let (smtp_connection, webhook_connection) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(relay.accept(), webhook.accept())
    })
    .await
    .unwrap();
    let (_smtp_connection, _webhook_connection) = (smtp_connection.unwrap(), webhook_connection.unwrap());

    registry.start(probe.clone()).await.unwrap();
    registry.start(monitor.clone()).await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), push(&app, monitor.id, &token))
            .await
            .unwrap(),
        StatusCode::NO_CONTENT
    );
    let probe_id = probe.id;
    eventually(async || {
        fixture
            .store
            .read(move |db| {
                Ok(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM heartbeat WHERE org_id = ?1 AND monitor_id = ?2)",
                    params![LOCAL.org_id, probe_id],
                    |row| row.get::<_, bool>(0),
                )?)
            })
            .await
            .unwrap()
    })
    .await;
    stop.send_replace(true);
    workers.await.unwrap();
    registry.stop_all().await;
}
