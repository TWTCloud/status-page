use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use status_page::collector_contract::{KINDS_HEADER, MONITORS_PATH, PROTOCOL_HEADER, VERSION_HEADER};
use status_page::crypto::{Key, Secret};
use status_page::http::admin::identity::Identity;
use status_page::http::admin::runtime::Runtime;
use status_page::http::admin::{credential_digest, csrf_token, CSRF_HEADER, ORGANISATION_HEADER, SESSION_COOKIE};
use status_page::phase3::Phase3;
use status_page::platform_control::PlatformControl;
use status_page::platform_settings::{complete_setup_in, PlatformOidc, PlatformSmtp};
use status_page::public_snapshot::Clock;
use status_page::settings::SettingsSource;
use status_page::store::Store;
use std::sync::Arc;
use tower::ServiceExt;

const NOW: i64 = 1_800_000_000;
const ORIGIN: &str = "https://status.example.com";
const DASHBOARD: &str = "/app/o/default/monitors";
const RENAMED: &str = "/app/o/example/monitors";
const DISMISS: &str = "/app/o/example/monitors/getting-started/dismiss";
const COOKIE: &str = "example-setup-owner-session";

async fn app(store: &Store, key: &Key, platform: &PlatformControl) -> Router {
    let persisted = platform.current().await.unwrap();
    let mut config = platform.source().resolve(&persisted).unwrap();
    config.settings.public_url = ORIGIN.parse().unwrap();
    config.settings.auth = Some(config.auth);
    let clock: Clock = Arc::new(|| NOW);
    let runtime = Runtime::new_with_clock(store.clone(), key.clone(), &config.settings, config.smtp, clock.clone())
        .await
        .unwrap();
    let phase3 = Phase3::new(store.clone(), key, config.settings.public_url, vec![], None, clock).unwrap();
    runtime
        .with_platform_control(platform.clone())
        .router_with_phase3(&phase3)
        .unwrap()
}

async fn request(app: &Router, path: &str, data: Option<Value>, expected: StatusCode) -> String {
    let mut request = Request::builder()
        .uri(path)
        .header(header::HOST, "status.example.com")
        .header(header::COOKIE, format!("{SESSION_COOKIE}={COOKIE}"));
    let body = if let Some(data) = data {
        request = request.method(Method::POST).header(header::ORIGIN, ORIGIN);
        let token = csrf_token(COOKIE);
        if path == DISMISS {
            request = request.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
            Body::from(format!("csrf_token={}", token.expose()))
        } else {
            request = request
                .header(CSRF_HEADER, token.expose())
                .header(ORGANISATION_HEADER, "default")
                .header(header::CONTENT_TYPE, "application/json");
            if path.ends_with("/pair") {
                request = request.header("idempotency-key", "pair-example-collector");
            }
            if data.is_null() {
                Body::empty()
            } else {
                Body::from(data.to_string())
            }
        }
    } else {
        Body::empty()
    };
    let response = app.clone().oneshot(request.body(body).unwrap()).await.unwrap();
    let status = response.status();
    let html = String::from_utf8(to_bytes(response.into_body(), 2_000_000).await.unwrap().to_vec()).unwrap();
    assert_eq!(status, expected, "{path}: {html}");
    html
}

fn checklist(html: &str) -> Option<&str> {
    Some(html.split_once("id=\"getting-started\"")?.1.split_once("</section>")?.0)
}

async fn progress(app: &Router, completed: &[bool; 6]) {
    let html = request(app, DASHBOARD, None, StatusCode::OK).await;
    let section = checklist(&html).unwrap();
    assert!(section.contains("Getting started"));
    assert!(section.contains("Hide getting started"));
    let links = [
        "/app/o/default/monitors/new",
        "/app/o/default/collectors/new",
        "/app/o/default/pages",
        "/platform/settings#platform-smtp-heading",
        "/app/o/default/notifications#new-channel",
        "/platform/settings#platform-oidc-heading",
    ];
    let rows = section.split("<li ").skip(1).collect::<Vec<_>>();
    assert_eq!(rows.len(), completed.len());
    assert!(rows[1].contains("Install a collector on another machine"));
    for ((row, href), done) in rows.into_iter().zip(links).zip(completed) {
        assert!(row.contains(&format!("href=\"{href}\"")));
        assert!(row.contains(if *done {
            "class=\"status up\">Done"
        } else {
            "class=\"status paused\">To do"
        }));
    }
}

#[tokio::test]
async fn post_setup_checklist_tracks_configuration_and_remembers_dismissal() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(&directory.path().join("data")).await.unwrap();
    let key = Key::from_bytes(&[13; 32]);
    let owner = Identity::new(store.clone(), key.clone(), vec![])
        .bootstrap_admin("owner@example.com", Secret::new("example owner password"), NOW)
        .await
        .unwrap();
    store
        .write(move |tx| {
            tx.execute(
                "INSERT INTO account_session
             (account_id, token_hash, authenticated_at, created_at, last_seen_at, reauthenticated_at, preferred_org_id)
             VALUES (?1, ?2, ?3, ?3, ?3, ?3, 1)",
                (owner, credential_digest(COOKIE).as_slice(), NOW),
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let (platform, _changes) = PlatformControl::new(SettingsSource::default(), store.clone(), key.clone());
    let initial = app(&store, &key, &platform).await;
    assert!(checklist(&request(&initial, DASHBOARD, None, StatusCode::OK).await).is_none());
    store.write(|tx| complete_setup_in(tx)).await.unwrap();
    progress(&initial, &[false, false, false, false, false, false]).await;
    request(&initial, "/app/o/default/collectors/new", None, StatusCode::OK).await;

    let collector = request(
        &initial,
        "/api/v1/collectors",
        Some(json!({ "name": "Example remote collector" })),
        StatusCode::CREATED,
    )
    .await;
    let collector: Value = serde_json::from_str(&collector).unwrap();
    let id = collector["id"].as_i64().unwrap();
    progress(&initial, &[false, false, false, false, false, false]).await;
    let credential = request(
        &initial,
        &format!("/api/v1/collectors/{id}/pair"),
        Some(json!({})),
        StatusCode::CREATED,
    )
    .await;
    let credential: Value = serde_json::from_str(&credential).unwrap();
    let token = credential["token"].as_str().unwrap();
    progress(&initial, &[false, false, false, false, false, false]).await;
    let poll = Request::get(MONITORS_PATH)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(PROTOCOL_HEADER, "1")
        .header(VERSION_HEADER, "1.2.3")
        .header(KINDS_HEADER, "http")
        .body(Body::empty())
        .unwrap();
    assert_eq!(initial.clone().oneshot(poll).await.unwrap().status(), StatusCode::OK);
    progress(&initial, &[false, true, false, false, false, false]).await;

    request(
        &initial,
        "/api/v1/monitors",
        Some(json!({
            "kind": { "type": "push" }, "name": "Example job", "active": false,
        })),
        StatusCode::CREATED,
    )
    .await;
    progress(&initial, &[true, true, false, false, false, false]).await;

    let draft = request(
        &initial,
        "/api/v1/pages",
        Some(json!({
            "title": "Example service", "slug": "example-service", "visibility": "public", "locale": "en",
        })),
        StatusCode::CREATED,
    )
    .await;
    let draft: Value = serde_json::from_str(&draft).unwrap();
    progress(&initial, &[true, true, false, false, false, false]).await;
    let page = draft["id"].as_i64().unwrap();
    request(
        &initial,
        &format!("/api/v1/pages/{page}/publish"),
        Some(Value::Null),
        StatusCode::OK,
    )
    .await;
    progress(&initial, &[true, true, true, false, false, false]).await;

    request(
        &initial,
        "/api/v1/notifications",
        Some(json!({
            "type": "telegram", "name": "Example Telegram", "secrets": {
                "bot_token": "123:example-bot", "chat_id": "-1000123456789",
            },
        })),
        StatusCode::CREATED,
    )
    .await;
    progress(&initial, &[true, true, true, false, true, false]).await;

    let mut settings = platform.current().await.unwrap();
    settings.smtp = Some(PlatformSmtp {
        host: "smtp.example.com".into(),
        from: "status@example.com".into(),
        tls: Default::default(),
        port: None,
        username: None,
        password: None,
    });
    settings.save(&store, &key).await.unwrap();
    let with_smtp = app(&store, &key, &platform).await;
    progress(&with_smtp, &[true, true, true, true, true, false]).await;

    let mut settings = platform.current().await.unwrap();
    settings.oidc = Some(PlatformOidc {
        name: "example".into(),
        issuer: "https://identity.example.com/".parse().unwrap(),
        client_id: "example-client".into(),
        label: None,
        client_secret: Secret::new("fictitious-oidc-secret"),
    });
    settings.save(&store, &key).await.unwrap();
    let complete = app(&store, &key, &platform).await;
    assert!(checklist(&request(&complete, DASHBOARD, None, StatusCode::OK).await).is_none());

    let mut settings = platform.current().await.unwrap();
    settings.oidc = None;
    settings.save(&store, &key).await.unwrap();
    let incomplete = app(&store, &key, &platform).await;
    progress(&incomplete, &[true, true, true, true, true, false]).await;
    store
        .write(|tx| {
            tx.execute("UPDATE organization SET slug = 'example' WHERE slug = 'default'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let renamed = request(&incomplete, RENAMED, None, StatusCode::OK).await;
    let section = checklist(&renamed).unwrap();
    assert!(section.contains("href=\"/app/o/example/collectors/new\""));
    assert!(section.contains("href=\"/app/o/example/notifications#new-channel\""));
    request(&incomplete, DISMISS, Some(Value::Null), StatusCode::SEE_OTHER).await;
    let restarted = app(&store, &key, &platform).await;
    assert!(checklist(&request(&restarted, RENAMED, None, StatusCode::OK).await).is_none());
}
