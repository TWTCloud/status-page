use super::AppState;
use crate::engine::push::PushError;
use crate::engine::Registry;
use crate::probe::{ProbeResult, Verdict};
use crate::store::StoreSink;
use aws_lc_rs::digest::{digest, SHA256};
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PushStatus {
    #[default]
    Up,
    Down,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Payload {
    #[serde(default)]
    status: PushStatus,
    msg: Option<String>,
    ping_ms: Option<u32>,
}

pub(super) async fn heartbeat(
    State(state): State<AppState>,
    registry: Option<Extension<Arc<Registry<StoreSink>>>>,
    path: Result<Path<i64>, PathRejection>,
    headers: HeaderMap,
    body: Result<Json<Payload>, JsonRejection>,
) -> Response {
    let Some(token) = bearer(&headers) else {
        return push_error(PushError::Unauthorized);
    };
    let Ok(Path(id)) = path else {
        return push_error(PushError::NotFound);
    };
    let fingerprint = digest(&SHA256, token.as_bytes());
    let fingerprint = fingerprint.as_ref().try_into().expect("SHA-256 digests are 32 bytes");
    let grant = match state.store.authorize_push(fingerprint, id).await {
        Ok(Ok(grant)) => grant,
        Ok(Err(error)) => return push_error(error),
        Err(error) => return push_error(PushError::Storage(error)),
    };
    let body = match body {
        Ok(Json(body)) => body,
        Err(rejection) => {
            let status = match rejection.status() {
                StatusCode::UNSUPPORTED_MEDIA_TYPE => StatusCode::UNSUPPORTED_MEDIA_TYPE,
                StatusCode::PAYLOAD_TOO_LARGE => StatusCode::PAYLOAD_TOO_LARGE,
                _ => StatusCode::BAD_REQUEST,
            };
            return problem(status, "Invalid heartbeat JSON");
        }
    };
    if body.msg.as_ref().is_some_and(|msg| msg.chars().count() > 200) {
        return problem(StatusCode::BAD_REQUEST, "Heartbeat message exceeds 200 characters");
    }
    let Some(Extension(registry)) = registry else {
        return problem(StatusCode::SERVICE_UNAVAILABLE, "Monitoring engine is unavailable");
    };
    let (verdict, default_msg) = match body.status {
        PushStatus::Up => (Verdict::Up, "Heartbeat received"),
        PushStatus::Down => (Verdict::Down, "Heartbeat reported down"),
    };
    let result = ProbeResult {
        verdict,
        msg: body
            .msg
            .map_or_else(|| default_msg.into(), |msg| msg.replace(token, "***")),
        ping_ms: body.ping_ms,
        tls: None,
    };
    match registry.push(grant, result).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => push_error(error),
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (scheme, token) = values.next()?.to_str().ok()?.split_once(' ')?;
    (values.next().is_none()
        && scheme.eq_ignore_ascii_case("bearer")
        && !token.is_empty()
        && token.bytes().all(|byte| byte.is_ascii_graphic()))
    .then_some(token)
}

fn push_error(error: PushError) -> Response {
    match error {
        PushError::Unauthorized => {
            let mut response = problem(StatusCode::UNAUTHORIZED, "Invalid push token");
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            response
        }
        PushError::NotFound => problem(StatusCode::NOT_FOUND, "Monitor not found"),
        PushError::RateLimited => {
            let mut response = problem(StatusCode::TOO_MANY_REQUESTS, "Heartbeat rate limit exceeded");
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
            response
        }
        PushError::Storage(_) => problem(StatusCode::SERVICE_UNAVAILABLE, "Heartbeat storage is unavailable"),
    }
}

fn problem(status: StatusCode, title: &'static str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/problem+json")],
        Json(json!({"type": "about:blank", "title": title, "status": status.as_u16()})),
    )
        .into_response()
}
