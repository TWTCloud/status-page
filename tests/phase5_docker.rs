use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use status_page::crypto::Key;
use status_page::monitor::{validate, DockerSpec, Kind, Monitor, Timing};
use status_page::probe::{docker, Failure, ProbeCtx, ProbeResult, Verdict};
use std::time::Duration;
use tokio::net::{TcpListener, UnixListener};
use tokio::time::sleep;

const BUDGET: Duration = Duration::from_secs(5);

fn ctx() -> ProbeCtx {
    ProbeCtx::new(Key::from_bytes(&[1; 32])).unwrap()
}

fn spec(container: &str, url: Option<&str>) -> DockerSpec {
    DockerSpec {
        container: container.into(),
        url: url.map(|url| url.parse().unwrap()),
    }
}

fn state(name: &str) -> Value {
    let mut state = json!({"Running": true, "Paused": false, "Restarting": false});
    match name {
        "healthy" | "starting" | "unhealthy" => state["Health"] = json!({"Status": name}),
        "stopped" => state["Running"] = json!(false),
        "paused" => state["Paused"] = json!(true),
        "restarting" => state["Restarting"] = json!(true),
        _ => {}
    }
    json!({"Id": "fixture", "State": state})
}

async fn container(State(prefix): State<&'static str>, Path(name): Path<String>) -> Response {
    match name.as_str() {
        "missing" => StatusCode::NOT_FOUND.into_response(),
        "refused" => StatusCode::FORBIDDEN.into_response(),
        "moved" => Redirect::temporary(&format!("{prefix}/containers/plain/json")).into_response(),
        "text" => "fixture-response-body".into_response(),
        "large" => "x".repeat(2 * 1024 * 1024).into_response(),
        "slow" => {
            sleep(BUDGET).await;
            StatusCode::OK.into_response()
        }
        name => Json(state(name)).into_response(),
    }
}

fn engine(prefix: &'static str) -> Router {
    Router::new()
        .route(&format!("{prefix}/containers/{{name}}/json"), get(container))
        .with_state(prefix)
}

fn assert_down(result: ProbeResult, failure: Failure) {
    assert_eq!(result, failure.result());
    assert_eq!(result.phase5_safe().unwrap().msg, failure.message());
}

#[tokio::test]
async fn container_state_decides_the_verdict() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/proxy/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, engine("/proxy")).await.unwrap() });
    for name in ["plain", "healthy", "starting"] {
        let result = docker::check(&spec(name, Some(&address)), BUDGET, &ctx()).await;
        assert_eq!(result.verdict, Verdict::Up, "{name}");
        assert!(result.ping_ms.is_some());
    }
    for (name, failure) in [
        ("stopped", Failure::ContainerDown),
        ("paused", Failure::ContainerDown),
        ("restarting", Failure::ContainerDown),
        ("unhealthy", Failure::ContainerDown),
        ("missing", Failure::ContainerMissing),
        ("refused", Failure::AuthenticationFailed),
        ("moved", Failure::UnexpectedReply),
        ("text", Failure::UnexpectedReply),
        ("large", Failure::UnexpectedReply),
    ] {
        assert_down(
            docker::check(&spec(name, Some(&address)), BUDGET, &ctx()).await,
            failure,
        );
    }
    let slow = spec("slow", Some(&address));
    assert_down(
        docker::check(&slow, Duration::from_millis(100), &ctx()).await,
        Failure::Timeout,
    );
    server.abort();
}

#[tokio::test]
async fn the_socket_is_the_one_the_operator_declared() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("d");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, engine("")).await.unwrap() });
    let local = spec("plain", None);
    let result = docker::check_with_socket(&local, BUDGET, &ctx(), Some(&socket)).await;
    assert_eq!(result.verdict, Verdict::Up);
    server.abort();

    let absent = dir.path().join("absent");
    assert_down(
        docker::check_with_socket(&local, BUDGET, &ctx(), Some(&absent)).await,
        Failure::ConnectionFailed,
    );
    assert_down(
        docker::check_with_socket(&local, BUDGET, &ctx(), None).await,
        Failure::InvalidConfiguration,
    );
}

#[test]
fn a_monitor_names_neither_a_path_nor_a_socket() {
    let errors = |spec| {
        let monitor = Monitor {
            id: 1,
            org_id: 1,
            name: "Fixture".into(),
            description: None,
            active: true,
            location_id: 1,
            kind: Kind::Docker(spec),
            timing: Timing::default(),
            parent: None,
            upside_down: false,
            expiry_notification: false,
            notifications: vec![],
        };
        validate(&monitor)
            .err()
            .unwrap_or_default()
            .iter()
            .map(|error| error.field)
            .collect::<Vec<_>>()
    };
    assert!(errors(spec("web-1.app_2", Some("https://docker.example.org:2376"))).is_empty());
    for name in ["", "../info", "a/b", "a?x", "-a", ".."] {
        assert_eq!(errors(spec(name, None)), ["container"], "{name}");
    }
    for url in [
        "unix:///var/run/docker.sock",
        "http://user:fixture@docker.example.org",
        "http://docker.example.org/?a=b",
    ] {
        assert_eq!(errors(spec("web", Some(url))), ["docker_url"], "{url}");
    }
}
