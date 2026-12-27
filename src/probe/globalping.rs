//! One measurement from a probe of the public Globalping network.

use super::{limited_body, Deadline, Failure, ProbeCtx, ProbeResult, Verdict};
use crate::monitor::{FieldError, GlobalpingMeasurement, GlobalpingSpec};
use reqwest::{header, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;
use url::Url;

const API: &str = "https://api.globalping.io/v1/measurements";
const BODY_LIMIT: usize = 1024 * 1024;
/// The service limits the reads of one measurement to two per second.
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Time the service asks for on top of the test itself.
const SERVICE_MARGIN: u64 = 10;

#[derive(Deserialize)]
struct Created {
    id: String,
}

#[derive(Deserialize)]
struct Measurement {
    status: String,
    results: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    result: Outcome,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Outcome {
    status: String,
    failure_source: Option<String>,
    stats: Option<Stats>,
    status_code: Option<u16>,
    timings: Option<Value>,
    answers: Option<Vec<Value>>,
}

#[derive(Deserialize)]
struct Stats {
    avg: Option<f64>,
    rcv: u32,
}

pub const fn available() -> bool {
    true
}

pub fn validate(_spec: &GlobalpingSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(spec: &GlobalpingSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    check_at(spec, timeout, ctx, API).await
}

#[doc(hidden)]
pub async fn check_at(spec: &GlobalpingSpec, timeout: Duration, ctx: &ProbeCtx, api: &str) -> ProbeResult {
    let deadline = Deadline::new(timeout);
    let outcome = match deadline.run(measure(spec, timeout, ctx, api)).await {
        Ok(Ok(outcome)) => verdict(spec.measurement, &outcome),
        Ok(Err(failure)) => Err(failure),
        // A slow service says nothing about the target.
        Err(_) => Err(Failure::Unavailable),
    };
    match outcome {
        Ok(ping_ms) => ProbeResult {
            verdict: Verdict::Up,
            msg: "ok".into(),
            ping_ms,
            tls: None,
        },
        Err(failure) => failure.result(),
    }
}

async fn measure(spec: &GlobalpingSpec, timeout: Duration, ctx: &ProbeCtx, api: &str) -> Result<Outcome, Failure> {
    let created: Created = reply(
        spec,
        ctx.client
            .post(api)
            .header(header::CONTENT_TYPE, "application/json")
            .body(request(spec, timeout)?.to_string()),
        StatusCode::ACCEPTED,
    )
    .await?;
    if created.id.is_empty() || !created.id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Err(Failure::Unavailable);
    }
    let address = format!("{api}/{}", created.id);
    loop {
        tokio::time::sleep(POLL_INTERVAL).await;
        let measurement: Measurement = reply(spec, ctx.client.get(&address), StatusCode::OK).await?;
        if measurement.status != "in-progress" {
            let item = measurement.results.into_iter().next();
            return item.map(|item| item.result).ok_or(Failure::Unavailable);
        }
    }
}

fn request(spec: &GlobalpingSpec, timeout: Duration) -> Result<Value, Failure> {
    let (kind, target, options) = match spec.measurement {
        GlobalpingMeasurement::Ping => ("ping", spec.target.clone(), json!({})),
        GlobalpingMeasurement::Dns => ("dns", spec.target.clone(), json!({"query": {"type": "A"}})),
        GlobalpingMeasurement::Http => {
            let url = Url::parse(&spec.target).map_err(|_| Failure::InvalidConfiguration)?;
            let host = url.host_str().ok_or(Failure::InvalidConfiguration)?;
            let options = json!({
                "protocol": url.scheme().to_ascii_uppercase(),
                "port": url.port_or_known_default(),
                "request": {"method": "GET", "path": url.path()},
            });
            ("http", host.trim_matches(['[', ']']).to_owned(), options)
        }
    };
    Ok(json!({
        "type": kind,
        "target": target,
        "limit": 1,
        "locations": [{"magic": spec.location}],
        "timeout": timeout.as_secs().saturating_sub(SERVICE_MARGIN).clamp(5, 30),
        "measurementOptions": options,
    }))
}

/// Everything that prevents a measurement is a problem of the service, its quota or its
/// probes, so it never declares the target down. Only refused settings are reported.
async fn reply<T: DeserializeOwned>(
    spec: &GlobalpingSpec,
    mut request: RequestBuilder,
    expected: StatusCode,
) -> Result<T, Failure> {
    request = request.header(header::USER_AGENT, "status-page");
    if let Some(token) = &spec.token {
        request = request.bearer_auth(token.expose());
    }
    let response = request.send().await.map_err(|_| Failure::Unavailable)?;
    match response.status() {
        status if status == expected => {}
        StatusCode::BAD_REQUEST => return Err(Failure::InvalidConfiguration),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(Failure::AuthenticationFailed),
        _ => return Err(Failure::Unavailable),
    }
    let body = limited_body(response, BODY_LIMIT)
        .await
        .map_err(|_| Failure::Unavailable)?;
    serde_json::from_slice(&body).map_err(|_| Failure::Unavailable)
}

fn verdict(measurement: GlobalpingMeasurement, outcome: &Outcome) -> Result<Option<u32>, Failure> {
    match (outcome.status.as_str(), outcome.failure_source.as_deref()) {
        ("finished", _) => {}
        ("failed", Some("resolver")) => return Err(Failure::ResolutionFailed),
        ("failed", Some("target") | None) => return Err(Failure::ConnectionFailed),
        _ => return Err(Failure::Unavailable),
    }
    let total = || outcome.timings.as_ref().and_then(|timings| timings["total"].as_f64());
    let (reached, failure, time) = match measurement {
        GlobalpingMeasurement::Ping => (
            outcome.stats.as_ref().is_some_and(|stats| stats.rcv > 0),
            Failure::ConnectionFailed,
            outcome.stats.as_ref().and_then(|stats| stats.avg),
        ),
        // Globalping does not follow redirects.
        GlobalpingMeasurement::Http => (
            outcome.status_code.is_some_and(|code| (200..400).contains(&code)),
            Failure::UnexpectedReply,
            total(),
        ),
        GlobalpingMeasurement::Dns => (
            outcome.answers.as_ref().is_some_and(|answers| !answers.is_empty()),
            Failure::ResolutionFailed,
            total(),
        ),
    };
    if reached {
        Ok(time.map(|time| time.round() as u32))
    } else {
        Err(failure)
    }
}
