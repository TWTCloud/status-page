use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use status_page::collector_contract::{
    fixtures::NOW, Capabilities, KINDS_HEADER, MONITORS_PATH, OPTIONS_HEADER, PROTOCOL_HEADER, VERSION_HEADER,
};
use status_page::crypto::Key;
use status_page::http::admin::runtime::Runtime;
use status_page::http::admin::{credential_digest, csrf_token, SESSION_COOKIE};
use status_page::probe;
use status_page::settings::Settings;
use status_page::store::Store;
use std::net::SocketAddr;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

const ORIGIN: &str = "https://status.example.com";
const COLLECTORS: &str = "/api/v1/collectors";
const MONITORS: &str = "/api/v1/monitors";

#[test]
fn compiled_offer_matches_executable_probes() {
    let caps = Capabilities::compiled();
    let expected = [
        ("snmp", probe::snmp::available()),
        ("mysql", probe::mysql::available()),
        ("postgres", probe::postgres::available()),
        ("sqlserver", probe::sqlserver::available()),
        ("mongodb", probe::mongodb::available()),
        ("redis", probe::redis::available()),
        ("smtp", probe::smtp::available()),
        ("grpc-keyword", probe::grpc_keyword::available()),
        ("mqtt", probe::mqtt::available()),
        ("rabbitmq", probe::rabbitmq::available()),
        ("kafka-producer", probe::kafka_producer::available()),
        ("radius", probe::radius::available()),
        ("sip-options", probe::sip_options::available()),
        ("websocket-upgrade", probe::websocket_upgrade::available()),
        ("docker", probe::docker::available()),
        ("game-server", probe::game_server::available()),
        ("tailscale-ping", probe::tailscale_ping::available()),
        ("globalping", probe::globalping::available()),
    ];
    for (name, available) in expected {
        assert_eq!(caps.supports_kind(name), available, "{name}");
    }
    assert_eq!(
        caps.options.iter().any(|option| option == "proxy"),
        probe::proxy::available()
    );
    assert_eq!(
        caps.kinds.len(),
        6 + expected.iter().filter(|(_, available)| *available).count()
    );
}

async fn send(app: &Router, mut request: Request<Body>, status: StatusCode) -> Value {
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 1], 1234))));
    let config_poll = request.uri().path() == MONITORS_PATH;
    let response = app.clone().oneshot(request).await.unwrap();
    if config_poll {
        assert_eq!(response.headers().get("status-page-agent-organisation").unwrap(), "1");
    }
    let actual = response.status();
    let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 262_144).await.unwrap()).unwrap();
    assert_eq!(actual, status, "response code: {}", body["code"]);
    body
}

async fn admin(app: &Router, session: &str, method: Method, path: &str, body: Value, status: StatusCode) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, format!("{SESSION_COOKIE}={session}"))
        .header(header::ORIGIN, ORIGIN)
        .header("x-csrf-token", csrf_token(session).expose())
        .header("x-organisation", "default")
        .header("idempotency-key", Uuid::new_v4().to_string())
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    send(app, request, status).await
}

async fn offer(app: &Router, token: &str, kinds: &str, options: &str) -> Value {
    let request = Request::get(MONITORS_PATH)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(PROTOCOL_HEADER, "1")
        .header(VERSION_HEADER, "1.1.0")
        .header(KINDS_HEADER, kinds)
        .header(OPTIONS_HEADER, options)
        .body(Body::empty())
        .unwrap();
    send(app, request, StatusCode::OK).await
}

#[tokio::test]
async fn api_placement_follows_the_selected_collector_build() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("data")).await.unwrap();
    let session = Uuid::new_v4().to_string();
    let digest = credential_digest(&session);
    store.write(move |tx| {
        tx.execute_batch(
            "INSERT INTO account (id, email, password_hash, created_at) VALUES (1, 'owner@example.com', '', 1);
             INSERT INTO membership VALUES (1, 1, 'owner', 1);",
        )?;
        tx.execute(
            "INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at, reauthenticated_at)
             VALUES (1, ?1, ?2, ?2, ?2, ?2)",
            (digest.as_slice(), NOW),
        )?;
        Ok(())
    }).await.unwrap();
    let settings: Settings = serde_json::from_value(json!({
        "listen": "127.0.0.1:0", "public_url": ORIGIN, "data_dir": dir.path().join("data"),
        "secret_key_file": dir.path().join("key")
    }))
    .unwrap();
    let key = Key::from_bytes(&[1; 32]);
    let now: status_page::public_snapshot::Clock = Arc::new(|| NOW);
    let public =
        status_page::phase3::Phase3::new(store.clone(), &key, ORIGIN.parse().unwrap(), vec![], None, now.clone())
            .unwrap();
    let runtime = Runtime::new_with_clock(store, key, &settings, None, now).await.unwrap();
    let app = runtime.router_with_phase3(&public).unwrap();
    let collector = admin(
        &app,
        &session,
        Method::POST,
        COLLECTORS,
        json!({"name":"Fixture collector"}),
        StatusCode::CREATED,
    )
    .await;
    let location = collector["id"].as_i64().unwrap();
    let pair = admin(
        &app,
        &session,
        Method::POST,
        &format!("{COLLECTORS}/{location}/pair"),
        json!({}),
        StatusCode::CREATED,
    )
    .await;
    let token = pair["token"].as_str().unwrap();
    let mut redis = json!({"name":"Fixture Redis", "active":false,
        "kind":{"type":"redis","spec":{"host":"redis.example.com","tls":{"mode":"plain"}}}});

    let local_status = if probe::redis::available() {
        StatusCode::CREATED
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    let local = admin(&app, &session, Method::POST, MONITORS, redis.clone(), local_status).await;
    if !probe::redis::available() {
        assert_eq!(local["errors"][0]["code"], "location_unsupported_kind");
    }
    redis["name"] = json!("Remote Redis");
    redis["location_id"] = json!(location);
    let unpaired = admin(
        &app,
        &session,
        Method::POST,
        MONITORS,
        redis.clone(),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(unpaired["errors"][0]["code"], "location_unsupported_kind");

    offer(&app, token, "http", "").await;
    let absent = admin(
        &app,
        &session,
        Method::POST,
        MONITORS,
        redis.clone(),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(absent["errors"][0]["code"], "location_unsupported_kind");
    let proxy = json!({"name":"Proxy", "location_id":location, "active":false,
    "kind":{"type":"http","spec":{"url":"https://origin.example.com/","proxy":{
        "scheme":"http","host":"proxy.example.com","port":8080
    }}}});
    let missing_proxy = admin(
        &app,
        &session,
        Method::POST,
        MONITORS,
        proxy,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(missing_proxy["errors"][0]["code"], "location_unsupported_transport");

    assert_eq!(
        offer(&app, token, "http,redis", "proxy").await["assignments"],
        json!([])
    );
    redis["active"] = json!(true);
    let remote = admin(&app, &session, Method::POST, MONITORS, redis, StatusCode::CREATED).await;
    let snapshot = offer(&app, token, "http,redis", "proxy").await;
    assert_eq!(snapshot["assignments"].as_array().unwrap().len(), 1);
    assert_eq!(snapshot["assignments"][0]["settings"]["monitor_id"], remote["id"]);

    let downgraded = offer(&app, token, "http", "").await;
    assert_eq!(downgraded["assignments"], json!([]));
    assert_eq!(downgraded["unavailable"][0]["monitor_id"], remote["id"]);
    assert_eq!(downgraded["unavailable"][0]["reason"], "unsupported_kind");
    runtime.registry().stop_all().await;
}
