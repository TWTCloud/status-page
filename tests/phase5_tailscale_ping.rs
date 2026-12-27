use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::json;
use status_page::monitor::{validate, Kind, Monitor, TailscalePingSpec, Timing};
use status_page::probe::{tailscale_ping, Failure, Verdict};
use std::collections::HashMap;
use std::time::Duration;
use tokio::net::UnixListener;
use url::form_urlencoded;

const BUDGET: Duration = Duration::from_secs(3);

fn spec(host: &str) -> TailscalePingSpec {
    TailscalePingSpec { host: host.into() }
}

async fn ping(uri: Uri, headers: HeaderMap) -> Response {
    let query: HashMap<_, _> = form_urlencoded::parse(uri.query().unwrap().as_bytes())
        .into_owned()
        .collect();
    if headers[header::HOST] != "local-tailscaled.sock" || query["type"] != "disco" {
        return StatusCode::FORBIDDEN.into_response();
    }
    match query["ip"].as_str() {
        "100.100.10.20" | "fd7a:115c:a1e0::1" => {
            Json(json!({"IP": query["ip"], "Err": "", "LatencySeconds": 0.0123, "Endpoint": "192.0.2.1:41641"}))
                .into_response()
        }
        "100.100.10.21" => {
            Json(json!({"IP": query["ip"], "Err": "no matching peer", "LatencySeconds": 0})).into_response()
        }
        "100.100.10.22" => {
            tokio::time::sleep(BUDGET).await;
            StatusCode::OK.into_response()
        }
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}

#[tokio::test]
async fn the_local_daemon_gives_the_verdict() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("t");
    let listener = UnixListener::bind(&socket).unwrap();
    let app = Router::new().route("/localapi/v0/ping", post(ping));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for host in ["100.100.10.20", "fd7a:115c:a1e0::1"] {
        let result = tailscale_ping::check_with_socket(&spec(host), BUDGET, Some(&socket)).await;
        assert_eq!((result.verdict, result.ping_ms), (Verdict::Up, Some(12)), "{host}");
    }
    for (host, failure) in [
        ("100.100.10.21", Failure::ConnectionFailed),
        ("100.100.10.23", Failure::UnexpectedReply),
        ("192.0.2.1", Failure::InvalidConfiguration),
    ] {
        let result = tailscale_ping::check_with_socket(&spec(host), BUDGET, Some(&socket)).await;
        assert_eq!(result, failure.result(), "{host}");
    }
    let short = Duration::from_millis(100);
    let result = tailscale_ping::check_with_socket(&spec("100.100.10.22"), short, Some(&socket)).await;
    assert_eq!(result, Failure::Timeout.result());
    server.abort();

    let result = tailscale_ping::check_with_socket(&spec("100.100.10.20"), BUDGET, None).await;
    assert_eq!(result, Failure::InvalidConfiguration.result());
}

#[test]
fn only_tailscale_addresses_are_accepted() {
    let valid = |host: &str| {
        validate(&Monitor {
            id: 1,
            org_id: 1,
            name: "Fixture".into(),
            description: None,
            active: true,
            location_id: 1,
            kind: Kind::TailscalePing(spec(host)),
            timing: Timing::default(),
            parent: None,
            upside_down: false,
            expiry_notification: false,
            notifications: vec![],
        })
        .is_ok()
    };
    for host in [
        "100.64.0.1",
        "100.127.255.254",
        "fd7a:115c:a1e0::1",
        "laptop.example.ts.net",
    ] {
        assert!(valid(host), "{host}");
    }
    for host in ["100.63.0.1", "100.128.0.1", "127.0.0.1", "fd7a:115c:a1e1::1", "a b", ""] {
        assert!(!valid(host), "{host}");
    }
}
