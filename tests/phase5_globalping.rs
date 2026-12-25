use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use status_page::crypto::{Key, Secret};
use status_page::monitor::{validate, GlobalpingMeasurement, GlobalpingSpec, Kind, Monitor, Timing};
use status_page::probe::{globalping, Failure, ProbeCtx, ProbeResult, Verdict};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;

const BUDGET: Duration = Duration::from_secs(10);
const TOKEN: &str = "fixture-token";
const NO_BEAT: Failure = Failure::Unavailable;

/// What the service answers, and what it was asked.
#[derive(Clone)]
struct Service {
    creation: StatusCode,
    result: Value,
    pending: Arc<Mutex<u32>>,
    requests: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
}

async fn create(State(service): State<Service>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    service.requests.lock().unwrap().push((headers, body));
    (service.creation, Json(json!({"id": "fixture1", "probesCount": 1}))).into_response()
}

async fn read(State(service): State<Service>, Path(id): Path<String>) -> Json<Value> {
    assert_eq!(id, "fixture1");
    let mut pending = service.pending.lock().unwrap();
    if *pending > 0 {
        *pending -= 1;
        return Json(json!({"status": "in-progress", "results": [{"result": {"status": "in-progress"}}]}));
    }
    Json(json!({"status": "finished", "results": [{"probe": {}, "result": service.result}]}))
}

fn spec(measurement: GlobalpingMeasurement, target: &str) -> GlobalpingSpec {
    GlobalpingSpec {
        measurement,
        target: target.into(),
        location: "France".into(),
        token: None,
    }
}

async fn run(
    spec: &GlobalpingSpec,
    creation: StatusCode,
    result: Value,
    pending: u32,
    budget: Duration,
) -> (ProbeResult, Vec<(HeaderMap, Value)>) {
    let service = Service {
        creation,
        result,
        pending: Arc::new(Mutex::new(pending)),
        requests: Arc::default(),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/v1/measurements", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/measurements", post(create))
        .route("/v1/measurements/{id}", get(read))
        .with_state(service.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let ctx = ProbeCtx::new(Key::from_bytes(&[1; 32])).unwrap();
    let result = globalping::check_at(spec, budget, &ctx, &api).await;
    server.abort();
    let requests = std::mem::take(&mut *service.requests.lock().unwrap());
    (result, requests)
}

#[tokio::test]
async fn one_probe_measures_the_target() {
    let mut http = spec(GlobalpingMeasurement::Http, "https://example.com:8443/health");
    http.token = Some(Secret::new(TOKEN.into()));
    let answer = json!({"status": "finished", "statusCode": 204, "timings": {"total": 81}});
    let (result, requests) = run(&http, StatusCode::ACCEPTED, answer, 1, BUDGET).await;
    assert_eq!((result.verdict, result.ping_ms), (Verdict::Up, Some(81)));
    let [(headers, body)] = requests.as_slice() else {
        panic!("one measurement is created");
    };
    assert_eq!(headers["authorization"], format!("Bearer {TOKEN}"));
    assert_eq!(
        *body,
        json!({
            "type": "http",
            "target": "example.com",
            "limit": 1,
            "locations": [{"magic": "France"}],
            "timeout": 5,
            "measurementOptions": {
                "protocol": "HTTPS",
                "port": 8443,
                "request": {"method": "GET", "path": "/health"},
            },
        })
    );

    let ping = spec(GlobalpingMeasurement::Ping, "example.com");
    let answer = json!({"status": "finished", "stats": {"avg": 12.6, "rcv": 2}});
    let (result, requests) = run(&ping, StatusCode::ACCEPTED, answer, 0, BUDGET).await;
    assert_eq!((result.verdict, result.ping_ms), (Verdict::Up, Some(13)));
    assert!(!requests[0].0.contains_key("authorization"));

    let dns = spec(GlobalpingMeasurement::Dns, "example.com");
    let answer = json!({"status": "finished", "answers": [{"value": "192.0.2.1"}], "timings": {"total": 7}});
    let (result, _) = run(&dns, StatusCode::ACCEPTED, answer, 0, BUDGET).await;
    assert_eq!((result.verdict, result.ping_ms), (Verdict::Up, Some(7)));
}

#[tokio::test]
async fn only_the_target_can_be_down() {
    use GlobalpingMeasurement::{Dns, Http, Ping};
    for (measurement, answer, failure) in [
        (
            Http,
            json!({"status": "finished", "statusCode": 503}),
            Failure::UnexpectedReply,
        ),
        (
            Ping,
            json!({"status": "finished", "stats": {"avg": null, "rcv": 0}}),
            Failure::ConnectionFailed,
        ),
        (
            Dns,
            json!({"status": "finished", "answers": []}),
            Failure::ResolutionFailed,
        ),
        (
            Http,
            json!({"status": "failed", "failureSource": "target"}),
            Failure::ConnectionFailed,
        ),
        (
            Http,
            json!({"status": "failed", "failureSource": "resolver"}),
            Failure::ResolutionFailed,
        ),
        (Http, json!({"status": "failed", "failureSource": "internal"}), NO_BEAT),
        (Http, json!({"status": "offline"}), NO_BEAT),
    ] {
        let target = if measurement == Http {
            "https://example.com"
        } else {
            "example.com"
        };
        let case = answer.to_string();
        let (result, _) = run(&spec(measurement, target), StatusCode::ACCEPTED, answer, 0, BUDGET).await;
        assert_eq!(result, failure.result(), "{case}");
    }

    let ping = spec(Ping, "example.com");
    for (status, failure) in [
        (StatusCode::BAD_REQUEST, Failure::InvalidConfiguration),
        (StatusCode::UNAUTHORIZED, Failure::AuthenticationFailed),
        (StatusCode::UNPROCESSABLE_ENTITY, NO_BEAT),
        (StatusCode::TOO_MANY_REQUESTS, NO_BEAT),
        (StatusCode::INTERNAL_SERVER_ERROR, NO_BEAT),
    ] {
        let (result, _) = run(&ping, status, json!({}), 0, BUDGET).await;
        assert_eq!(result, failure.result(), "{status}");
    }
    let short = Duration::from_millis(800);
    let (result, _) = run(&ping, StatusCode::ACCEPTED, json!({}), 100, short).await;
    assert_eq!(result, NO_BEAT.result());
}

#[test]
fn the_target_cannot_carry_a_secret() {
    let valid = |measurement, target: &str| {
        validate(&Monitor {
            id: 1,
            org_id: 1,
            name: "Fixture".into(),
            description: None,
            active: true,
            location_id: 1,
            kind: Kind::Globalping(spec(measurement, target)),
            timing: Timing::default(),
            parent: None,
            upside_down: false,
            expiry_notification: false,
            notifications: vec![],
        })
        .is_ok()
    };
    assert!(valid(GlobalpingMeasurement::Http, "https://example.com/health"));
    assert!(valid(GlobalpingMeasurement::Ping, "example.com"));
    for target in [
        "https://example.com/?key=fixture",
        "https://user:fixture@example.com/",
        "ftp://example.com/",
        "example.com",
    ] {
        assert!(!valid(GlobalpingMeasurement::Http, target), "{target}");
    }
    assert!(!valid(GlobalpingMeasurement::Dns, "https://example.com"));
}
