use super::{Failure, HttpCheck, ProbeCtx, ProbeResult, Verdict};
use crate::monitor::{valid_web_url, HttpSpec, JsonOperator, JsonSpec};
use crate::target_policy::is_refused;
use http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use reqwest::{Client, Request, Response};
use serde_json::{Number, Value};
use serde_json_path::JsonPath;
use std::cmp::Ordering;
use std::error::Error;
use std::future::Future;
use std::io;
use std::time::Duration;
use tokio::time::{self, Instant};

const BODY_LIMIT: usize = 2 * 1024 * 1024;
const BODY_LIMIT_MESSAGE: &str = "response body limit reached (2 MiB)";

pub(super) type CheckResult<T> = Result<T, &'static str>;

/// Check a monitor under one deadline, including redirects and any response body reads.
pub async fn http(spec: &HttpSpec, extra: HttpCheck<'_>, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    let start = Instant::now();
    let mut result = down("timeout");
    let _ = time::timeout(timeout, async {
        let mut response = match final_response(spec, ctx).await {
            Ok(response) => response,
            Err(message) => {
                result = down(message);
                return;
            }
        };
        let target = if response.url().scheme() == "https" {
            response.remote_addr().map(|peer| (response.url().origin(), peer))
        } else {
            None
        };
        result = check_response(&mut response, spec, extra, start).await;
        drop(response);
        if let Some((origin, peer)) = target {
            // Certificate metadata is optional. A stalled refresh keeps the HTTP result.
            result.tls = ctx.certificates.read(origin, peer, spec.ignore_tls).await;
        }
    })
    .await;
    result
}

/// One check counts once for its host, so it cannot send it hundreds of requests.
const MAX_GUARDED_REDIRECTS: u8 = 10;

async fn final_response(spec: &HttpSpec, ctx: &ProbeCtx) -> CheckResult<Response> {
    let guard = ctx.guard();
    let client = match &guard {
        Some(guard) => guard.client(spec.ignore_tls),
        None if spec.ignore_tls => &ctx.unverified_client,
        None => &ctx.no_redirect_client,
    };
    let max_redirects = match guard {
        Some(_) => spec.max_redirects.min(MAX_GUARDED_REDIRECTS),
        None => spec.max_redirects,
    };
    let mut hosts = Vec::new();
    let response = follow_redirects(build_request(client, spec)?, max_redirects, |outgoing| {
        let admitted = match guard.as_deref() {
            Some(guard) => ctx.admit(guard, outgoing.url(), &mut hosts),
            None => Ok(()),
        };
        async move {
            admitted?;
            client.execute(outgoing).await.map_err(request_error)
        }
    })
    .await;
    *ctx.redirects() = hosts.into_iter().skip(1).collect();
    response
}

pub(super) async fn follow_redirects<F>(
    mut request: Request,
    max_redirects: u8,
    mut send: impl FnMut(Request) -> F + Send,
) -> CheckResult<Response>
where
    F: Future<Output = CheckResult<Response>> + Send,
{
    let mut remaining = max_redirects;
    loop {
        let outgoing = request.try_clone().ok_or("invalid HTTP request")?;
        let response = send(outgoing).await?;
        let status = response.status();
        if max_redirects == 0
            || !matches!(
                status,
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            )
        {
            return Ok(response);
        }
        let Some(location) = response.headers().get(header::LOCATION) else {
            return Ok(response);
        };
        remaining = remaining.checked_sub(1).ok_or("too many redirects")?;

        let location = location.to_str().map_err(|_| "invalid redirect")?;
        let mut target = request.url().join(location).map_err(|_| "invalid redirect")?;
        target.set_fragment(None);
        if !valid_web_url(&target) {
            return Err("invalid redirect");
        }
        if target.origin() != request.url().origin() {
            // Custom monitor headers and bodies can carry credentials under any name.
            request.headers_mut().clear();
            *request.body_mut() = None;
        }
        if status == StatusCode::SEE_OTHER
            || (matches!(status, StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND) && request.method() == Method::POST)
        {
            if request.method() != Method::HEAD {
                *request.method_mut() = Method::GET;
            }
            *request.body_mut() = None;
            for name in [
                header::CONTENT_ENCODING,
                header::CONTENT_LANGUAGE,
                header::CONTENT_LENGTH,
                header::CONTENT_LOCATION,
                header::CONTENT_TYPE,
                header::TRAILER,
                header::TRANSFER_ENCODING,
            ] {
                request.headers_mut().remove(name);
            }
        }
        *request.url_mut() = target;
    }
}

pub(super) fn build_request(client: &Client, spec: &HttpSpec) -> CheckResult<Request> {
    let url = spec.request_url();
    if !valid_web_url(&url) {
        return Err("invalid HTTP target");
    }
    let method = Method::from_bytes(spec.method.as_bytes()).map_err(|_| "invalid HTTP method")?;
    let mut headers = HeaderMap::new();
    for (name, value) in &spec.headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| "invalid HTTP header")?;
        let mut value = HeaderValue::from_str(value.expose()).map_err(|_| "invalid HTTP header")?;
        value.set_sensitive(true);
        headers.insert(name, value);
    }
    let mut request = client.request(method, url);
    if let Some(auth) = &spec.basic_auth {
        request = request.basic_auth(auth.username.expose(), Some(auth.password.expose()));
    }
    // An explicitly configured Authorization header takes precedence over Basic Auth.
    request = request.headers(headers);
    if let Some(body) = &spec.body {
        request = request.body(body.expose().to_owned());
    }
    request.build().map_err(request_error)
}

/// Only accept the canonical rendering of a parsed HTTP status.
pub(super) fn is_status_message(message: &str) -> bool {
    message.strip_prefix("HTTP ").is_some_and(|code| {
        code.len() == 3 && StatusCode::from_bytes(code.as_bytes()).is_ok_and(|status| status.as_str() == code)
    })
}

pub(super) async fn check_response(
    response: &mut Response,
    spec: &HttpSpec,
    extra: HttpCheck<'_>,
    start: Instant,
) -> ProbeResult {
    let code = response.status().as_u16();
    let mut result = ProbeResult {
        verdict: if spec.accepts_status(code) {
            Verdict::Up
        } else {
            Verdict::Down
        },
        msg: format!("HTTP {code}"),
        ping_ms: Some(elapsed_ms(start)),
        tls: None,
    };
    if result.verdict == Verdict::Down || matches!(extra, HttpCheck::Status) {
        return result;
    }

    let body = match read_body(response).await {
        Ok(body) => body,
        Err(message) => return down(message),
    };
    result.ping_ms = Some(elapsed_ms(start));
    match extra {
        HttpCheck::Status => {}
        HttpCheck::Keyword(check) => {
            let found = memchr::memmem::find(&body, check.keyword.as_bytes()).is_some();
            if found == check.inverted {
                result.verdict = Verdict::Down;
                result.msg = if found { "keyword found" } else { "keyword not found" }.into();
            }
        }
        HttpCheck::Json(check) => {
            let (verdict, message) = json_check(check, &body);
            result.verdict = verdict;
            result.msg = message.into();
        }
    }
    result
}

async fn read_body(response: &mut Response) -> CheckResult<Vec<u8>> {
    let length = response.content_length();
    if length.is_some_and(|size| size > BODY_LIMIT as u64) {
        return Err(BODY_LIMIT_MESSAGE);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(request_error)? {
        if chunk.len() > BODY_LIMIT - body.len() {
            return Err(BODY_LIMIT_MESSAGE);
        }
        body.extend_from_slice(&chunk);
        if body.len() == BODY_LIMIT {
            // A stream without a known length could have more data. Stop at the cap.
            return if length == Some(BODY_LIMIT as u64) {
                Ok(body)
            } else {
                Err(BODY_LIMIT_MESSAGE)
            };
        }
    }
    Ok(body)
}

// JSONPath selects the nodes. A check succeeds if at least one node satisfies the operator.
fn json_check(check: &JsonSpec, body: &[u8]) -> (Verdict, &'static str) {
    let Ok(path) = JsonPath::parse(&check.path) else {
        return (Verdict::Down, "invalid JSONPath");
    };
    let Ok(document) = serde_json::from_slice::<Value>(body) else {
        return (Verdict::Down, "invalid JSON response");
    };
    if path.query(&document).iter().any(|node| matches_json(node, check)) {
        (Verdict::Up, "JSON query matched")
    } else {
        (Verdict::Down, "JSON query did not match")
    }
}

fn matches_json(actual: &Value, check: &JsonSpec) -> bool {
    let expected = &check.expected;
    let order = || match (actual, expected) {
        (Value::Number(actual), Value::Number(expected)) => compare_numbers(actual, expected),
        (Value::String(actual), Value::String(expected)) => Some(actual.cmp(expected)),
        _ => None,
    };
    match check.operator {
        JsonOperator::Eq => json_equal(actual, expected),
        JsonOperator::Ne => !json_equal(actual, expected),
        JsonOperator::Lt => order().is_some_and(Ordering::is_lt),
        JsonOperator::Le => order().is_some_and(Ordering::is_le),
        JsonOperator::Gt => order().is_some_and(Ordering::is_gt),
        JsonOperator::Ge => order().is_some_and(Ordering::is_ge),
        JsonOperator::Contains => match (actual, expected) {
            (Value::String(actual), Value::String(expected)) => actual.contains(expected),
            (Value::Array(actual), expected) => actual.iter().any(|item| json_equal(item, expected)),
            _ => false,
        },
    }
}

fn json_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => compare_numbers(left, right) == Some(Ordering::Equal),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(left, right)| json_equal(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, value)| right.get(key).is_some_and(|other| json_equal(value, other)))
        }
        _ => left == right,
    }
}

fn compare_numbers(left: &Number, right: &Number) -> Option<Ordering> {
    let integer = |number: &Number| {
        number
            .as_i64()
            .map(i128::from)
            .or_else(|| number.as_u64().map(i128::from))
    };
    let mixed = |integer: i128, float: f64| {
        // Keep the integer exact, even beyond the precision of f64.
        integer
            .cmp(&(float as i128))
            .then_with(|| 0.0_f64.partial_cmp(&float.fract()).unwrap_or(Ordering::Equal))
    };
    match (integer(left), integer(right)) {
        (Some(left), Some(right)) => Some(left.cmp(&right)),
        (Some(left), None) => Some(mixed(left, right.as_f64()?)),
        (None, Some(right)) => Some(mixed(right, left.as_f64()?).reverse()),
        (None, None) => left.as_f64()?.partial_cmp(&right.as_f64()?),
    }
}

fn request_error(error: reqwest::Error) -> &'static str {
    let error = error.without_url();
    if is_refused(&error) {
        return Failure::TargetNotAllowed.message();
    }
    if error.is_timeout() {
        return "timeout";
    }
    if error.is_dns() {
        return Failure::ResolutionFailed.message();
    }
    let mut source = error.source();
    while let Some(cause) = source {
        if cause.is::<rustls::Error>() {
            return "TLS error";
        }
        if let Some(io) = cause.downcast_ref::<io::Error>() {
            if io.kind() == io::ErrorKind::ConnectionRefused {
                return "connection refused";
            }
            // Inspect wrapped I/O errors, which Error::source can skip.
            if let Some(inner) = io.get_ref() {
                source = Some(inner);
                continue;
            }
        }
        source = cause.source();
    }
    if error.is_connect() {
        "connection failed"
    } else {
        "HTTP request failed"
    }
}

fn down(message: &'static str) -> ProbeResult {
    ProbeResult {
        verdict: Verdict::Down,
        msg: message.into(),
        ping_ms: None,
        tls: None,
    }
}

fn elapsed_ms(start: Instant) -> u32 {
    u32::try_from(start.elapsed().as_millis()).unwrap_or(u32::MAX)
}
