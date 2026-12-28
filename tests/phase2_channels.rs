use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::IntoResponse;
use axum::Router;
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::params;
use rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::Write;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;
use tracing::instrument::WithSubscriber;
use twt_status::crypto::Key;
use twt_status::engine::{Beat, Notify, Sink, Status};
use twt_status::http::admin::{
    self,
    channels::OutboxDelivery,
    contract::{
        AccessLookup, AdapterFuture, IdentityLookup, Membership, Organisation, Role, SessionIdentity, TokenIdentity,
        TokenScope,
    },
    credential_digest, csrf_token,
    mail::{SmtpSettings, SmtpTransport},
    AdminState, Locale, SESSION_COOKIE,
};
use twt_status::import::{export, import};
use twt_status::notify::Worker;
use twt_status::store::{OrgScope, Store, StoreSink};
use twt_status::target_policy::{TargetRules, Targets};
use url::Url;

const API: &str = "/api/v1/notifications";
const APP: &str = "/app/o/default/notifications";
const NOW: i64 = 1_800_000_000;
const ADMIN: &str = "sp_fixture-administrator";
const VIEWER: &str = "sp_fixture-viewer";
const FOREIGN: &str = "sp_fixture-other";
const SESSION: &str = "fixture-browser-cookie";
const ORIGIN: &str = "https://example.org";
const RECIPIENT: &str = "fixture-recipient@example.com";
const SENDER: &str = "fixture-sender@example.net";
const SMTP_USER: &str = "fixture-smtp-user";
const SMTP_PASSWORD: &str = "fixture-smtp-password";
const BOT: &str = "123456:fixture-bot";
const CHAT: &str = "-10012345";
const TOPIC: &str = "fixture-topic";
const BEARER: &str = "fixture-ntfy-credential";
const TEST_TEXT: &str = "This is a test notification.";
const DEFAULT: OrgScope = OrgScope { org_id: 1 };

#[tokio::test]
async fn five_providers_map_payloads() {
    let http = HttpFixture::start([StatusCode::OK; 4]).await;
    let smtp = SmtpFixture::start("250 delivered").await;
    let fixture = Fixture::open().await;
    let mut worker = fixture
        .worker()
        .with_smtp(smtp.transport.clone())
        .with_telegram_api(http.url("/"))
        .unwrap();

    let configs = [
        ("email", json!({"recipient": RECIPIENT})),
        ("slack", json!({"url": http.url("/slack?key=fixture-slack")})),
        ("teams", json!({"url": http.url("/teams?key=fixture-teams")})),
        ("telegram", json!({"bot_token": BOT, "chat_id": CHAT})),
        (
            "ntfy",
            json!({"server": http.url("/ntfy"), "topic": TOPIC, "token": BEARER}),
        ),
    ];
    let mut ids = Vec::new();
    for (provider, secrets) in configs {
        let id = fixture.create(provider, secrets).await;
        assert_eq!(fixture.queue_test(id, ADMIN, None).await.0, StatusCode::ACCEPTED);
        ids.push(id);
    }
    worker.run_once(NOW).await.unwrap();
    for id in ids {
        let read = fixture.channel(id).await;
        assert_eq!(read["last_delivery_at"], NOW);
        assert_eq!(read["last_delivery_outcome"], "sent");
    }
    assert!(fixture.pending().await.is_empty());

    let received = smtp.capture().await;
    let requests = http.requests.lock().unwrap();
    let [slack, teams, telegram, ntfy] = requests.as_slice() else {
        panic!("one POST per HTTP provider");
    };
    for request in &*requests {
        assert_eq!(request.method, Method::POST);
        assert_eq!(request.headers[header::CONTENT_TYPE], "application/json");
        assert!(!request.body.to_string().contains(BOT));
        assert!(!request.body.to_string().contains(BEARER));
    }
    for request in [slack, teams, telegram] {
        assert!(!request.headers.contains_key(header::AUTHORIZATION));
    }
    assert_eq!(slack.target, "/slack?key=fixture-slack");
    assert_eq!(slack.body["text"], TEST_TEXT);
    assert_eq!(slack.body["mrkdwn"], false);
    assert_eq!(teams.target, "/teams?key=fixture-teams");
    assert_eq!(teams.body["type"], "message");
    let attachment = &teams.body["attachments"][0];
    assert_eq!(attachment["contentType"], "application/vnd.microsoft.card.adaptive");
    assert_eq!(attachment["content"]["type"], "AdaptiveCard");
    assert_eq!(attachment["content"]["body"][0]["text"], TEST_TEXT);
    assert_eq!(telegram.target, format!("/bot{BOT}/sendMessage"));
    assert_eq!(telegram.body["chat_id"], CHAT.parse::<i64>().unwrap());
    assert_eq!(telegram.body["text"], TEST_TEXT);
    assert_eq!(telegram.body["link_preview_options"]["is_disabled"], true);
    assert_eq!(ntfy.target, "/ntfy");
    assert_eq!(ntfy.headers[header::AUTHORIZATION], format!("Bearer {BEARER}"));
    assert_eq!(ntfy.body["topic"], TOPIC);
    assert_eq!(ntfy.body["message"], TEST_TEXT);

    assert!(received.commands[0].starts_with("EHLO "));
    let auth = received.commands[1].strip_prefix("AUTH PLAIN ").unwrap();
    assert_eq!(
        STANDARD.decode(auth).unwrap(),
        format!("\0{SMTP_USER}\0{SMTP_PASSWORD}").into_bytes()
    );
    assert!(received
        .commands
        .iter()
        .any(|line| line == &format!("MAIL FROM:<{SENDER}>")));
    assert!(received
        .commands
        .iter()
        .any(|line| line == &format!("RCPT TO:<{RECIPIENT}>")));
    assert!(received.commands.iter().any(|line| line == "DATA"));
    let (headers, message) = received.data.split_once("\r\n\r\n").unwrap();
    assert!(headers.lines().any(|line| line == "Subject: Status notification"));
    assert!(!headers.contains(SMTP_USER) && !headers.contains(SMTP_PASSWORD));
    let message = STANDARD.decode(message.lines().collect::<String>()).unwrap();
    assert_eq!(String::from_utf8(message).unwrap().trim(), TEST_TEXT);
}

#[tokio::test]
async fn self_hosted_and_push_providers_map_payloads() {
    const ROOM: &str = "!fixture-room:example.org";
    const NAME: &str = "Fixture *probe*";
    let http = HttpFixture::start([StatusCode::OK; 5]).await;
    let fixture = Fixture::open().await;
    let alias = json!({"type": "matrix", "name": "Alias", "secrets": {
        "server": "https://matrix.example.org", "access_token": "fixture-matrix", "room_id": "#room:example.org"
    }});
    let (status, problem) = fixture.json(Method::POST, API, ADMIN, None, alias).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(problem["errors"][0]["field"], "room_id");
    let probe = fixture.monitor(NAME).await;
    let configs = [
        (
            "gotify",
            json!({"server": http.url("/gotify/"), "app_token": "fixture-gotify"}),
        ),
        (
            "pushover",
            json!({"app_token": "fixture-pushover", "user_key": "fixture-user"}),
        ),
        (
            "matrix",
            json!({"server": http.url("/"), "access_token": "fixture-matrix", "room_id": ROOM}),
        ),
        (
            "google_chat",
            json!({"url": http.url("/chat?key=fixture-key&token=fixture-token")}),
        ),
        ("mattermost", json!({"url": http.url("/hooks/fixture-hook")})),
    ];
    let mut ids = Vec::new();
    for (provider, secrets) in configs {
        let id = fixture.create(provider, secrets).await;
        let (status, row) = fixture.patch(id, json!({"monitor_ids": [probe]})).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!row.to_string().contains("fixture-"));
        ids.push(id);
    }
    let beat = Beat {
        uuid: uuid::Uuid::new_v4(),
        org_id: DEFAULT.org_id,
        monitor_id: probe,
        time: NOW,
        status: Status::Down,
        msg: "timeout".into(),
        ping_ms: None,
        important: true,
        duration_s: 0,
        retries: 0,
    };
    StoreSink::new(fixture.store.clone())
        .record(beat, Some(Notify::Down))
        .await
        .unwrap();
    fixture
        .worker()
        .with_pushover_api(http.url("/pushover/"))
        .run_once(NOW)
        .await
        .unwrap();
    for id in ids {
        assert_eq!(fixture.channel(id).await["last_delivery_outcome"], "sent");
    }

    let requests = http.requests.lock().unwrap();
    let sent = |prefix: &str| {
        requests
            .iter()
            .find(|request| request.target.starts_with(prefix))
            .unwrap()
    };
    let gotify = sent("/gotify");
    assert_eq!(gotify.target, "/gotify/message");
    assert_eq!(gotify.headers["x-gotify-key"], "fixture-gotify");
    let text = gotify.body["message"].as_str().unwrap();
    assert!(text.contains("[Fixture *probe*] is down: timeout"));
    assert_eq!(gotify.body["priority"], 8);

    let pushover = sent("/pushover");
    assert_eq!(pushover.target, "/pushover/1/messages.json");
    assert_eq!(pushover.body["token"], "fixture-pushover");
    assert_eq!(pushover.body["user"], "fixture-user");
    assert_eq!(pushover.body["message"], text);

    let matrix = sent("/_matrix");
    assert_eq!(matrix.method, Method::PUT);
    assert!(matrix.target.starts_with(&format!(
        "/_matrix/client/v3/rooms/{ROOM}/send/m.room.message/status-page-{NOW}-"
    )));
    assert_eq!(matrix.headers[header::AUTHORIZATION], "Bearer fixture-matrix");
    assert_eq!(matrix.body, json!({"msgtype": "m.text", "body": text}));

    let chat = sent("/chat");
    assert_eq!(chat.target, "/chat?key=fixture-key&token=fixture-token");
    assert_eq!(chat.body, json!({"text": text}));
    let mattermost = sent("/hooks");
    assert!(mattermost.body["text"]
        .as_str()
        .unwrap()
        .contains("\\[Fixture \\*probe\\*\\] is down"));
}

#[tokio::test]
async fn provider_failures_redact_destinations() {
    let http = HttpFixture::start([StatusCode::FOUND, StatusCode::GONE, StatusCode::UNAUTHORIZED]).await;
    let smtp = SmtpFixture::start("550 rejected fixture-recipient@example.com").await;
    let fixture = Fixture::open().await;
    let hook = http.url("/fixture-webhook?private=fixture-query");
    let slack = fixture.create("slack", json!({"url": hook})).await;
    let ntfy = fixture
        .create(
            "ntfy",
            json!({"server": http.url("/fixture-ntfy"), "topic": TOPIC, "token": BEARER}),
        )
        .await;
    let telegram = fixture
        .create("telegram", json!({"bot_token": BOT, "chat_id": CHAT}))
        .await;
    let email = fixture.create("email", json!({"recipient": RECIPIENT})).await;
    for id in [slack, ntfy, telegram, email] {
        assert_eq!(fixture.queue_test(id, ADMIN, None).await.0, StatusCode::ACCEPTED);
    }

    let logs = TraceBuffer::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    fixture
        .worker()
        .with_smtp(smtp.transport.clone())
        .with_telegram_api(http.url("/"))
        .unwrap()
        .run_once(NOW)
        .with_subscriber(subscriber)
        .await
        .unwrap();
    smtp.capture().await;

    let expected = [
        (slack, "http_302"),
        (ntfy, "http_410"),
        (telegram, "http_401"),
        (email, "smtp_rejected"),
    ];
    let mut diagnostics = logs.contents();
    for (id, code) in expected {
        let row = fixture.channel(id).await;
        assert_eq!(row["last_delivery_outcome"], code);
        diagnostics.push_str(&row.to_string());
    }
    diagnostics.push_str(&fixture.audit().await);
    assert_eq!(http.requests.lock().unwrap().len(), 3);
    assert!(fixture.pending().await.is_empty());
    for secret in [
        hook.as_str(),
        "fixture-webhook",
        "fixture-query",
        "fixture-ntfy",
        BEARER,
        TOPIC,
        BOT,
        CHAT,
        RECIPIENT,
        SMTP_USER,
        SMTP_PASSWORD,
        "fixture-response-body",
    ] {
        assert!(!diagnostics.contains(secret));
    }
}

#[tokio::test]
async fn outbox_backoff_is_shared() {
    let http = HttpFixture::start([
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::GONE,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::NO_CONTENT,
    ])
    .await;
    let fixture = Fixture::open().await;
    let slack = fixture.create("slack", json!({"url": http.url("/retry-slack")})).await;
    let teams = fixture
        .create("teams", json!({"url": http.url("/terminal-teams")}))
        .await;
    let ntfy = fixture
        .create("ntfy", json!({"server": http.url("/expired-ntfy"), "topic": TOPIC}))
        .await;
    let probe = fixture.monitor("Fixture probe").await;
    assert_eq!(
        fixture.patch(slack, json!({"monitor_ids": [probe]})).await.0,
        StatusCode::OK
    );
    let beat = Beat {
        uuid: uuid::Uuid::new_v4(),
        org_id: DEFAULT.org_id,
        monitor_id: probe,
        time: NOW,
        status: Status::Down,
        msg: "Fixture outage".into(),
        ping_ms: None,
        important: true,
        duration_s: 0,
        retries: 0,
    };
    StoreSink::new(fixture.store.clone())
        .record(beat, Some(Notify::Down))
        .await
        .unwrap();
    for id in [teams, ntfy] {
        assert_eq!(fixture.queue_test(id, ADMIN, None).await.0, StatusCode::ACCEPTED);
    }
    fixture
        .store
        .write(move |tx| {
            tx.execute(
                "UPDATE notification_outbox SET created_at = ?3 WHERE org_id = ?1 AND notification_id = ?2",
                params![DEFAULT.org_id, ntfy, NOW - 86_400],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let mut worker = fixture.worker();
    worker.run_once(NOW).await.unwrap();
    assert_eq!(fixture.pending().await, [(slack, NOW + 120, 1)]);
    assert_eq!(fixture.channel(slack).await["last_delivery_outcome"], "http_429");
    assert_eq!(fixture.channel(teams).await["last_delivery_outcome"], "http_410");
    assert_eq!(fixture.channel(ntfy).await["last_delivery_outcome"], "expired");
    worker.run_once(NOW + 119).await.unwrap();
    assert_eq!(http.requests.lock().unwrap().len(), 2);
    worker.run_once(NOW + 120).await.unwrap();
    assert_eq!(fixture.pending().await, [(slack, NOW + 240, 2)]);
    worker.run_once(NOW + 240).await.unwrap();
    assert!(fixture.pending().await.is_empty());
    assert_eq!(fixture.channel(slack).await["last_delivery_outcome"], "sent");
    let requests = http.requests.lock().unwrap();
    assert!(requests[0].body["text"]
        .as_str()
        .unwrap()
        .contains("[Fixture probe] is down: Fixture outage"));
    assert_eq!(
        requests
            .iter()
            .map(|request| request.target.as_str())
            .collect::<Vec<_>>(),
        ["/retry-slack", "/terminal-teams", "/retry-slack", "/retry-slack"]
    );
}

#[tokio::test]
async fn default_only_attaches_to_new_monitors() {
    let fixture = Fixture::open().await;
    let legacy = fixture.monitor("Existing probe").await;
    let channel = fixture
        .create("webhook", json!({"url": "https://example.org/fixture-hook"}))
        .await;
    assert_eq!(fixture.patch(channel, json!({"default": true})).await.0, StatusCode::OK);
    let next = fixture.monitor("New probe").await;
    assert_eq!(fixture.channel(channel).await["monitor_ids"], json!([next]));
    assert_eq!(
        fixture.patch(channel, json!({"default": false})).await.0,
        StatusCode::OK
    );
    let future = fixture.monitor("Future probe").await;
    assert_eq!(fixture.channel(channel).await["monitor_ids"], json!([next]));

    let foreign = fixture.foreign_monitor().await;
    let (status, response) = fixture.patch(channel, json!({"monitor_ids": [legacy, foreign]})).await;
    assert_eq!(
        (status, response["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    assert_eq!(fixture.channel(channel).await["monitor_ids"], json!([next]));
    fixture
        .patch(channel, json!({"monitor_ids": [legacy, future, future]}))
        .await;
    assert_eq!(fixture.channel(channel).await["monitor_ids"], json!([legacy, future]));
    assert_eq!(fixture.queue_test(channel, ADMIN, None).await.0, StatusCode::ACCEPTED);
    assert_eq!(
        fixture
            .json(Method::DELETE, &format!("{API}/{channel}"), ADMIN, None, Value::Null)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert!(fixture.pending().await.is_empty());
    let exported = export(&DEFAULT, &fixture.store, &fixture.key).await.unwrap();
    assert!(exported["monitors"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["notifications"] == json!([])));
}

#[tokio::test]
async fn secret_edits_keep_replace_or_clear() {
    let http = HttpFixture::start([StatusCode::OK; 3]).await;
    let fixture = Fixture::open().await;
    let url = http.url("/ntfy");
    let id = fixture
        .create("ntfy", json!({"server": url, "topic": TOPIC, "token": BEARER}))
        .await;
    let imported = fixture.import_hook().await;
    assert_eq!(fixture.channel(imported).await["secrets"]["url"], json!({"set": true}));
    let original = fixture.config(id).await;
    for secret in [url.as_str(), TOPIC, BEARER] {
        assert!(!original.windows(secret.len()).any(|bytes| bytes == secret.as_bytes()));
        assert!(!fixture.channel(id).await.to_string().contains(secret));
    }
    let unchanged = fixture
        .patch(id, json!({"name": "Renamed", "secrets": {"token": {"set": true}}}))
        .await;
    assert_eq!(unchanged.0, StatusCode::OK);
    assert_eq!(fixture.config(id).await, original);

    let mut worker = fixture.worker();
    for (time, edit, sent_token) in [
        (NOW, json!({}), Some(BEARER)),
        (
            NOW + 60,
            json!({"token": "fixture-replacement"}),
            Some("fixture-replacement"),
        ),
        (NOW + 120, json!({"token": null}), None),
    ] {
        fixture.now.store(time, Ordering::SeqCst);
        let (status, row) = fixture.patch(id, json!({"secrets": edit})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(row["secrets"]["token"]["set"], sent_token.is_some());
        assert_eq!(fixture.queue_test(id, ADMIN, None).await.0, StatusCode::ACCEPTED);
        worker.run_once(time).await.unwrap();
        let requests = http.requests.lock().unwrap();
        let actual = requests
            .last()
            .unwrap()
            .headers
            .get(header::AUTHORIZATION)
            .map(|value| value.to_str().unwrap());
        assert_eq!(actual.map(|value| value.strip_prefix("Bearer ").unwrap()), sent_token);
    }
    let (status, row) = fixture.patch(id, json!({"secrets": {"topic": null}})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(row["enabled"], false);
    assert_eq!(row["secrets"]["topic"], json!({"set": false}));
    assert_eq!(
        fixture.patch(id, json!({"enabled": true})).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(fixture.queue_test(id, ADMIN, None).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn another_server_needs_every_other_value_again() {
    let fixture = Fixture::open().await;
    for (kind, first, others) in [
        ("ntfy", "topic", json!({"topic": TOPIC, "token": BEARER})),
        ("gotify", "app_token", json!({"app_token": BEARER})),
        (
            "matrix",
            "access_token",
            json!({"access_token": BEARER, "room_id": "!fixture:example.com"}),
        ),
    ] {
        let with_server = |server: &str| {
            let mut secrets = others.clone();
            secrets["server"] = json!(server);
            secrets
        };
        let id = fixture.create(kind, with_server("https://push.example.com/")).await;
        let original = fixture.config(id).await;
        let kept: serde_json::Map<_, _> = others
            .as_object()
            .unwrap()
            .keys()
            .map(|name| (name.clone(), json!({"set": true})))
            .collect();
        let mut marked = Value::Object(kept);
        marked["server"] = json!("https://push.example.net");
        for edit in [
            json!({"server": "https://push.example.net"}),
            json!({"server": "https://push.example.com:8443"}),
            json!({"server": "https://push.example.com/other"}),
            json!({"server": "http://push.example.com"}),
            marked,
        ] {
            let (status, problem) = fixture.patch(id, json!({"secrets": edit})).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{kind} {edit}");
            assert_eq!(problem["errors"][0]["field"], first, "{kind} {edit}");
            assert_eq!(fixture.config(id).await, original);
        }

        let same = json!({"secrets": {"server": "https://PUSH.example.com:443"}});
        assert_eq!(fixture.patch(id, same).await.0, StatusCode::OK, "{kind}");
        let moved = json!({"secrets": with_server("https://push.example.net")});
        assert_eq!(fixture.patch(id, moved).await.0, StatusCode::OK, "{kind}");

        // The same goes in two steps.
        let erased = json!({"secrets": {"server": null}});
        assert_eq!(fixture.patch(id, erased).await.0, StatusCode::OK, "{kind}");
        let elsewhere = json!({"enabled": true, "secrets": {"server": "https://push.example.org"}});
        assert_eq!(
            fixture.patch(id, elsewhere).await.0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{kind}"
        );
    }
}

#[tokio::test]
async fn test_delivery_uses_scoped_outbox() {
    let fixture = Fixture::open().await;
    let id = fixture
        .create("discord", json!({"url": "https://example.net/fixture"}))
        .await;
    let foreign = fixture
        .json(
            Method::POST,
            API,
            FOREIGN,
            None,
            json!({"name": "Foreign", "type": "webhook", "secrets": {"url": "https://example.com/fixture"}}),
        )
        .await
        .1["id"]
        .as_i64()
        .unwrap();
    for token in [ADMIN, VIEWER] {
        let missing = fixture.queue_test(999, token, None).await;
        assert_eq!(missing.0, StatusCode::NOT_FOUND);
        assert_eq!(fixture.queue_test(foreign, token, None).await, missing);
    }
    assert_eq!(fixture.queue_test(id, VIEWER, None).await.0, StatusCode::FORBIDDEN);
    assert!(fixture.pending().await.is_empty());
    let key = Some("fixture-test-once");
    let (first, replay) = tokio::join!(fixture.queue_test(id, ADMIN, key), fixture.queue_test(id, ADMIN, key));
    assert_eq!(first, replay);
    assert_eq!(first.0, StatusCode::ACCEPTED);
    assert_eq!(fixture.pending().await, [(id, NOW, 0)]);
    assert_eq!(
        fixture.queue_test(id, ADMIN, None).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    fixture.now.store(NOW + 60, Ordering::SeqCst);
    assert_eq!(fixture.queue_test(id, ADMIN, None).await.0, StatusCode::ACCEPTED);
    assert_eq!(fixture.pending().await.len(), 2);
    assert_eq!(fixture.patch(id, json!({"enabled": false})).await.0, StatusCode::OK);
    assert!(fixture.pending().await.is_empty());
    let audit = fixture.audit().await;
    assert_eq!(audit.matches("tested").count(), 2);
}

#[tokio::test]
async fn sms_channels_require_a_confirmed_team_contact_in_their_organisation() {
    let fixture = Fixture::open().await;
    fixture
        .store
        .write(|tx| {
            tx.execute_batch(
            "INSERT INTO status_page (id, org_id, slug, lifecycle, visibility, title, description, locale, footer_links)
             VALUES (1, 1, 'example', 'published', 'public', 'Status', '', 'en', '[]');
             INSERT INTO page_subscriber (id, org_id, page_id, kind, address, address_digest, whole_page,
                every_update, created_at, sms_purpose, sms_code, sms_until)
             VALUES (7, 1, 1, 'sms', X'00', zeroblob(32), 1, 0, 0, 'team', zeroblob(32), 1);",
        )?;
            Ok(())
        })
        .await
        .unwrap();
    let fields = json!({"name": "Team SMS", "type": "sms", "secrets": {"sms_contact": "7"}});
    assert_eq!(
        fixture.json(Method::POST, API, ADMIN, None, fields.clone()).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    fixture
        .store
        .write(|tx| {
            tx.execute(
                "UPDATE page_subscriber SET sms_code = NULL, sms_until = NULL WHERE id = 7",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        fixture.json(Method::POST, API, FOREIGN, None, fields.clone()).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (status, channel) = fixture.json(Method::POST, API, ADMIN, None, fields).await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = fixture.queue_test(channel["id"].as_i64().unwrap(), ADMIN, None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], "sms_test_requires_confirmation");
    assert!(fixture.pending().await.is_empty());
}

#[tokio::test]
async fn channel_pages_render_write_only_fields_and_require_csrf() {
    let fixture = Fixture::open().await;
    let id = fixture
        .create("telegram", json!({"bot_token": BOT, "chat_id": CHAT}))
        .await;
    for (path, expected) in [
        (APP.to_owned(), "Nouveau canal"),
        (format!("{APP}/{id}"), "Modifier le canal"),
    ] {
        assert_eq!(
            fixture.send(Request::get(&path).body(Body::empty()).unwrap()).await.0,
            StatusCode::UNAUTHORIZED
        );
        let (status, headers, html) = fixture
            .send(
                Request::get(path)
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={SESSION}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert!(html.contains("lang=\"fr\""));
        assert!(html.contains(expected));
        assert!(!html.contains(BOT) && !html.contains(CHAT));
    }
    for (origin, csrf, expected) in [
        (ORIGIN, "incorrect", StatusCode::FORBIDDEN),
        (
            "https://example.net",
            csrf_token(SESSION).expose(),
            StatusCode::FORBIDDEN,
        ),
        (ORIGIN, csrf_token(SESSION).expose(), StatusCode::SEE_OTHER),
    ] {
        let (status, _, _) = fixture
            .send(
                Request::post(format!("{APP}/{id}/test"))
                    .header(header::COOKIE, format!("{SESSION_COOKIE}={SESSION}"))
                    .header(header::ORIGIN, origin)
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(format!("csrf_token={csrf}")))
                    .unwrap(),
            )
            .await;
        assert_eq!(status, expected);
    }
    assert_eq!(fixture.pending().await.len(), 1);

    // Normal form submission works without running the script.
    let channel = fixture
        .create(
            "ntfy",
            json!({
                "server": "https://example.org", "topic": TOPIC, "token": BEARER,
            }),
        )
        .await;
    let monitor = fixture.monitor("Assigned probe").await;
    let csrf = csrf_token(SESSION);
    let (status, _, _) = fixture.send(
        Request::post(format!("{APP}/{channel}"))
            .header(header::COOKIE, format!("{SESSION_COOKIE}={SESSION}"))
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!("csrf_token={}&name=Edited&type=ntfy&enabled=1&is_default=1&edit_assignments=1&monitor_{monitor}=1&clear_token=1&token=",
                csrf.expose())))
            .unwrap(),
    ).await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    let row = fixture.channel(channel).await;
    assert_eq!(row["name"], "Edited");
    assert_eq!(row["secrets"]["server"]["set"], true);
    assert_eq!(row["secrets"]["token"]["set"], false);
    assert_eq!(row["monitor_ids"], json!([monitor]));
    assert_eq!(row["default"], true);
}

#[tokio::test]
async fn the_target_policy_applies_to_every_channel_whose_address_is_chosen_by_a_member() {
    let http = HttpFixture::start([StatusCode::OK; 24]).await;
    let smtp = SmtpFixture::start("250 delivered").await;
    let fixture = Fixture::open().await;
    let targets = Targets::default();
    let mut worker = fixture
        .worker()
        .with_smtp(smtp.transport.clone())
        .with_telegram_api(http.url("/telegram/"))
        .unwrap()
        .with_pushover_api(http.url("/pushover/"))
        .with_targets(targets.clone());
    let token = "fixture-credential";
    let mut chosen_by_a_member = Vec::new();
    for (kind, secrets) in [
        ("webhook", json!({"url": http.url("/webhook")})),
        ("discord", json!({"url": http.url("/discord")})),
        ("slack", json!({"url": http.url("/slack")})),
        ("teams", json!({"url": http.url("/teams")})),
        ("google_chat", json!({"url": http.url("/chat")})),
        ("mattermost", json!({"url": http.url("/mattermost")})),
        ("ntfy", json!({"server": http.url("/ntfy"), "topic": TOPIC})),
        ("gotify", json!({"server": http.url("/gotify"), "app_token": token})),
        (
            "matrix",
            json!({"server": http.url("/matrix"), "access_token": token, "room_id": "!room:example.org"}),
        ),
    ] {
        chosen_by_a_member.push((kind, fixture.create(kind, secrets).await));
    }
    let monitor = fixture.monitor("Alerting").await;
    let mut by_name = http.url("/by-name");
    by_name.set_host(Some("localhost")).unwrap();
    let by_name = fixture
        .create_named("By name", "webhook", json!({"url": by_name}))
        .await;
    let literal = fixture
        .create_named("Literal", "email", json!({"recipient": "someone@[127.0.0.1]"}))
        .await;
    let mut chosen_by_the_operator = Vec::new();
    for (kind, secrets) in [
        ("telegram", json!({"bot_token": BOT, "chat_id": CHAT})),
        ("pushover", json!({"app_token": token, "user_key": token})),
        ("email", json!({"recipient": RECIPIENT})),
    ] {
        chosen_by_the_operator.push((kind, fixture.create(kind, secrets).await));
    }

    targets
        .restrict(Some(TargetRules {
            checks_per_minute: 12,
            denied_networks: Vec::new(),
        }))
        .unwrap();
    let refused = chosen_by_a_member
        .iter()
        .copied()
        .chain([("webhook by name", by_name), ("email", literal)]);
    let refused: Vec<_> = refused.collect();
    for (_, id) in refused.iter().chain(&chosen_by_the_operator) {
        fixture.assign(*id, monitor).await;
    }
    fixture.alert(monitor, NOW).await;
    worker.run_once(NOW).await.unwrap();
    for (kind, id) in &refused {
        assert_eq!(
            fixture.channel(*id).await["last_delivery_outcome"],
            "target_refused",
            "{kind}"
        );
    }
    for (kind, id) in &chosen_by_the_operator {
        assert_eq!(fixture.channel(*id).await["last_delivery_outcome"], "sent", "{kind}");
    }
    assert!(fixture.pending().await.is_empty(), "a refusal is final");
    assert_eq!(http.requests.lock().unwrap().len(), 2);
    let page = fixture.page(APP).await;
    assert!(page.contains("Adresse non autorisée"));

    // The same worker reaches them again as soon as the administrator turns the policy off.
    targets.restrict(None).unwrap();
    for id in [literal, chosen_by_the_operator[2].1] {
        let (status, _) = fixture.patch(id, json!({"enabled": false})).await;
        assert_eq!(status, StatusCode::OK);
    }
    fixture.alert(monitor, NOW + 1).await;
    worker.run_once(NOW + 1).await.unwrap();
    for (kind, id) in &chosen_by_a_member {
        assert_eq!(fixture.channel(*id).await["last_delivery_outcome"], "sent", "{kind}");
    }
}

#[tokio::test]
async fn an_organisation_sends_no_more_emails_than_its_quota() {
    let smtp = SmtpFixture::start("250 delivered").await;
    let fixture = Fixture::open().await;
    fixture
        .store
        .write(|tx| {
            tx.execute(
                r#"INSERT INTO setting (key, value) VALUES ('quota.organisation.1', '{"max_emails_per_day":1}')"#,
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let monitor = fixture.monitor("Alerting").await;
    let mut ids = Vec::new();
    for name in ["First", "Second"] {
        let id = fixture
            .create_named(name, "email", json!({"recipient": RECIPIENT}))
            .await;
        fixture.assign(id, monitor).await;
        ids.push(id);
    }
    fixture.alert(monitor, NOW).await;
    fixture
        .worker()
        .with_smtp(smtp.transport.clone())
        .run_once(NOW)
        .await
        .unwrap();
    let mut outcomes = Vec::new();
    for id in ids {
        let channel = fixture.channel(id).await;
        outcomes.push(channel["last_delivery_outcome"].as_str().unwrap().to_owned());
    }
    outcomes.sort_unstable();
    assert_eq!(outcomes, ["mail_limit_reached", "sent"]);
    assert!(
        fixture.pending().await.is_empty(),
        "an alert of today is no use tomorrow"
    );
    assert!(fixture.page(APP).await.contains("Limite d’e-mails atteinte"));
}

struct Fixture {
    _dir: TempDir,
    store: Store,
    key: Key,
    app: Router,
    now: Arc<AtomicI64>,
}

impl Fixture {
    async fn open() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("db")).await.unwrap();
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO organization (id, slug, name, created_at) VALUES (2, 'other', 'Other', ?1)",
                    [NOW],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let key = Key::from_bytes(&[41; 32]);
        let now = Arc::new(AtomicI64::new(NOW));
        let clock = now.clone();
        let mut state = AdminState::new(store.clone())
            .with_security(key.clone(), Url::parse(ORIGIN).unwrap())
            .with_clock(move || clock.load(Ordering::SeqCst));
        state.access = Arc::new(FixtureAuth);
        state.identity = Arc::new(FixtureAuth);
        state.channel_delivery = Arc::new(OutboxDelivery);
        let app = admin::router(state);
        Self {
            _dir: dir,
            store,
            key,
            app,
            now,
        }
    }

    fn worker(&self) -> Worker {
        Worker::new(self.store.clone(), self.key.clone()).unwrap()
    }

    async fn send(&self, request: Request) -> (StatusCode, HeaderMap, String) {
        let response = self.app.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let body = String::from_utf8(to_bytes(body, 512 * 1024).await.unwrap().to_vec()).unwrap();
        (parts.status, parts.headers, body)
    }

    async fn json(
        &self,
        method: Method,
        path: &str,
        token: &str,
        idempotency_key: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        if let Some(key) = idempotency_key {
            request = request.header("idempotency-key", key);
        }
        let body = if body.is_null() {
            Body::empty()
        } else {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        };
        let (status, _, body) = self.send(request.body(body).unwrap()).await;
        (status, serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    async fn create(&self, kind: &str, secrets: Value) -> i64 {
        self.create_named(kind, kind, secrets).await
    }

    async fn create_named(&self, name: &str, kind: &str, secrets: Value) -> i64 {
        let (status, row) = self
            .json(
                Method::POST,
                API,
                ADMIN,
                None,
                json!({"type": kind, "name": name, "secrets": secrets}),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{row}");
        row["id"].as_i64().unwrap()
    }

    async fn assign(&self, channel: i64, monitor: i64) {
        let (status, _) = self.patch(channel, json!({"monitor_ids": [monitor]})).await;
        assert_eq!(status, StatusCode::OK);
    }

    /// A failure of the monitor, sent to every channel assigned to it.
    async fn alert(&self, monitor_id: i64, time: i64) {
        let beat = Beat {
            uuid: uuid::Uuid::new_v4(),
            org_id: DEFAULT.org_id,
            monitor_id,
            time,
            status: Status::Down,
            msg: "timeout".into(),
            ping_ms: None,
            important: true,
            duration_s: 0,
            retries: 0,
        };
        StoreSink::new(self.store.clone())
            .record(beat, Some(Notify::Down))
            .await
            .unwrap();
    }

    async fn page(&self, path: &str) -> String {
        let request = Request::get(path)
            .header(header::COOKIE, format!("{SESSION_COOKIE}={SESSION}"))
            .body(Body::empty())
            .unwrap();
        let (status, _, html) = self.send(request).await;
        assert_eq!(status, StatusCode::OK);
        html
    }

    async fn patch(&self, id: i64, changes: Value) -> (StatusCode, Value) {
        self.json(Method::PATCH, &format!("{API}/{id}"), ADMIN, None, changes)
            .await
    }

    async fn queue_test(&self, id: i64, token: &str, key: Option<&str>) -> (StatusCode, Value) {
        self.json(Method::POST, &format!("{API}/{id}/test"), token, key, Value::Null)
            .await
    }

    async fn channel(&self, id: i64) -> Value {
        let (status, body) = self
            .json(Method::GET, &format!("{API}/{id}"), ADMIN, None, Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK);
        body
    }

    async fn pending(&self) -> Vec<(i64, i64, i64)> {
        self.store.read(|conn| {
            let mut query = conn.prepare(
                "SELECT notification_id, next_attempt_at, attempts FROM notification_outbox WHERE org_id = ?1 ORDER BY id",
            )?;
            let rows = query.query_map([DEFAULT.org_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        }).await.unwrap()
    }

    async fn audit(&self) -> String {
        self.store
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT json_group_array(json_object('resource', resource, 'action', action, 'id', resource_id))
                 FROM audit_event WHERE org_id = ?1",
                    [DEFAULT.org_id],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    async fn config(&self, id: i64) -> Vec<u8> {
        self.store
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT config FROM notification WHERE org_id = ?1 AND id = ?2",
                    params![DEFAULT.org_id, id],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    async fn import_hook(&self) -> i64 {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        write!(
            file,
            "{}",
            json!({"notifications": [{
            "name": "Imported webhook", "type": "webhook", "url": "https://example.org/imported-hook"
        }], "monitors": []})
        )
        .unwrap();
        import(&self.store, &self.key, file.path()).await.unwrap();
        self.store
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT id FROM notification WHERE org_id = ?1 AND name = 'Imported webhook'",
                    [DEFAULT.org_id],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    async fn monitor(&self, name: &str) -> i64 {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        write!(
            file,
            "{}",
            json!({"monitors": [{"name": name, "kind": {"type": "group"}}]})
        )
        .unwrap();
        import(&self.store, &self.key, file.path()).await.unwrap();
        let name = name.to_owned();
        self.store
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT id FROM monitor WHERE org_id = ?1 AND name = ?2",
                    params![DEFAULT.org_id, name],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    async fn foreign_monitor(&self) -> i64 {
        self.store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO monitor (org_id, name, active, location_id, kind, spec, interval, retry_interval,
                    max_retries, timeout, resend_interval, upside_down, expiry_notification)
                 VALUES (2, 'Foreign probe', 1, 1, 'group', X'00', 60, 60, 0, 3, 0, 0, 0)",
                    [],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .await
            .unwrap()
    }
}

struct FixtureAuth;

impl FixtureAuth {
    fn organisation(foreign: bool) -> Organisation {
        Organisation {
            scope: OrgScope {
                org_id: if foreign { 2 } else { 1 },
            },
            slug: if foreign { "other" } else { "default" }.into(),
            name: if foreign { "Other" } else { "Atelier" }.into(),
        }
    }
}

impl AccessLookup for FixtureAuth {
    fn membership(&self, account_id: i64, slug: &str, _: i64) -> AdapterFuture<'_, Option<Membership>> {
        let membership = (account_id == 1 && slug == "default").then(|| Membership {
            organisation: Self::organisation(false),
            permissions: Role::Admin.permissions(),
        });
        Box::pin(async move { Ok(membership) })
    }

    fn bearer(&self, digest: [u8; 32], _: i64) -> AdapterFuture<'_, Option<TokenIdentity>> {
        Box::pin(async move {
            Ok([ADMIN, VIEWER, FOREIGN]
                .into_iter()
                .position(|token| credential_digest(token) == digest)
                .map(|index| TokenIdentity {
                    id: index as i64 + 1,
                    organisation: Self::organisation(index == 2),
                    scope: if index == 1 {
                        TokenScope::Read
                    } else {
                        TokenScope::Admin
                    },
                    issuer_permissions: Some(Role::Admin.permissions()),
                }))
        })
    }
}

impl IdentityLookup for FixtureAuth {
    fn session(&self, digest: [u8; 32], _: i64) -> AdapterFuture<'_, Option<SessionIdentity>> {
        Box::pin(async move {
            Ok((digest == credential_digest(SESSION)).then(|| SessionIdentity {
                account_id: 1,
                locale: Locale::Fr,
                time_zone: "Europe/Paris".into(),
                platform_admin: false,
                verified_email: None,
                confirmation: Default::default(),
                reauthenticated_at: None,
            }))
        })
    }

    fn pre_session(&self, _: [u8; 32], _: i64) -> AdapterFuture<'_, bool> {
        Box::pin(async { Ok(false) })
    }
}

struct CapturedHttp {
    method: Method,
    target: String,
    headers: HeaderMap,
    body: Value,
}

#[derive(Clone)]
struct HttpState {
    requests: Arc<Mutex<Vec<CapturedHttp>>>,
    responses: Arc<Mutex<VecDeque<StatusCode>>>,
}

struct HttpFixture {
    origin: Url,
    requests: Arc<Mutex<Vec<CapturedHttp>>>,
    task: JoinHandle<()>,
}

impl HttpFixture {
    async fn start(responses: impl IntoIterator<Item = StatusCode>) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let origin = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let responses = Arc::new(Mutex::new(responses.into_iter().collect::<VecDeque<_>>()));
        let app = Router::new()
            .fallback(|State(fixture): State<HttpState>, request: Request| async move {
                let (parts, body) = request.into_parts();
                let body = to_bytes(body, 8192).await.unwrap();
                fixture.requests.lock().unwrap().push(CapturedHttp {
                    method: parts.method,
                    target: parts.uri.to_string(),
                    headers: parts.headers,
                    body: serde_json::from_slice(&body).unwrap(),
                });
                let status = fixture.responses.lock().unwrap().pop_front().unwrap();
                (
                    status,
                    [(header::RETRY_AFTER, "120"), (header::LOCATION, "/unexpected-redirect")],
                    "fixture-response-body",
                )
                    .into_response()
            })
            .with_state(HttpState {
                requests: requests.clone(),
                responses,
            });
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { origin, requests, task }
    }

    fn url(&self, path: &str) -> Url {
        self.origin.join(path).unwrap()
    }
}

impl Drop for HttpFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct SmtpFixture {
    transport: SmtpTransport,
    task: JoinHandle<CapturedMail>,
}

struct CapturedMail {
    commands: Vec<String>,
    data: String,
}

impl SmtpFixture {
    async fn start(reply: &'static str) -> Self {
        let host = Ipv4Addr::LOCALHOST;
        let listener = TcpListener::bind((host, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec![host.to_string()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let mut ca = tempfile::NamedTempFile::new().unwrap();
        writeln!(
            ca,
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----",
            STANDARD.encode(cert.der())
        )
        .unwrap();
        let tls = ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )
            .unwrap();
        let mut password = tempfile::NamedTempFile::new().unwrap();
        write!(password, "{SMTP_PASSWORD}").unwrap();
        let transport = serde_json::from_value::<SmtpSettings>(json!({
            "host": host.to_string(), "port": port, "from": SENDER, "tls": "implicit", "ca_file": ca.path(),
            "username": SMTP_USER, "password_file": password.path(),
        }))
        .unwrap()
        .validate()
        .unwrap();
        let task = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let socket = TlsAcceptor::from(Arc::new(tls)).accept(socket).await.unwrap();
            let mut stream = BufReader::new(socket);
            stream.write_all(b"220 fixture ESMTP\r\n").await.unwrap();
            let mut captured = CapturedMail {
                commands: Vec::new(),
                data: String::new(),
            };
            let mut line = String::new();
            while stream.read_line(&mut line).await.unwrap() != 0 {
                let command = line.trim_end();
                captured.commands.push(command.to_owned());
                match command.split_whitespace().next().unwrap() {
                    "EHLO" => stream.write_all(b"250-fixture\r\n250 AUTH PLAIN\r\n").await.unwrap(),
                    "AUTH" => stream.write_all(b"235 authenticated\r\n").await.unwrap(),
                    "MAIL" | "RCPT" | "RSET" => stream.write_all(b"250 OK\r\n").await.unwrap(),
                    "DATA" => {
                        stream.write_all(b"354 Message data\r\n").await.unwrap();
                        loop {
                            line.clear();
                            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                            if line == ".\r\n" {
                                break;
                            }
                            captured.data.push_str(&line);
                        }
                        stream.write_all(format!("{reply}\r\n").as_bytes()).await.unwrap();
                        break;
                    }
                    _ => panic!("unexpected SMTP command {command}"),
                }
                line.clear();
            }
            captured
        });
        Self { transport, task }
    }

    async fn capture(self) -> CapturedMail {
        tokio::time::timeout(Duration::from_secs(3), self.task)
            .await
            .unwrap()
            .unwrap()
    }
}

#[derive(Clone, Default)]
struct TraceBuffer(Arc<Mutex<Vec<u8>>>);

impl TraceBuffer {
    fn contents(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl Write for TraceBuffer {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
