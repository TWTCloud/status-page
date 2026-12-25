use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{header, request::Builder, Method, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use rusqlite::params;
use serde_json::{json, Value};
use status_page::collector_contract::{HEARTBEATS_PATH, MONITORS_PATH};
use status_page::crypto::{Key, Secret};
use status_page::engine::{Beat, Sink, Status};
use status_page::http::admin::identity::Identity;
use status_page::http::admin::runtime::Runtime;
use status_page::http::admin::{credential_digest, csrf_token, CSRF_HEADER, ORGANISATION_HEADER, SESSION_COOKIE};
use status_page::monitor::{repo, Kind, Monitor, Timing};
use status_page::phase3::Phase3;
use status_page::platform_control::PlatformControl;
use status_page::public_snapshot::Clock;
use status_page::settings::Settings;
use status_page::settings::SettingsSource;
use status_page::store::{OrgScope, Store, StoreSink};
use status_page::updates::{installed_version, CheckState, Release, UpdateService};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

#[path = "pages_admin_acceptance/browser.rs"]
mod browser;

const NOW: i64 = 1_797_242_400; // 2026-12-14 10:00 UTC
const START: &str = "2026-12-14T12:00:00Z";
const END: &str = "2026-12-14T12:45:00Z";
const ADMIN: &str = "/app/o/default";
const PUBLIC: &str = "/p/example-services";
const SCOPE: OrgScope = OrgScope { org_id: 1 };

const PAGE_TITLE: &str = "Services publics";
const COMPONENTS: [&str; 3] = ["Messagerie", "Espace client", "Composant privé"];
const PRIVATE: [&str; 6] = [
    "Sonde interne A",
    "Sonde interne B",
    "Sonde interne C",
    "https://example.net/private-probe",
    "Private probe result",
    "Fixture private operator reason",
];

const OWNER: usize = 0;
const EDITOR_FR: usize = 1;
const EDITOR_EN: usize = 2;
const VIEWER: usize = 3;
const ACCOUNTS: [(&str, &str, &str); 4] = [
    ("owner@example.org", "owner", "en"),
    ("editor-fr@example.org", "editor", "fr"),
    ("editor-en@example.org", "editor", "en"),
    ("viewer@example.org", "viewer", "fr"),
];

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    runtime: Runtime,
    app: Router,
    origin: String,
    now: Arc<AtomicI64>,
    credentials: [String; ACCOUNTS.len()],
    password: Secret,
    monitors: [i64; 3],
    rule: i64,
}

impl Fixture {
    async fn new(origin: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let store = Store::open(&data).await.unwrap();
        let key = Key::from_bytes(&[13; 32]);
        let password = Secret::new(Uuid::new_v4().to_string());
        let owner = Identity::new(store.clone(), key.clone(), vec![])
            .bootstrap_admin(ACCOUNTS[OWNER].0, password.clone(), NOW)
            .await
            .unwrap();
        let credentials: [String; ACCOUNTS.len()] = std::array::from_fn(|_| Uuid::new_v4().to_string());
        let digests = credentials.each_ref().map(|value| credential_digest(value));
        store
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other workspace', ?1)",
                    [NOW],
                )?;
                tx.execute(
                    "INSERT INTO membership VALUES (2, ?1, 'owner', ?2)",
                    params![owner, NOW],
                )?;
                for (index, (email, role, locale)) in ACCOUNTS.into_iter().enumerate() {
                    let account = if index == OWNER {
                        owner
                    } else {
                        let account: i64 = tx.query_row(
                            "INSERT INTO account (email, password_hash, created_at, locale, time_zone)
                             SELECT ?1, password_hash, ?2, ?3, 'UTC' FROM account WHERE id = ?4 RETURNING id",
                            params![email, NOW, locale, owner],
                            |row| row.get(0),
                        )?;
                        tx.execute(
                            "INSERT INTO membership VALUES (1, ?1, ?2, ?3)",
                            params![account, role, NOW],
                        )?;
                        account
                    };
                    tx.execute(
                        "INSERT INTO account_session
                         (account_id, token_hash, authenticated_at, created_at, last_seen_at, preferred_org_id)
                         VALUES (?1, ?2, ?3, ?3, ?3, 1)",
                        params![account, digests[index].as_slice(), NOW],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();

        let mut monitors = [0; 3];
        for (index, name) in PRIVATE[..3].iter().enumerate() {
            let monitor = repo::create(
                &SCOPE,
                &store,
                &key,
                Monitor {
                    id: 0,
                    org_id: SCOPE.org_id,
                    name: (*name).into(),
                    description: None,
                    active: true,
                    location_id: 1,
                    kind: Kind::Http(serde_json::from_value(json!({"url": PRIVATE[3]})).unwrap()),
                    timing: Timing::default(),
                    parent: None,
                    upside_down: false,
                    expiry_notification: false,
                    notifications: vec![],
                },
            )
            .await
            .unwrap();
            StoreSink::new(store.clone())
                .record(
                    Beat {
                        uuid: Uuid::new_v4(),
                        org_id: SCOPE.org_id,
                        monitor_id: monitor.id,
                        time: NOW - 1,
                        status: Status::Up,
                        msg: PRIVATE[4].into(),
                        ping_ms: Some(12),
                        important: true,
                        duration_s: 0,
                        retries: 0,
                    },
                    None,
                )
                .await
                .unwrap();
            monitors[index] = monitor.id;
        }

        let settings: Settings = serde_json::from_value(json!({
            "listen": "127.0.0.1:0", "public_url": origin,
            "data_dir": data, "secret_key_file": dir.path().join("key"),
        }))
        .unwrap();
        let now = Arc::new(AtomicI64::new(NOW));
        let test_clock = now.clone();
        let clock: Clock = Arc::new(move || test_clock.load(Ordering::Relaxed));
        let runtime = Runtime::new_with_clock(store.clone(), key.clone(), &settings, None, clock.clone())
            .await
            .unwrap();
        let (control, _changes) = PlatformControl::new(SettingsSource::default(), store.clone(), key.clone());
        let updates = UpdateService::new(store.clone(), settings.data_dir.clone()).with_fixture(
            CheckState::Checked {
                at: NOW,
                release: Release {
                    version: "99.0.0-test.42".into(),
                    image: status_page::update_docker::OFFICIAL_IMAGE.into(),
                    digest: format!("sha256:{}", "a".repeat(64)),
                    notes: "Fictitious release notes".into(),
                    revision: None,
                },
            },
            status_page::update_docker::DockerAvailability::default(),
            None,
        );
        let runtime = runtime.with_platform_control(control).with_updates(updates);
        let phase3 = Phase3::new(store.clone(), &key, origin.parse().unwrap(), vec![], None, clock).unwrap();
        let app = runtime.router_with_phase3(&phase3).unwrap();
        let mut f = Self {
            _dir: dir,
            store,
            runtime,
            app,
            origin: origin.into(),
            now,
            credentials,
            password,
            monitors,
            rule: 0,
        };
        let rule = f
            .api(
                Method::POST,
                "/api/v1/maintenances",
                json!({
                    "name": "Règle interne du calendrier", "monitor_ids": [monitors[0]],
                    "schedule": {"kind": "single", "starts": "2026-12-14T12:00", "duration_minutes": 45},
                }),
            )
            .await;
        assert_eq!(rule.status(), StatusCode::CREATED);
        f.rule = serde_json::from_str::<Value>(&body(rule).await).unwrap()["id"]
            .as_i64()
            .unwrap();
        f
    }

    fn request(&self, method: Method, path: &str, account: Option<usize>) -> Builder {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, url::Url::parse(&self.origin).unwrap().authority())
            .extension(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 42000))));
        if let Some(account) = account {
            request.header(
                header::COOKIE,
                format!("{SESSION_COOKIE}={}", self.credentials[account]),
            )
        } else {
            request
        }
    }

    async fn api(&self, method: Method, path: &str, data: Value) -> Response {
        send(
            &self.app,
            self.request(method, path, Some(OWNER))
                .header(ORGANISATION_HEADER, "default")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ORIGIN, &self.origin)
                .header(CSRF_HEADER, csrf_token(&self.credentials[OWNER]).expose()),
            Body::from(data.to_string()),
        )
        .await
    }
}

async fn send(app: &Router, request: Builder, body: Body) -> Response {
    app.clone().oneshot(request.body(body).unwrap()).await.unwrap()
}

async fn body(response: Response) -> String {
    String::from_utf8(to_bytes(response.into_body(), 2_000_000).await.unwrap().to_vec()).unwrap()
}

fn sidebar(html: &str) -> &str {
    html.split_once(r#"<aside class="rail""#)
        .unwrap()
        .1
        .split_once("</aside>")
        .unwrap()
        .0
}

fn sidebar_navigation(html: &str) -> &str {
    sidebar(html)
        .split_once("<nav")
        .unwrap()
        .1
        .split_once("</nav>")
        .unwrap()
        .0
}

fn sidebar_routes(nav: &str) -> Vec<&str> {
    nav.split("<a href=\"")
        .skip(1)
        .map(|link| link.split_once('"').unwrap().0)
        .collect()
}

#[tokio::test]
async fn every_organisation_screen_shows_the_same_sidebar_for_a_role() {
    let f = Fixture::new("https://example.com").await;
    let screens = [
        ("monitors", VIEWER),
        ("pages", VIEWER),
        ("incidents", VIEWER),
        ("maintenances", VIEWER),
        ("notifications", VIEWER),
        ("collectors", VIEWER),
        ("members", OWNER),
        ("tokens", OWNER),
        ("settings", OWNER),
        ("audit", OWNER),
    ];
    for role in [VIEWER, OWNER] {
        let mut expected: Option<Vec<String>> = None;
        for (screen, required) in screens {
            if role == VIEWER && required == OWNER {
                continue;
            }
            let path = format!("{ADMIN}/{screen}");
            let reply = send(&f.app, f.request(Method::GET, &path, Some(role)), Body::empty()).await;
            assert_eq!(reply.status(), StatusCode::OK, "{path}");
            let html = body(reply).await;
            let nav = sidebar_navigation(&html);
            let links: Vec<String> = sidebar_routes(nav).into_iter().map(str::to_owned).collect();
            assert!(nav.contains(&format!(r#"href="{path}" aria-current="page""#)), "{path}");
            assert_eq!(nav.matches("aria-current").count(), 1, "{path}");
            assert_eq!(nav.contains("nav-platform-heading"), role == OWNER, "{path}");
            assert_eq!(&links, expected.get_or_insert_with(|| links.clone()), "{path}");
            assert_eq!(
                links.contains(&format!("{ADMIN}/members")),
                role == OWNER,
                "{path} offers a screen this role cannot open"
            );
            assert!(html.contains(r#"class="account-link" href="/app/account""#), "{path}");
            assert!(sidebar(&html).contains(r#"action="/app/sign-out""#), "{path}");
            assert!(
                sidebar(&html).contains(r#"class="org-link" href="/app/organisations""#),
                "{path}"
            );
        }
        let links = expected.unwrap();
        for path in ["/platform/settings", "/platform/collectors", "/app/platform/updates"] {
            let reply = send(&f.app, f.request(Method::GET, path, Some(role)), Body::empty()).await;
            if role == VIEWER {
                assert_eq!(reply.status(), StatusCode::FORBIDDEN, "{path}");
                assert!(!links.contains(&path.to_owned()));
                continue;
            }
            assert_eq!(reply.status(), StatusCode::OK, "{path}");
            let html = body(reply).await;
            let nav = sidebar_navigation(&html);
            assert!(nav.contains(r#"id="nav-platform-heading">Platform</h2>"#));
            assert!(nav.contains(&format!(r#"href="{path}" aria-current="page""#)));
            assert_eq!(nav.matches("aria-current").count(), 1);
            assert_eq!(sidebar_routes(nav), links);
        }
    }

    // An organisation owner can still lack platform administration rights.
    f.store
        .write(|tx| {
            tx.execute(
                "UPDATE account SET platform_admin = 0 WHERE email = ?1",
                [ACCOUNTS[OWNER].0],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let path = format!("{ADMIN}/monitors");
    let reply = send(&f.app, f.request(Method::GET, &path, Some(OWNER)), Body::empty()).await;
    assert_eq!(reply.status(), StatusCode::OK);
    let html = body(reply).await;
    let nav = sidebar_navigation(&html);
    assert!(!nav.contains("nav-platform-heading"));
    assert!(sidebar_routes(nav).contains(&"/app/o/default/settings"));
}

#[tokio::test]
async fn update_actions_require_a_platform_admin_and_csrf() {
    let f = Fixture::new("https://example.com").await;
    let path = "/app/platform/updates";
    let response = send(&f.app, f.request(Method::GET, path, Some(OWNER)), Body::empty()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = body(response).await;
    assert!(html.contains(installed_version()));
    assert!(html.contains("Fictitious release notes"));

    for (action, data) in [
        ("check", ""),
        ("settings", "enabled=false"),
        ("apply", "confirm=true&digest=foreign"),
        ("collectors", "collector=10"),
    ] {
        let path = format!("{path}/{action}");
        let request = |account| {
            f.request(Method::POST, &path, Some(account))
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::ORIGIN, &f.origin)
        };
        let response = send(&f.app, request(OWNER), Body::from(data)).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{action} without CSRF");
        let token = csrf_token(&f.credentials[VIEWER]);
        let response = send(
            &f.app,
            request(VIEWER),
            Body::from(format!("csrf_token={}&{data}", token.expose())),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "{action} by an organisation viewer"
        );
    }
}

#[tokio::test]
async fn collectors_are_asked_to_update_after_a_confirmation() {
    let f = Fixture::new("https://example.com").await;
    f.store
        .write(|tx| {
            for (id, name, options) in [(10, "Rouen", r#"["self-update"]"#), (11, "Lyon", "[]")] {
                tx.execute(
                    "INSERT INTO location (id, org_id, name, kind) VALUES (?1, 1, ?2, 'agent')",
                    params![id, name],
                )?;
                tx.execute(
                    "INSERT INTO collector_contact (collector_id, last_contact_at, binary_version, capabilities_json)
                     VALUES (?1, ?2, '0.0.1', ?3)",
                    params![
                        id,
                        NOW,
                        format!(r#"{{"binary_version":"0.0.1","kinds":[],"options":{options}}}"#)
                    ],
                )?;
            }
            tx.execute(
                "INSERT INTO location (id, org_id, name, kind) VALUES (12, 1, 'Nice', 'agent')",
                [],
            )?;
            tx.execute(
                "INSERT INTO collector_contact (collector_id, last_contact_at, binary_version, capabilities_json)
                 VALUES (12, ?1, '999.0.0', ?2)",
                params![
                    NOW,
                    r#"{"binary_version":"999.0.0","kinds":[],"options":["self-update"]}"#
                ],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let path = "/app/platform/updates";
    let page = || async {
        let response = send(&f.app, f.request(Method::GET, path, Some(OWNER)), Body::empty()).await;
        assert_eq!(response.status(), StatusCode::OK);
        body(response).await
    };
    let html = page().await;
    assert!(html.contains("name=\"collector\" value=\"10\""));
    assert!(!html.contains("name=\"collector\" value=\"11\""), "no update access");
    assert!(
        html.contains("status-page-collector-11"),
        "the command stays for the others"
    );
    assert!(!html.contains("status-page-collector-10"));
    // A newer collector is offered neither the button nor a command that would take it back.
    assert!(!html.contains("name=\"collector\" value=\"12\""));
    assert!(!html.contains("status-page-collector-12"));
    assert!(html.contains("This collector is newer than the server"));

    let request = |data: &str| {
        let request = f
            .request(Method::POST, "/app/platform/updates/collectors", Some(OWNER))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::ORIGIN, &f.origin);
        let token = csrf_token(&f.credentials[OWNER]);
        send(
            &f.app,
            request,
            Body::from(format!("csrf_token={}&{data}", token.expose())),
        )
    };
    let orders = || async {
        f.store
            .read(|db| {
                let mut query = db.prepare("SELECT collector_id, version, failed_at FROM collector_update")?;
                let rows = query.query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                    ))
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    };

    let refused = request("collector=10").await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let html = body(refused).await;
    assert!(html.contains("/app/account/reauthenticate?return_to=/app/platform/updates"));
    assert_eq!(orders().await, []);

    f.store
        .write(|tx| {
            tx.execute("UPDATE account_session SET reauthenticated_at = ?1", [NOW])?;
            Ok(())
        })
        .await
        .unwrap();
    let asked = request("collector=10").await;
    assert_eq!(asked.status(), StatusCode::SEE_OTHER);
    assert_eq!(orders().await, [(10, installed_version().to_owned(), None)]);
    let audited: i64 = f
        .store
        .read(|db| {
            Ok(db.query_row(
                "SELECT COUNT(*) FROM platform_audit_event
                 WHERE resource = 'collector' AND resource_id = 10 AND action = 'update_requested'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(audited, 1);
    assert!(page().await.contains("Update requested"));

    f.store
        .write(|tx| {
            tx.execute("UPDATE collector_update SET failed_at = ?1, reason = 'exited'", [NOW])?;
            Ok(())
        })
        .await
        .unwrap();
    let html = page().await;
    assert!(html.contains("The update of this collector failed."));
    assert!(html.contains("the new collector stopped"));

    let all = request("").await;
    assert_eq!(all.status(), StatusCode::SEE_OTHER);
    assert_eq!(orders().await, [(10, installed_version().to_owned(), None)]);
}

#[tokio::test]
async fn manual_update_check_reports_the_version_and_uses_the_account_time_zone() {
    let f = Fixture::new("https://example.test").await;
    f.store
        .write(|tx| {
            tx.execute(
                "UPDATE account SET time_zone = 'Europe/Paris' WHERE email = ?1",
                [ACCOUNTS[OWNER].0],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let checked = send(
        &f.app,
        f.request(Method::POST, "/app/platform/updates/check", Some(OWNER))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(header::ORIGIN, &f.origin),
        Body::from(format!("csrf_token={}", csrf_token(&f.credentials[OWNER]).expose())),
    )
    .await;
    assert_eq!(checked.status(), StatusCode::SEE_OTHER);
    let location = checked.headers()[header::LOCATION].to_str().unwrap();
    assert_eq!(location, "/app/platform/updates?checked=1");
    let result = send(&f.app, f.request(Method::GET, location, Some(OWNER)), Body::empty()).await;
    assert_eq!(result.status(), StatusCode::OK);
    let html = body(result).await;
    assert!(html.contains("role=\"status\" aria-atomic=\"true\">Update available · 99.0.0-test.42</p>"));
    assert!(html.contains("datetime=\"2026-12-14T10:00:00+00:00\">Dec 14, 2026, 11:00 +01:00</time>"));
}

#[tokio::test]
async fn composed_and_partial_routers_keep_their_routes_and_scope_the_status_links() {
    let f = Fixture::new("https://example.com").await;
    let partial = f.runtime.router();
    for (app, installed) in [(&f.app, true), (&partial, false)] {
        for (path, account) in [
            (format!("{ADMIN}/monitors"), VIEWER),
            (format!("{ADMIN}/maintenances"), EDITOR_FR),
            (format!("{ADMIN}/notifications"), OWNER),
            (format!("{ADMIN}/collectors"), VIEWER),
            (format!("{ADMIN}/members"), OWNER),
            (format!("{ADMIN}/tokens"), OWNER),
            (format!("{ADMIN}/settings"), OWNER),
            (format!("{ADMIN}/audit"), OWNER),
            ("/platform/collectors".to_owned(), OWNER),
            ("/app/organisations".to_owned(), VIEWER),
            ("/app/account".to_owned(), VIEWER),
            ("/app/account/reauthenticate".to_owned(), VIEWER),
        ] {
            let reply = send(app, f.request(Method::GET, &path, Some(account)), Body::empty()).await;
            assert_eq!(reply.status(), StatusCode::OK, "{path}");
            let html = body(reply).await;
            for section in ["pages", "incidents"] {
                assert_eq!(
                    sidebar(&html).contains(&format!(r#"href="{ADMIN}/{section}""#)),
                    installed,
                    "{path} / {section}"
                );
            }
            if path.ends_with("/maintenances") {
                assert_eq!(
                    html.contains(&format!(r#"href="{ADMIN}/maintenances/{}/announcements""#, f.rule)),
                    installed
                );
                assert_eq!(html.contains(">Annoncer</a>"), installed);
            }
        }

        for (method, path, account, expected) in [
            (Method::GET, "/healthz", None, StatusCode::OK),
            (Method::GET, "/api/v1/collectors", Some(OWNER), StatusCode::OK),
            (
                Method::GET,
                "/app/o/default/pages",
                Some(VIEWER),
                if installed {
                    StatusCode::OK
                } else {
                    StatusCode::NOT_FOUND
                },
            ),
            (
                Method::GET,
                "/api/v1/pages",
                Some(OWNER),
                if installed {
                    StatusCode::OK
                } else {
                    StatusCode::NOT_FOUND
                },
            ),
            (
                Method::GET,
                MONITORS_PATH,
                None,
                if installed {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::NOT_FOUND
                },
            ),
            (
                Method::POST,
                HEARTBEATS_PATH,
                None,
                if installed {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::NOT_FOUND
                },
            ),
        ] {
            let request = f.request(method, path, account).header(ORGANISATION_HEADER, "default");
            assert_eq!(send(app, request, Body::empty()).await.status(), expected, "{path}");
        }
    }

    let response = f
        .api(
            Method::POST,
            "/api/v1/pages",
            json!({"title":PAGE_TITLE, "slug":"example-services"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = serde_json::from_str::<Value>(&body(response).await).unwrap()["id"]
        .as_i64()
        .unwrap();
    let proof = csrf_token(&f.credentials[VIEWER]);
    let foreign = send(
        &f.app,
        f.request(Method::POST, "/api/v1/pages", Some(OWNER))
            .header(ORGANISATION_HEADER, "other")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, &f.origin)
            .header(CSRF_HEADER, csrf_token(&f.credentials[OWNER]).expose()),
        Body::from(json!({"title":"Other workspace", "slug":"other-services"}).to_string()),
    )
    .await;
    assert_eq!(foreign.status(), StatusCode::CREATED);
    let foreign = serde_json::from_str::<Value>(&body(foreign).await).unwrap()["id"]
        .as_i64()
        .unwrap();
    let viewer_post = |page, origin| {
        f.request(Method::POST, &format!("{ADMIN}/pages/{page}/publish"), Some(VIEWER))
            .header(header::ORIGIN, origin)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
    };
    let form = || Body::from(serde_urlencoded::to_string([("csrf_token", proof.expose())]).unwrap());
    assert_eq!(
        send(&f.app, viewer_post(id, f.origin.as_str()), form()).await.status(),
        StatusCode::FORBIDDEN
    );
    let wrong_org = send(&f.app, viewer_post(foreign, f.origin.as_str()), form()).await;
    let missing = send(&f.app, viewer_post(i64::MAX, f.origin.as_str()), form()).await;
    assert_eq!(wrong_org.status(), StatusCode::NOT_FOUND);
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(body(wrong_org).await, body(missing).await);
    assert_eq!(
        send(&f.app, viewer_post(foreign, "https://example.net"), form())
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let response = f
        .api(Method::POST, &format!("/api/v1/pages/{id}/publish"), Value::Null)
        .await;
    assert!(response.status().is_success());
    for path in [
        format!("{PUBLIC}/"),
        format!("{PUBLIC}/summary.json"),
        format!("{PUBLIC}/incidents.json"),
    ] {
        assert_eq!(
            send(&f.app, f.request(Method::GET, &path, None), Body::empty())
                .await
                .status(),
            StatusCode::OK,
            "{path}"
        );
        assert_eq!(
            send(&partial, f.request(Method::GET, &path, None), Body::empty())
                .await
                .status(),
            StatusCode::NOT_FOUND,
            "{path}"
        );
        assert_eq!(
            send(&f.app, f.request(Method::POST, &path, None), Body::empty())
                .await
                .status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{path}"
        );
    }

    let response = send(
        &f.app,
        f.request(Method::GET, "/app/o/other/monitors", Some(OWNER)),
        Body::empty(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let html = body(response).await;
    assert!(sidebar(&html).contains(r#"href="/app/o/other/pages""#));
    assert!(!sidebar(&html).contains(r#"href="/app/o/default/pages""#));
    let before = send(
        &f.app,
        f.request(Method::GET, "/app/account", Some(VIEWER)),
        Body::empty(),
    )
    .await;
    assert!(sidebar(&body(before).await).contains(r#"href="/app/o/default/pages""#));
    f.store
        .write(|tx| {
            tx.execute(
                "DELETE FROM membership WHERE account_id = (SELECT id FROM account WHERE email = ?1)",
                [ACCOUNTS[VIEWER].0],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let after = send(
        &f.app,
        f.request(Method::GET, "/app/account", Some(VIEWER)),
        Body::empty(),
    )
    .await;
    assert_eq!(after.status(), StatusCode::OK);
    assert!(!sidebar(&body(after).await).contains(r#"href="/app/o/default/pages""#));
}
